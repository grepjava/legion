// The Topology page's helpers: `npm test`.
import { describe, expect, it } from 'vitest';
import type { ConnectionEdge, LObject } from './api.ts';
import {
  BAND_GAP,
  BAND_HEAD,
  BAND_PAD,
  canDragToNode,
  canvasHint,
  currentTasks,
  homeNamespace,
  plainClick,
  HEADER_H,
  memberRoles,
  TASK_STEP,
  nodeBands,
  onlyOn,
  publishedPorts,
  seenSummary,
  serviceHealth,
  tops,
  volumeReplica,
  volumeUses,
  walLinks
} from './topology.ts';

const svc = (name: string, spec: object = {}, status?: object): LObject =>
  ({ kind: 'Service', metadata: { name, namespace: 'shop' }, spec, status }) as unknown as LObject;
const task = (name: string, service: string, node?: string): LObject =>
  ({ kind: 'Task', metadata: { name, namespace: 'shop' }, spec: { service, node } }) as unknown as LObject;
const edge = (
  from: ConnectionEdge['from'],
  to: ConnectionEdge['to'],
  port: number,
  connections: number
): ConnectionEdge =>
  ({ from, to, port, protocol: 'tcp', via: 'task', connections, clients: 1 }) as unknown as ConnectionEdge;

describe('the topology', () => {
  it('draws what runs in each slot, not the failed tasks it replaced', () => {
    const tk = (name: string, slot: number, state: string, service = 'api') =>
      ({ metadata: { name }, spec: { service, slot }, status: { state } }) as unknown as LObject;
    const names = (l: LObject[]) => l.map((t) => t.metadata.name).sort();
    expect(
      names(
        currentTasks([
          tk('api-1-23', 1, 'failed'),
          tk('api-1-24', 1, 'failed'),
          tk('api-1-26', 1, 'running'),
          tk('api-1-25', 1, 'shutdown'),
          tk('api-2-3', 2, 'starting')
        ])
      )
    ).toEqual(['api-1-26', 'api-2-3']);
    // A slot whose every try failed shows its newest, so the failure shows.
    expect(names(currentTasks([tk('api-1-9', 1, 'failed'), tk('api-1-10', 1, 'failed')]))).toEqual([
      'api-1-10'
    ]);
  });

  it('lists published ports with where they are answered, null until published', () => {
    const web = svc(
      'web',
      {
        endpoint: {
          ports: [
            { port: 80, publish: 'ingress' },
            { port: 53, protocol: 'udp', publish: 'host' },
            { port: 9000 }
          ]
        }
      },
      { publishedPorts: [{ port: 80, publishedPort: 30080 }] }
    );
    expect(publishedPorts([web])).toEqual([
      { service: 'web', what: '80/tcp', at: 30080, host: false },
      { service: 'web', what: '53/udp', at: null, host: true }
    ]);
  });

  it('lists the Volumes each Service mounts, not its other pod volumes', () => {
    const db = svc('db', { pod: { volumes: [{ volume: { name: 'pg' } }, { tmpfs: {} }] } });
    expect(volumeUses([db, svc('web')])).toEqual([{ service: 'db', volume: 'pg' }]);
  });

  it("links each member of a stateful Service to its own claim's Volume", () => {
    const pg = svc('pg', {
      mode: 'stateful',
      replicas: 2,
      pod: { volumes: [{ name: 'data', claim: { size: '1Gi' } }, { name: 'tmp', tmpfs: {} }] }
    });
    expect(volumeUses([pg])).toEqual([
      { service: 'pg', volume: 'data-pg-0', slot: 0 },
      { service: 'pg', volume: 'data-pg-1', slot: 1 }
    ]);
  });

  it('knows the one node a Service is on, if it is on one', () => {
    const web = svc('web');
    expect(onlyOn(web, [task('web-1', 'web', 'n1'), task('web-2', 'web', 'n1'), task('db-1', 'db', 'n2')])).toBe('n1');
    expect(onlyOn(web, [task('web-1', 'web', 'n1'), task('web-2', 'web', 'n2')])).toBe('');
    expect(onlyOn(web, [task('web-1', 'web')])).toBe('');
  });

  it('draws a replicated database streaming its log from the primary to each replica', () => {
    const pg = svc(
      'pg',
      { mode: 'stateful' },
      {
        replication: {
          primary: 'pg-0',
          members: {
            'pg-0': { task: 'pg-0-4', role: 'primary' },
            'pg-1': { task: 'pg-1-18', role: 'replica', streaming: true, lag: { bytes: '0' } },
            'pg-2': { task: 'pg-2-1', role: 'replica', streaming: false },
            'pg-3': { role: 'unknown' }
          }
        }
      }
    );
    expect(walLinks([pg, svc('web')])).toEqual([
      { service: 'pg', from: 'pg-0-4', to: 'pg-1-18', streaming: true, synchronous: false, lagBytes: 0 },
      { service: 'pg', from: 'pg-0-4', to: 'pg-2-1', streaming: false, synchronous: false, lagBytes: null }
    ]);
    // No primary named yet: nothing drawn.
    expect(walLinks([svc('pg', {}, { replication: { members: {} } })])).toEqual([]);
  });

  it("names each database member's role by its pod", () => {
    const pg = svc(
      'pg',
      { mode: 'stateful' },
      {
        replication: {
          primary: 'pg-1',
          members: {
            'pg-0': { task: 'pg-0-5', role: 'replica' },
            'pg-1': { task: 'pg-1-18', role: 'primary' },
            'pg-2': { task: 'pg-2-1', role: 'unknown' },
            'pg-3': { role: 'replica' }
          }
        }
      }
    );
    expect([...memberRoles([pg, svc('web')])]).toEqual([
      ['pg-0-5', 'replica'],
      ['pg-1-18', 'primary']
    ]);
  });

  it("says where a Volume's replica is", () => {
    const vol = (status: object) => ({ metadata: { name: 'data' }, status }) as unknown as LObject;
    expect(volumeReplica(vol({ node: 'n1', replica: { node: 'n2', state: 'ready', takenMs: 5 } }))).toEqual({
      node: 'n2',
      state: 'ready',
      at: 5
    });
    expect(volumeReplica(vol({ node: 'n1' }))).toBeNull();
    expect(volumeReplica(undefined)).toBeNull();
  });

  it('sums connections seen between shown Services and into each from outside', () => {
    const s = (name: string) => ({ kind: 'service', name }) as ConnectionEdge['from'];
    const seen = [
      edge(s('web'), s('db'), 5432, 3),
      edge(s('web'), s('db'), 6432, 2),
      edge(s('db'), s('db'), 5432, 9),
      edge({ kind: 'outside', name: '' } as ConnectionEdge['from'], s('web'), 443, 4),
      edge(s('other'), s('web'), 80, 1),
      edge(s('web'), s('other'), 80, 7)
    ];
    const { between, into } = seenSummary(seen, (n) => n === 'web' || n === 'db');
    expect(between).toEqual([{ from: 'web', to: 'db', n: 5, what: ['5432/tcp', '6432/tcp'] }]);
    expect(into).toEqual([{ from: '', to: 'web', n: 5, what: ['outside', 'other'] }]);
  });

  it('says a Service is idle, good, waiting or bad by how many are ready', () => {
    expect(serviceHealth(svc('a'))).toBe('wait');
    expect(serviceHealth(svc('a', {}, { desired: 0 }))).toBe('idle');
    expect(serviceHealth(svc('a', {}, { desired: 2, ready: 2 }))).toBe('good');
    expect(serviceHealth(svc('a', {}, { desired: 2, ready: 1 }))).toBe('wait');
    expect(serviceHealth(svc('a', {}, { desired: 2 }))).toBe('bad');
  });

  it('starts each row where the one before ends', () => {
    expect(tops([112, 160, 112])).toEqual([HEADER_H, HEADER_H + 112, HEADER_H + 272]);
  });

  it('bands pods by node in their services order, the unplaced last', () => {
    const order = new Map([
      ['web', 0],
      ['db', 1]
    ]);
    const tasks = [
      task('db-1', 'db', 'n1'),
      task('web-2', 'web', 'n1'),
      task('web-1', 'web', 'n2'),
      task('web-3', 'web'),
      task('gone-1', 'gone', 'n1')
    ];
    const bands = nodeBands(tasks, ['n1', 'n2', 'n3'], order);
    expect(bands.map((b) => [b.node, b.tasks.map((t) => t.metadata.name)])).toEqual([
      ['n1', ['web-2', 'db-1']],
      ['n2', ['web-1']],
      ['n3', []],
      ['', ['web-3']]
    ]);
    const h = (n: number) => BAND_HEAD + Math.max(1, n) * TASK_STEP + BAND_PAD;
    expect(bands[0].top).toBe(HEADER_H);
    expect(bands[1].top).toBe(HEADER_H + h(2) + BAND_GAP);
    expect(bands[2].h).toBe(h(0));
  });
  it('shows the first namespace with Services, the admin too, else the first, else default', () => {
    expect(homeNamespace(['a', 'b', 'shop'], ['shop', 'b'])).toBe('b');
    expect(homeNamespace(['a', 'b'], [])).toBe('a');
    // The admin's namespaces not listed yet, but their Services are.
    expect(homeNamespace([], ['web', 'jax2'])).toBe('jax2');
    expect(homeNamespace([], [])).toBe('default');
  });

  it('handles a plain click itself and leaves a modifier click to the link', () => {
    const click = { button: 0, ctrlKey: false, metaKey: false, shiftKey: false, altKey: false };
    expect(plainClick(click)).toBe(true);
    expect(plainClick({ ...click, ctrlKey: true })).toBe(false);
    expect(plainClick({ ...click, metaKey: true })).toBe(false);
    expect(plainClick({ ...click, shiftKey: true })).toBe(false);
    expect(plainClick({ ...click, altKey: true })).toBe(false);
    expect(plainClick({ ...click, button: 1 })).toBe(false);
  });

  it('drags onto a node only when there are node boxes and one may move there', () => {
    expect(canDragToNode(true, true, ['n1'])).toBe(true);
    expect(canDragToNode(false, true, ['n1'])).toBe(false);
    expect(canDragToNode(true, false, ['n1'])).toBe(false);
    expect(canDragToNode(true, true, [])).toBe(false);
    // The hint offers the drag only when it works.
    expect(canvasHint(true, true)).toMatch(/onto a node to move it there/);
    expect(canvasHint(true, false)).not.toMatch(/onto a node/);
    expect(canvasHint(false, false)).toMatch(/group pods by node/);
  });
});
