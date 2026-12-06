import type { LObject } from './api';
import { t, tn } from '#lib/i18n.svelte.ts';
import { formatRouteBackends, routeBackends } from '#lib/route.ts';

export interface Column {
  label: string;
  value: (o: LObject) => string;
  /** A state, shown with its colour. */
  state?: boolean;
  /** A figure shown as a state is, in the colour this gives it (a
   * Service's "1/1" in its state's). */
  tone?: (o: LObject) => string;
  /** Detail that reads as secondary: an image, a reference. */
  quiet?: boolean;
  /** Where the value leads, when it names another object: a node. */
  href?: (o: LObject) => string;
  /** Shown only in the list, or only on the object's Details: a fact
   * the page shows otherwise, or one too long for a row. */
  only?: 'list' | 'details';
}

/** The columns a list of `kind` shows, or the facts its page's Details
 * shows. */
export const listColumns = (kind: string) => columns(kind).filter((c) => c.only !== 'details');
export const detailColumns = (kind: string) => columns(kind).filter((c) => c.only !== 'list');

/** A Route's certificate from an ACME authority, as its status says it
 * (RouteStatus::acme): what to show, and the tone of it. Empty for a
 * Route that gets none that way. */
export function routeCertificate(o: LObject, nowMs = Date.now()): { text: string; tone: string } {
  if (!o.spec?.tls?.acme) return { text: '', tone: '' };
  const a = o.status?.acme as
    | { challenges?: Record<string, string>; notAfter?: string; error?: string; failures?: number }
    | undefined;
  const until = a?.notAfter ? Date.parse(a.notAfter) : NaN;
  const date = Number.isNaN(until) ? '' : new Date(until).toLocaleDateString();
  if (a?.error) {
    return {
      text: date && until > nowMs ? t('failing; the one held is valid until {date}', { date }) : t('failing'),
      tone: 'bad'
    };
  }
  if (Object.keys(a?.challenges ?? {}).length) return { text: t('validating'), tone: 'wait' };
  if (date) {
    return until > nowMs
      ? { text: t('valid until {date}', { date }), tone: until - nowMs < 7 * 86_400_000 ? 'wait' : 'good' }
      : { text: t('expired {date}', { date }), tone: 'bad' };
  }
  return { text: t('pending'), tone: 'wait' };
}

/** A node's page, for a column naming one. */
const nodeHref = (name: unknown) => (name ? `/k/Node/_/${encodeURIComponent(String(name))}` : '');

/** Let's Encrypt's directory, a Route's ACME authority when it names
 * none (legion_api::route::LETS_ENCRYPT). */
const LETS_ENCRYPT = 'https://acme-v02.api.letsencrypt.org/directory';

const s = (v: unknown) => (v === undefined || v === null ? '' : String(v));

/** A Service's state, as it has none of its own: stopped or paused as its
 * spec says, else ready when all it wants are, pending while some are,
 * failed when none are. Empty when it wants none. */
export function serviceState(o: LObject): string {
  if (o.spec?.stopped) return 'stopped';
  if (o.spec?.paused) return 'paused';
  if (o.status?.autoscale?.scaledToZero && !Number(o.status?.desired ?? 0)) return 'idle';
  const want = Number(o.status?.desired ?? o.spec?.replicas ?? 0);
  const ready = Number(o.status?.ready ?? 0);
  return !want ? '' : ready >= want ? 'ready' : ready ? 'pending' : 'failed';
}

export interface HostLack {
  id: string;
  need: string;
  state: string;
  detail: string;
  remedy?: string;
}

/** What a node's host lacks that keeps new tasks off it: a required check
 * found lacking, or one its spec requires (NodeStatus::blocking). */
export function blocking(node: LObject): HostLack[] {
  const required: string[] = node.spec?.require ?? [];
  return ((node.status?.lacks ?? []) as HostLack[]).filter(
    (l) =>
      (l.state === 'unmet' || l.state === 'unsupported') &&
      (l.need === 'required' || required.includes(l.id))
  );
}
const labels = (m?: Record<string, string>) =>
  Object.entries(m ?? {})
    .map(([k, v]) => `${k}=${v}`)
    .join(', ');

/** The columns a list of `kind` shows besides name and namespace. */
export function columns(kind: string): Column[] {
  switch (kind) {
    case 'Node':
      return [
        { label: t('State'), value: (o) => s(o.status?.state), state: true },
        { label: t('Availability'), value: (o) => s(o.spec?.availability ?? 'active') },
        { label: t('Role'), value: (o) => s(o.spec?.role) },
        {
          label: t('Platform'),
          value: (o) =>
            o.status?.platform ? `${o.status.platform.os}/${o.status.platform.arch}` : ''
        },
        { label: t('Address'), value: (o) => s(o.status?.addr) },
        {
          label: t('Host'),
          value: (o) => {
            const ids = blocking(o).map((l) => l.id);
            return ids.length ? t('lacks {ids}', { ids: ids.join(', ') }) : '';
          }
        }
      ];
    case 'Task':
      return [
        {
          label: t('State'),
          value: (o) => (o.status?.paused ? 'paused' : s(o.status?.state)),
          state: true
        },
        { label: t('Ready'), value: (o) => (o.status?.ready ? t('yes') : '') },
        { label: t('Node'), value: (o) => s(o.spec?.node), href: (o) => nodeHref(o.spec?.node) },
        { label: t('IP'), value: (o) => s(o.status?.ip) },
        { label: t('Restarts'), value: (o) => s(o.status?.restarts ?? 0) },
        { label: t('Message'), value: (o) => s(o.status?.message) }
      ];
    case 'Service':
      return [
        { label: t('Mode'), value: (o) => s(o.spec?.mode ?? 'replicated') },
        { label: t('Replicas'), value: (o) => s(o.spec?.replicas) },
        {
          label: t('Image'),
          quiet: true,
          // A tag that names another image now than the one running says
          // so, and a Linux image (run through FreeBSD's Linux ABI) too.
          value: (o) =>
            s(
              o.spec?.pod?.containers
                ?.map((c: { image: string }) => {
                  let shown = c.image;
                  if (o.status?.linuxImages && c.image in o.status.linuxImages) {
                    shown = t('{image} (Linux)', { image: shown });
                  }
                  if (o.status?.images?.moved?.[c.image]) shown = t('{image} (tag moved)', { image: shown });
                  return shown;
                })
                .join(', ')
            )
        },
        {
          label: t('Ready'),
          value: (o) =>
            o.spec?.stopped
              ? t('stopped')
              : o.spec?.paused
                ? t('paused {n}/{of}', { n: o.status?.paused ?? 0, of: o.status?.running ?? 0 })
                : o.status?.autoscale?.scaledToZero && !Number(o.status?.desired ?? 0)
                  ? t('0/0 (idle)')
                  : o.status
                    ? `${o.status.ready ?? 0}/${o.status.desired ?? 0}`
                    : '',
          tone: (o) => tone(serviceState(o))
        },
        {
          label: t('Address'),
          value: (o) => {
            const lb = o.spec?.endpoint?.loadBalancer;
            return lb ? `${lb.address} (vhid ${lb.vhid})` : s(o.status?.virtualIp);
          }
        },
        {
          label: t('Autoscale'),
          only: 'details',
          value: (o) => {
            const a = o.spec?.autoscale;
            if (!a) return '';
            const targets: string[] = [];
            if (a.cpu) targets.push(`${a.cpu}% CPU`);
            if (a.memory) targets.push(`${a.memory}% mem`);
            if (a.rps) targets.push(`${a.rps} rps`);
            if (a.concurrency) targets.push(`${a.concurrency} in-flight`);
            if (a.p95Latency) targets.push(`${a.p95Latency} p95`);
            const range = `${a.min ?? 1}–${a.max}`;
            const suffix = a.min === 0 ? ` (${t('scale to zero')})` : '';
            return targets.length ? `${range}: ${targets.join(', ')}${suffix}` : `${range}${suffix}`;
          }
        },
        {
          label: t('Traffic'),
          only: 'details',
          value: (o) => {
            const a = o.status?.autoscale;
            if (!a) return '';
            const parts: string[] = [];
            if (a.rps !== undefined && a.rps !== null) parts.push(`${Number(a.rps).toFixed(1)} rps`);
            if (a.inFlight !== undefined && a.inFlight !== null) parts.push(`${a.inFlight} in-flight`);
            if (a.p95LatencyMs !== undefined && a.p95LatencyMs !== null) parts.push(`${a.p95LatencyMs}ms p95`);
            if (a.scaledToZero) parts.push(t('scaled to zero'));
            return parts.join(' · ');
          }
        },
        {
          label: t('Roll on data change'),
          only: 'details',
          value: (o) => (o.spec?.update?.rollOnDataChange ? t('yes') : '')
        },
        {
          label: t('Data digest'),
          only: 'details',
          quiet: true,
          value: (o) => s(o.status?.dataDigest)
        }
      ];
    case 'Job':
      return [
        { label: t('State'), value: (o) => s(o.status?.state), state: true },
        { label: t('Completions'), value: (o) => s(o.spec?.completions) }
      ];
    case 'CronJob':
      return [{ label: t('Schedule'), value: (o) => s(o.spec?.schedule) }];
    case 'Volume':
      return [
        { label: t('Driver'), value: (o) => s(o.spec?.driver ?? 'zfs') },
        {
          label: t('Mode'),
          value: (o) => {
            const mode = o.spec?.volumeMode ?? 'filesystem';
            return mode === 'block' && o.spec?.sparse ? t('block (thin)') : s(mode);
          }
        },
        { label: t('Node'), value: (o) => s(o.status?.node), href: (o) => nodeHref(o.status?.node) },
        { label: t('Size'), value: (o) => s(o.spec?.size) },
        { label: t('Block size'), only: 'details', value: (o) => s(o.spec?.volblocksize) },
        { label: t('Lost'), value: (o) => s(o.status?.lost) },
        {
          // Its page says more of a move (lib/VolumeMove.svelte).
          label: t('Moving'),
          only: 'list',
          value: (o) => {
            const m = o.status?.migration;
            return m ? t('to {node}, {phase}', { node: m.to, phase: m.phase }) : '';
          },
          tone: (o) => (o.status?.migration?.message ? 'bad' : 'wait')
        },
        {
          label: t('Replica'),
          value: (o) => {
            const r = o.status?.replica;
            if (!r) return '';
            const at = r.takenMs ? new Date(r.takenMs).toLocaleString() : t('no copy yet');
            return [r.state ?? 'pending', r.node, at].filter((x) => x).join(' · ');
          }
        }
      ];
    case 'Route':
      return [
        { label: t('Host'), value: (o) => s(o.spec?.host) },
        { label: t('Path'), value: (o) => s(o.spec?.path ?? '/') },
        {
          label: t('Backends'),
          value: (o) => formatRouteBackends(o.spec),
          href: (o) => {
            const bs = routeBackends(o.spec);
            return bs.length === 1
              ? `/k/Service/${encodeURIComponent(o.metadata.namespace ?? '')}/${encodeURIComponent(bs[0].service)}`
              : '';
          }
        },
        {
          label: t('Controls'),
          quiet: true,
          value: (o) => {
            const sp = o.spec ?? {};
            const parts: string[] = [];
            if (Array.isArray(sp.matches) && sp.matches.length) parts.push(tn('1 match', '{n} matches', sp.matches.length));
            if (sp.stripPrefix) parts.push('stripPrefix');
            if (sp.rewritePath) parts.push(`→ ${sp.rewritePath}`);
            if (sp.rateLimit?.requestsPerSecond) parts.push(`${sp.rateLimit.requestsPerSecond} rps`);
            if (sp.cors?.allowOrigins?.length) parts.push('CORS');
            if (
              (sp.headers?.responseSet && Object.keys(sp.headers.responseSet).length) ||
              (Array.isArray(sp.headers?.responseRemove) && sp.headers.responseRemove.length)
            ) {
              parts.push(t('headers'));
            }
            return parts.join(', ');
          }
        },
        { label: t('Port'), only: 'details', value: (o) => s(o.spec?.port) },
        {
          label: t('Protocol'),
          quiet: true,
          value: (o) => (o.spec?.protocol === 'h2c' ? 'h2c' : 'http1')
        },
        {
          label: t('Retries'),
          only: 'details',
          value: (o) => (o.spec?.retries !== undefined && o.spec?.retries !== null ? s(o.spec.retries) : '')
        },
        {
          label: t('TLS'),
          value: (o) => {
            const tls = o.spec?.tls;
            if (!tls) return '';
            if (!tls.acme) return t('Secret {secret}', { secret: tls.secret });
            const dns = tls.acme.dns;
            if (!dns) return t('ACME, in Secret {secret}', { secret: tls.secret });
            const solver = dns.cloudflare
              ? 'cloudflare'
              : dns.rfc2136
                ? 'rfc2136'
                : dns.webhook
                  ? 'webhook'
                  : 'dns';
            return t('ACME DNS-01 ({solver}), in Secret {secret}', { solver, secret: tls.secret });
          }
        },
        {
          label: t('Certificate'),
          value: (o) => routeCertificate(o).text,
          tone: (o) => routeCertificate(o).tone
        },
        {
          label: t('ACME challenge'),
          only: 'details',
          value: (o) => {
            const acme = o.spec?.tls?.acme;
            if (!acme) return '';
            const dns = acme.dns;
            if (!dns) return 'HTTP-01';
            const solver = dns.cloudflare
              ? 'cloudflare'
              : dns.rfc2136
                ? 'rfc2136'
                : dns.webhook
                  ? 'webhook'
                  : 'dns';
            return `DNS-01 (${solver})`;
          }
        },
        {
          label: t('ACME authority'),
          only: 'details',
          value: (o) => {
            const acme = o.spec?.tls?.acme;
            if (!acme) return '';
            const dir = s(acme.directory ?? LETS_ENCRYPT);
            const who = dir === LETS_ENCRYPT ? t('Let’s Encrypt') : dir;
            return acme.email ? t('{authority}, as {email}', { authority: who, email: acme.email }) : who;
          }
        },
        {
          label: t('Why'),
          only: 'details',
          value: (o) => {
            const a = o.status?.acme;
            if (!a?.error) return '';
            return a.failures > 1 ? t('{error} ({n} failures in a row)', { error: a.error, n: a.failures }) : s(a.error);
          }
        },
        {
          label: t('Next try'),
          only: 'details',
          value: (o) => (o.status?.acme?.retryAt ? new Date(o.status.acme.retryAt).toLocaleString() : '')
        }
      ];
    case 'NetworkPolicy':
      return [
        { label: t('Services'), value: (o) => labels(o.spec?.services) || t('all') },
        { label: t('Ingress rules'), value: (o) => s(o.spec?.ingress?.length ?? 0) },
        {
          label: t('Egress'),
          value: (o) =>
            o.spec?.egress === undefined || o.spec?.egress === null
              ? t('not limited')
              : tn('{n} rule', '{n} rules', o.spec.egress.length)
        }
      ];
    case 'ImagePolicy':
      return [
        { label: t('Images'), value: (o) => s(o.spec?.images?.join(', ')), quiet: true },
        { label: t('Keys'), value: (o) => s(o.spec?.keys?.length ?? 0) },
        { label: t('Mode'), value: (o) => s(o.spec?.mode ?? 'enforce') },
        {
          label: t('Attestations'),
          value: (o) =>
            ((o.spec?.attestations ?? []) as string[])
              .map((u) => u.replace(/^https:\/\//, ''))
              .join(', ')
        }
      ];
    case 'BackupTarget':
      return [
        {
          label: t('Where'),
          value: (o) =>
            o.spec?.ssh
              ? `${o.spec.ssh.user}@${o.spec.ssh.host}:${o.spec.ssh.dataset}`
              : o.spec?.s3
                ? `s3://${o.spec.s3.bucket}/${o.spec.s3.prefix ?? ''}`
                : s(o.spec?.directory?.path)
        },
        {
          label: t('Kind'),
          value: (o) => (o.spec?.ssh ? t('ZFS over SSH') : o.spec?.s3 ? t('S3 bucket') : t('directory'))
        }
      ];
    case 'LogSink': {
      type NodeSink = {
        sent?: number;
        dropped?: number;
        errors?: number;
        bufferedBytes?: number;
        lastError?: string;
      };
      const nodeEntries = (o: LObject): [string, NodeSink][] =>
        Object.entries((o.status?.nodes ?? {}) as Record<string, NodeSink>);
      const sum = (o: LObject, field: 'sent' | 'dropped' | 'bufferedBytes') =>
        nodeEntries(o).reduce((acc, [, n]) => acc + Number(n?.[field] ?? 0), 0);
      const firstError = (o: LObject) => {
        const hit = nodeEntries(o).find(([, n]) => Boolean(n?.lastError));
        return hit ? `${hit[0]}: ${hit[1].lastError}` : '';
      };
      return [
        {
          label: t('Destination'),
          value: (o) =>
            o.spec?.loki
              ? 'loki'
              : o.spec?.otlp
                ? 'otlp'
                : o.spec?.s3
                  ? 's3'
                  : o.spec?.syslog
                    ? 'syslog'
                    : ''
        },
        {
          label: t('Scope'),
          value: (o) => {
            if (o.spec?.allNamespaces) return t('all namespaces');
            const svc = o.spec?.service as string | undefined;
            const sel = (o.spec?.selector as Record<string, string> | undefined) ?? {};
            const parts: string[] = [];
            if (svc) parts.push(svc);
            const pairs = Object.entries(sel).map(([k, v]) => `${k}=${v}`);
            if (pairs.length) parts.push(pairs.join(', '));
            return parts.length ? parts.join(' · ') : t('all in namespace');
          }
        },
        { label: t('Sent'), value: (o) => String(sum(o, 'sent')) },
        { label: t('Dropped'), value: (o) => String(sum(o, 'dropped')) },
        {
          label: t('Buffered'),
          only: 'details',
          value: (o) => {
            const b = sum(o, 'bufferedBytes');
            return b >= 1024 * 1024
              ? `${(b / (1024 * 1024)).toFixed(1)} MiB`
              : b >= 1024
                ? `${(b / 1024).toFixed(1)} KiB`
                : `${b} B`;
          }
        },
        { label: t('State'), value: (o) => (firstError(o) ? 'failing' : 'ready'), state: true },
        { label: t('Why'), value: (o) => firstError(o) }
      ];
    }
    case 'AlertReceiver':
      return [
        {
          label: t('Sends by'),
          value: (o) =>
            o.spec?.webhook ? t('webhook') : o.spec?.ntfy ? 'ntfy' : o.spec?.smtp ? t('mail') : ''
        },
        {
          label: t('Chooses'),
          value: (o) =>
            [
              o.spec?.severity === 'critical' ? t('critical only') : t('every severity'),
              o.spec?.namespaces?.length
                ? (o.spec.namespaces as string[]).map((n) => n || t('the cluster')).join(', ')
                : '',
              o.spec?.kinds?.length ? (o.spec.kinds as string[]).join(', ') : ''
            ]
              .filter(Boolean)
              .join(' · ')
        },
        {
          label: t('Delivered'),
          value: (o) =>
            o.status?.deliveredMs ? new Date(o.status.deliveredMs).toLocaleString() : t('not yet')
        },
        { label: t('State'), value: (o) => (o.status?.error ? 'failing' : 'ready'), state: true },
        { label: t('Why'), value: (o) => s(o.status?.error) }
      ];
    case 'Build':
      return [
        { label: t('Phase'), value: (o) => s(o.status?.phase ?? 'Pending'), state: true },
        { label: t('Image'), value: (o) => s(o.spec?.image), quiet: true },
        {
          label: t('Source'),
          value: (o) => s(o.spec?.source?.git?.url ?? (o.spec?.source?.containerfile ? t('Containerfile') : ''))
        },
        { label: t('Node'), value: (o) => s(o.status?.node), href: (o) => nodeHref(o.status?.node) },
        { label: t('Pushed'), value: (o) => s(o.status?.pinned) },
        { label: t('Why'), value: (o) => s(o.status?.message) }
      ];
    case 'GitRepo':
      return [
        {
          label: t('State'),
          value: (o) => (o.spec?.suspend ? 'suspended' : s(o.status?.phase ?? 'pending')),
          state: true
        },
        { label: t('Repository'), value: (o) => s(o.spec?.url), quiet: true, only: 'details' },
        { label: t('Ref'), value: (o) => s(o.spec?.ref || 'HEAD') },
        { label: t('Path'), value: (o) => s(o.spec?.path || '.'), only: 'details' },
        {
          label: t('Commit'),
          value: (o) => {
            const c = s(o.status?.commit);
            return c.length > 10 ? c.slice(0, 10) : c;
          },
          quiet: true
        },
        {
          label: t('Managed'),
          value: (o) => String((o.status?.managed as unknown[] | undefined)?.length ?? 0)
        },
        {
          label: t('Interval'),
          only: 'details',
          value: (o) => `${o.spec?.intervalSeconds ?? 60}s`
        },
        {
          label: t('Prune'),
          only: 'details',
          value: (o) => (o.spec?.prune ? t('yes') : t('no'))
        },
        {
          label: t('Last sync'),
          value: (o) => (o.status?.lastSyncAt ? new Date(o.status.lastSyncAt).toLocaleString() : '')
        },
        { label: t('Message'), value: (o) => s(o.status?.message), only: 'details' }
      ];
    case 'Secret':
      return [
        {
          label: t('Source'),
          value: (o) => {
            const ext = o.spec?.external as Record<string, unknown> | undefined;
            if (!ext) return t('static');
            if (ext.vault) return 'vault';
            if (ext.aws) return 'aws';
            if (ext.s3) return 's3';
            if (ext.age) return 'age';
            return t('external');
          }
        },
        {
          label: t('State'),
          value: (o) => (o.spec?.external ? s(o.status?.state ?? 'pending') : ''),
          state: true
        },
        {
          label: t('Last sync'),
          value: (o) => (o.status?.lastSync ? new Date(o.status.lastSync).toLocaleString() : '')
        },
        { label: t('Digest'), only: 'details', quiet: true, value: (o) => s(o.status?.digest) },
        { label: t('Message'), only: 'details', value: (o) => s(o.status?.message) }
      ];
    case 'RoleBinding':
      return [
        { label: t('User'), value: (o) => s(o.spec?.user) },
        { label: t('Group'), value: (o) => s(o.spec?.group) },
        { label: t('Role'), value: (o) => s(o.spec?.role) }
      ];
    default:
      return [];
  }
}

/** A colour class for a state. */
export function tone(state: string): string {
  switch (state.toLowerCase()) {
    case 'succeeded':
    case 'ready':
    case 'running':
    case 'complete':
    case 'active':
    case 'healthy':
    case 'synced':
      return 'good';
    case 'pending':
    case 'starting':
    case 'preparing':
    case 'assigned':
    case 'suspect':
    case 'draining':
    case 'paused':
    case 'stale':
    case 'forming':
    case 'degraded':
    case 'failing-over':
    case 'syncing':
    case 'drifted':
    case 'suspended':
      return 'wait';
    case 'error':
    case 'failed':
    case 'failing':
    case 'rejected':
    case 'down':
    case 'orphaned':
    case 'split':
      return 'bad';
    default:
      return '';
  }
}
