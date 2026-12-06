// What the console offers for a Volume's data, by driver, and how a move
// of it reads: `npm test`.
import { describe, expect, it } from 'vitest';
import type { LObject, Operation } from './api.ts';
import { detailColumns, listColumns, routeCertificate } from './columns.ts';
import { blank, objects } from './deploy.ts';
import { cannotBackUp, cannotMove, cannotSnapshot, moveTone, notZfs, volumeMove } from './volume.ts';

const volume = (spec: Record<string, unknown>, status: Record<string, unknown> = {}, name = 'pgdata'): LObject =>
  ({ kind: 'Volume', metadata: { name, namespace: 'shop' }, spec, status }) as unknown as LObject;

const op = (o: Partial<Operation>): Operation => ({
  id: o.id ?? '1',
  kind: 'move',
  target: { kind: 'Volume', namespace: 'shop', name: 'pgdata' },
  what: 'move Volume shop/pgdata from n1 to n2',
  beganMs: 1_000,
  state: 'running',
  stage: 'full-copy',
  bytes: 0,
  ...o
});

describe('what a Volume offers by driver', () => {
  it('offers snapshots, backups and moves for a placed ZFS Volume only', () => {
    const placed = volume({}, { node: 'n1' });
    expect(notZfs(placed)).toBe('');
    expect(cannotBackUp(placed)).toBe('');
    expect(cannotSnapshot(placed)).toBe('');
    expect(cannotMove(placed)).toBe('');
    // No data yet, or lost with its node: nothing to back up or snapshot.
    expect(cannotBackUp(volume({ driver: 'zfs' }))).toMatch(/no task has used it/);
    expect(cannotSnapshot(volume({}))).toMatch(/placed on a node/);
    expect(cannotBackUp(volume({}, { lost: 'n1' }))).toMatch(/Lost with its node/);
    expect(cannotSnapshot(volume({}, { lost: 'n1' }))).toMatch(/lost/);
  });

  it('shows volumeMode (filesystem, block, block thin) and detail volblocksize', () => {
    const list = listColumns('Volume');
    const details = detailColumns('Volume');
    const mode = list.find((c) => c.label === 'Mode')!;
    const bs = details.find((c) => c.label === 'Block size')!;
    expect(mode.value(volume({}))).toBe('filesystem');
    expect(mode.value(volume({ volumeMode: 'block', size: '20Gi' }))).toBe('block');
    expect(mode.value(volume({ volumeMode: 'block', sparse: true, size: '20Gi', volblocksize: '8Ki' }))).toBe('block (thin)');
    expect(bs.value(volume({ volumeMode: 'block', volblocksize: '8Ki' }))).toBe('8Ki');
    expect(list.some((c) => c.label === 'Block size')).toBe(false);
  });

  it('says why for NFS, iSCSI and plugin Volumes, which the managers refuse', () => {
    for (const driver of ['nfs', 'iscsi', 'plugin']) {
      const v = volume({ driver }, { node: 'n1' });
      expect(notZfs(v)).toContain(driver);
      expect(cannotBackUp(v)).toContain(driver);
      expect(cannotSnapshot(v)).toContain(driver);
      expect(cannotMove(v)).toContain(driver);
    }
  });
});

describe('a Volume move', () => {
  it('is none without a migration or an operation for it', () => {
    expect(volumeMove(volume({}, { node: 'n1' }), [])).toBeNull();
    // Another Volume's move is not its own.
    const other = op({ target: { kind: 'Volume', namespace: 'shop', name: 'other' } });
    expect(volumeMove(volume({}, { node: 'n1' }), [other])).toBeNull();
  });

  it('reads a move under way from the status, with the running operation', () => {
    const running = op({});
    const ended = op({ id: '0', state: 'succeeded', endedMs: 500, what: 'move Volume shop/pgdata from n0 to n1' });
    const v = volume({}, { node: 'n1', migration: { to: 'n2', phase: 'copying' } });
    const m = volumeMove(v, [ended, running]);
    expect(m).toMatchObject({ to: 'n2', from: 'n1', phase: 'copying', message: '' });
    expect(m?.op?.id).toBe('1');
    expect(moveTone(m!)).toBe('wait');
    // A failed attempt is said, and tried again.
    const failing = volume({}, { node: 'n1', migration: { to: 'n2', phase: 'copied', message: 'no space' } });
    const f = volumeMove(failing, []);
    expect(f).toMatchObject({ phase: 'copied', message: 'no space' });
    expect(f?.op).toBeUndefined();
    expect(moveTone(f!)).toBe('bad');
  });

  it('reads an ended move from the newest operation the leader keeps', () => {
    const v = volume({}, { node: 'n2' });
    const old = op({ id: 'a', state: 'cancelled', endedMs: 2_000, what: 'move Volume shop/pgdata from n1 to n3' });
    const last = op({ id: 'b', state: 'succeeded', endedMs: 5_000, stage: 'cleanup' });
    const m = volumeMove(v, [last, old]);
    expect(m).toMatchObject({ to: 'n2', from: 'n1', phase: '' });
    expect(m?.op?.id).toBe('b');
    expect(moveTone(m!)).toBe('good');
    expect(moveTone(volumeMove(v, [old])!)).toBe('bad');
    // Switched over, its old copy still being dropped: still under way.
    const cleaning = op({ stage: 'cleanup' });
    expect(moveTone(volumeMove(v, [cleaning])!)).toBe('wait');
  });
});

const route = (spec: Record<string, unknown>, status: Record<string, unknown> = {}): LObject =>
  ({ kind: 'Route', metadata: { name: 'shop', namespace: 'shop' }, spec, status }) as unknown as LObject;

describe('a Route', () => {
  const now = Date.parse('2026-11-30T00:00:00Z');
  const acme = { host: 'shop.example.org', service: 'web', tls: { secret: 'cert', acme: {} } };

  it('says its ACME certificate as its status gives it', () => {
    expect(routeCertificate(route({ host: 'a', service: 'web' }), now).text).toBe('');
    expect(routeCertificate(route({ host: 'a', service: 'web', tls: { secret: 'c' } }), now).text).toBe('');
    expect(routeCertificate(route(acme), now)).toEqual({ text: 'pending', tone: 'wait' });
    expect(routeCertificate(route(acme, { acme: { challenges: { tok: 'key' } } }), now).tone).toBe('wait');
    expect(routeCertificate(route(acme, { acme: { notAfter: '2027-02-01T00:00:00Z' } }), now).tone).toBe('good');
    // Close to expiry, expired, failing.
    expect(routeCertificate(route(acme, { acme: { notAfter: '2026-12-02T00:00:00Z' } }), now).tone).toBe('wait');
    expect(routeCertificate(route(acme, { acme: { notAfter: '2026-11-01T00:00:00Z' } }), now).text).toMatch(/^expired/);
    const failing = routeCertificate(route(acme, { acme: { error: 'refused', notAfter: '2027-02-01T00:00:00Z' } }), now);
    expect(failing.tone).toBe('bad');
    expect(failing.text).toMatch(/valid until/);
  });

  it('shows its path, service, port and TLS in the list, and the ACME detail on its page', () => {
    const list = listColumns('Route').map((c) => c.label);
    expect(list).toEqual(['Host', 'Path', 'Backends', 'Controls', 'Protocol', 'TLS', 'Certificate']);
    const details = detailColumns('Route');
    expect(details.map((c) => c.label)).toEqual([
      'Host',
      'Path',
      'Backends',
      'Controls',
      'Port',
      'Protocol',
      'Retries',
      'TLS',
      'Certificate',
      'ACME challenge',
      'ACME authority',
      'Why',
      'Next try'
    ]);
    const r = route(
      { ...acme, path: '/shop', port: 8080, tls: { secret: 'cert', acme: { email: 'ops@example.org' } } },
      { acme: { error: 'refused', failures: 3, retryAt: '2026-11-30T01:00:00Z' } }
    );
    const value = (label: string) => details.find((c) => c.label === label)!.value(r);
    expect(value('Path')).toBe('/shop');
    expect(value('Port')).toBe('8080');
    expect(value('TLS')).toBe('ACME, in Secret cert');
    expect(value('ACME authority')).toBe('Let’s Encrypt, as ops@example.org');
    expect(value('Why')).toBe('refused (3 failures in a row)');
    expect(value('Next try')).not.toBe('');
    expect(details.find((c) => c.label === 'Backends')!.href!(r)).toBe('/k/Service/shop/web');
    // A path left out is the root.
    expect(details.find((c) => c.label === 'Path')!.value(route({ host: 'a', service: 'web' }))).toBe('/');

    // HTTP/2 gRPC backend, retries, and ACME DNS-01 solver surface cleanly.
    const grpc = route({
      host: '*.api.example.org',
      service: 'api',
      port: 50051,
      protocol: 'h2c',
      retries: 3,
      tls: { secret: 'wildcard', acme: { dns: { cloudflare: { apiTokenSecret: 'cf' } } } }
    });
    const gval = (label: string) => details.find((c) => c.label === label)!.value(grpc);
    expect(gval('Protocol')).toBe('h2c');
    expect(gval('Retries')).toBe('3');
    expect(gval('TLS')).toBe('ACME DNS-01 (cloudflare), in Secret wildcard');
    expect(gval('ACME challenge')).toBe('DNS-01 (cloudflare)');
  });

  it('builds a bhyve VM Service + thin block Volume + cloud-init from Guided Deploy', () => {
    const f = {
      ...blank('vms'),
      workload: 'vm' as const,
      name: 'ubuntu',
      image: 'registry.example/ubuntu-vm:24',
      vmCpus: 4,
      vmMemory: '2Gi',
      vmBoot: 'uefi' as const,
      vmDiskDriver: 'nvme' as const,
      vmDiskSparse: true,
      volume: 'ubuntu-data',
      volumeSize: '20Gi',
      vmSshKeys: 'ssh-ed25519 AAAAtest',
      vmUserDataSecret: 'ubuntu-init'
    };
    const out = objects(f);
    expect(Array.isArray(out)).toBe(true);
    const [vol, svc] = out as Record<string, Record<string, unknown>>[];
    expect(vol.kind).toBe('Volume');
    expect(vol.spec).toMatchObject({ driver: 'zfs', volumeMode: 'block', sparse: true, size: '20Gi' });
    expect(svc.kind).toBe('Service');
    const pod = svc.spec.pod as { containers: { vm: Record<string, unknown> }[]; volumes: unknown[] };
    expect(pod.volumes).toEqual([{ name: 'data', volume: { name: 'ubuntu-data' } }]);
    expect(pod.containers[0].vm).toEqual({
      cpus: 4,
      memory: '2Gi',
      boot: 'uefi',
      disks: [{ volume: 'data', driver: 'nvme' }],
      cloudInit: { userDataSecret: 'ubuntu-init', sshAuthorizedKeys: ['ssh-ed25519 AAAAtest'] }
    });
  });

  it('shows a Volume move in the list, and on its page as the move card does', () => {
    expect(listColumns('Volume').map((c) => c.label)).toContain('Moving');
    expect(detailColumns('Volume').map((c) => c.label)).not.toContain('Moving');
    const moving = listColumns('Volume').find((c) => c.label === 'Moving')!;
    const v = volume({}, { node: 'n1', migration: { to: 'n2', phase: 'finishing' } });
    expect(moving.value(v)).toBe('to n2, finishing');
    expect(moving.value(volume({}, { node: 'n1' }))).toBe('');
  });

  it('emits placement.maxReplicasPerNode from Guided Deploy when set', () => {
    const out = objects({
      ...blank('shop'),
      name: 'web',
      image: 'nginx:1',
      replicas: 4,
      maxReplicasPerNode: 2
    }) as Record<string, Record<string, unknown>>[];
    expect(out[0].spec.placement).toEqual({ maxReplicasPerNode: 2 });
  });
});
