// What the Topology page draws, apart from drawing it: the layout's
// measures, what each Service publishes, the connections seen summed
// between Services, and how each thing's health and second line read.
// Pure, so `npm test` checks it without a browser.
import { bytes, type ConnectionEdge, type ConnectionEnd, type LObject, type Operation, type ReachEdge } from './api.ts';
import { t, tn } from './i18n.svelte.ts';
import type { PublishedPort } from './topology-menu.svelte.ts';

// A row's least height; a service's row grows with its tasks, each
// TASK_STEP below the last, so they never reach into the next row.
export const ROW = 112;
export const TASK_STEP = 52;
export const HEADER_H = 34;
export const X_ROUTE = 24;
export const ROUTE_W = 168;
export const X_SVC_CX = 300;
export const SVC_R = 30;
export const X_TASK = 440;
export const TASK_W = 188;
export const TASK_H = 44;
export const X_VOL = 700;
export const VOL_W = 172;
export const BOX_H = 46;
// Node bands, in the pods' column.
export const BAND_HEAD = 28;
export const BAND_PAD = 10;
export const BAND_GAP = 14;
export const BAND_X = X_TASK - 12;
export const BAND_W = TASK_W + 24;
/** How many node colours there are before they repeat. */
export const NODE_HUES = 6;

export type Published = PublishedPort;
/** Connections seen from one end to a Service, summed over ports and ways. */
export type Seen = { from: string; to: string; n: number; what: string[] };
/** A node's band: its pods, where it starts and how tall it is. */
export type Band = { node: string; tasks: LObject[]; top: number; h: number };
/** A Service's mounts of a Volume: by every task, or by the task in
 * `slot` alone (a stateful one's claim, a Volume per ordinal). */
export type Use = { service: string; volume: string; slot?: number };

/** Each port a service publishes outside the cluster: through the routing
 * mesh on every node (`ingress`), or on the nodes running its tasks. */
export function publishedPorts(services: LObject[]): Published[] {
  return services.flatMap((s) => {
    const got: { port: number; protocol?: string; publishedPort: number }[] = s.status?.publishedPorts ?? [];
    return ((s.spec?.endpoint?.ports ?? []) as { port: number; protocol?: string; publish?: string }[])
      .filter((p) => p.publish === 'ingress' || p.publish === 'host')
      .map((p) => {
        const protocol = p.protocol ?? 'tcp';
        const pub = got.find((g) => g.port === p.port && (g.protocol ?? 'tcp') === protocol);
        return {
          service: s.metadata.name,
          what: `${p.port}/${protocol}`,
          at: pub?.publishedPort ?? null,
          host: p.publish === 'host'
        };
      });
  });
}

/** What runs, or last tried to, in each of a Service's slots: the task
 * there that is not over, else its newest that failed. A task that failed
 * stays recorded once another replaced it, which drew a pod that runs no
 * jail beside the one that does (seen 2026-11-27, after an outage). Tasks
 * that were shut down are gone. */
export function currentTasks(tasks: LObject[]): LObject[] {
  const over = (tk: LObject) => ['failed', 'rejected', 'complete'].includes(tk.status?.state);
  const attempt = (tk: LObject) => Number(/-(\d+)$/.exec(tk.metadata.name)?.[1] ?? 0);
  const slots = new Map<string, LObject[]>();
  for (const tk of tasks) {
    if (tk.status?.state === 'shutdown') continue;
    const key = `${tk.spec?.service ?? ''}/${tk.spec?.slot ?? tk.spec?.node ?? tk.metadata.name}`;
    slots.set(key, [...(slots.get(key) ?? []), tk]);
  }
  return [...slots.values()].flatMap((list) => {
    const live = list.filter((tk) => !over(tk));
    if (live.length) return live;
    return [list.reduce((a, b) => (attempt(b) > attempt(a) ? b : a))];
  });
}

/** The Volumes each Service mounts: those it names, and a stateful one's
 * claims, `<claim>-<service>-<ordinal>` for each ordinal it wants (a
 * database's members drew no line to their data before). */
export function volumeUses(services: LObject[]): Use[] {
  return services.flatMap((s) => {
    const name = s.metadata.name;
    const ordinals = s.spec?.mode === 'stateful' ? Number(s.spec?.replicas ?? 1) : 0;
    return ((s.spec?.pod?.volumes ?? []) as { name: string; volume?: { name: string }; claim?: object }[]).flatMap(
      (v): Use[] => {
        if (v.volume) return [{ service: name, volume: v.volume.name }];
        if (!v.claim) return [];
        return Array.from({ length: ordinals }, (_, n) => ({ service: name, volume: `${v.name}-${name}-${n}`, slot: n }));
      }
    );
  });
}

/** The one node all of a Service's tasks are on, if they are on one: a
 * move there would move nothing (Topology asked to move it anyway). */
export function onlyOn(s: LObject, tasks: LObject[]): string {
  const on = new Set(
    tasks.filter((tk) => tk.spec?.service === s.metadata.name && tk.spec?.node).map((tk) => tk.spec.node as string)
  );
  return on.size === 1 ? [...on][0] : '';
}

/** A replicated database's log streaming: from its primary's task to each
 * replica's, as the Service's status last said. */
export type Wal = {
  service: string;
  member: string;
  from: string;
  to: string;
  streaming: boolean;
  synchronous: boolean;
  lagBytes: number | null;
  lagUnit?: 'tx';
  recovering?: boolean;
  recoveryPercent?: number | null;
};

type PositionStatus = {
  term?: number;
  offset?: string | number;
};

type MemberStatus = {
  task?: string;
  role?: string;
  streaming?: boolean;
  synchronous?: boolean;
  position?: PositionStatus;
  lag?: { bytes?: string | number };
  detail?: Record<string, unknown>;
};

/** True lag behind the primary: the larger of the primary-to-replica position
 * gap (when both are on the same term) and the replica's own reported lag
 * (which for PostgreSQL is only receive-vs-replay lag on the replica). */
export function replicaLag(
  primaryPos: PositionStatus | undefined,
  memberPos: PositionStatus | undefined,
  reported: string | number | undefined
): number | null {
  const rep = reported === undefined ? null : Number(reported);
  let gap: number | null = null;
  if (
    primaryPos?.offset !== undefined &&
    memberPos?.offset !== undefined &&
    primaryPos.term !== undefined &&
    primaryPos.term === memberPos.term
  ) {
    try {
      const diff = BigInt(primaryPos.offset) - BigInt(memberPos.offset);
      gap = diff > 0n ? Number(diff) : 0;
    } catch {
      gap = Math.max(0, Number(primaryPos.offset) - Number(memberPos.offset));
    }
  }
  if (rep !== null && gap !== null) return Math.max(rep, gap);
  return gap ?? rep;
}

/** The log each replicated database streams, primary to replica. */
export function walLinks(services: LObject[]): Wal[] {
  return services.flatMap((s) => {
    const r = s.status?.replication as
      | {
          primary?: string;
          primaryPosition?: PositionStatus;
          describe?: { database?: string };
          members?: Record<string, MemberStatus>;
        }
      | undefined;
    const members = r?.members ?? {};
    const from = r?.primary ? members[r.primary]?.task : undefined;
    if (!from) return [];
    const primaryPos = r?.primaryPosition ?? (r?.primary ? members[r.primary]?.position : undefined);
    const engine = String(r?.describe?.database ?? s.spec?.replication?.plugin ?? '').toLowerCase();
    const isTx = engine === 'mysql' || engine === 'mariadb';
    return Object.entries(members)
      .filter(([m, x]) => m !== r!.primary && x.role === 'replica' && x.task)
      .map(([m, x]) => {
        const wal: Wal = {
          service: s.metadata.name,
          member: m,
          from,
          to: x.task!,
          streaming: !!x.streaming,
          synchronous: !!x.synchronous,
          lagBytes: replicaLag(primaryPos, x.position, x.lag?.bytes)
        };
        if (isTx) wal.lagUnit = 'tx';
        if (x.detail?.recovering === true) {
          wal.recovering = true;
          wal.recoveryPercent =
            typeof x.detail.recoveryPercent === 'number' ? x.detail.recoveryPercent : null;
        }
        return wal;
      });
  });
}

/** Each replicated database member's role, by its task's name: `primary`
 * or `replica`, as the Service's status last said. A pod's name says its
 * ordinal, not its role, which a failover or handback changes. */
export function memberRoles(services: LObject[]): Map<string, 'primary' | 'replica'> {
  const roles = new Map<string, 'primary' | 'replica'>();
  for (const s of services) {
    const members = (s.status?.replication?.members ?? {}) as Record<string, MemberStatus>;
    for (const x of Object.values(members)) {
      if (x.task && (x.role === 'primary' || x.role === 'replica')) roles.set(x.task, x.role);
    }
  }
  return roles;
}

/** Where a ZFS Volume's replica is kept, how it stands and when it was last
 * copied (ms since the epoch), if it has one. */
export function volumeReplica(
  v: LObject | undefined
): { node: string; state: string; at: number | null; copying: boolean } | null {
  const r = v?.status?.replica as { node?: string; state?: string; takenMs?: number; copyingMs?: number } | undefined;
  if (!r?.node) return null;
  return { node: r.node, state: r.state ?? '', at: r.takenMs ?? null, copying: r.copyingMs != null };
}

export type EdgeBadge = {
  text: string;
  tone: 'good' | 'wait' | 'bad' | 'copy';
  detail?: string;
};

/** Parses a percentage from plugin prepare progress lines, such as
 * `pg_basebackup: 1024/12288 kB (8%), 0/1 tablespace` or `pg_rewind: ... (50%)`. */
export function parseProgressPercent(message: string | undefined): number | null {
  if (!message) return null;
  const m = message.match(/\((\d+(?:\.\d+)?)%\)|(\d+(?:\.\d+)?)%/);
  if (!m) return null;
  const n = Number(m[1] ?? m[2]);
  if (!Number.isFinite(n)) return null;
  return Math.max(0, Math.min(100, Math.round(n)));
}

/** Percentage complete for a running byte transfer with an estimated total,
 * capped at 99% until the transfer settles. */
export function transferPercent(sentBytes: number, totalBytes: number | undefined): number | null {
  if (!totalBytes || totalBytes <= 0) return null;
  return Math.max(0, Math.min(99, Math.round((sentBytes / totalBytes) * 100)));
}

/** Label shown on a database WAL replication line. */
export function walBadge(
  w: Wal,
  replicaTask: LObject | undefined,
  service: LObject | undefined,
  ops: Operation[],
  namespace: string
): EdgeBadge {
  const fmtLag = (n: number) =>
    w.lagUnit === 'tx' ? `${n} tx ${t('lag')}` : `${bytes(n)} ${t('lag')}`;
  if (w.streaming) {
    if (w.lagBytes === 0) return { text: '100%', tone: 'good' };
    if (w.lagBytes !== null && w.lagBytes > 0) {
      return { text: fmtLag(w.lagBytes), tone: 'wait' };
    }
    return { text: t('sync'), tone: 'good' };
  }
  const msg = typeof replicaTask?.status?.message === 'string' ? replicaTask.status.message : undefined;
  const pct = parseProgressPercent(msg);
  if (pct !== null) {
    return { text: `${pct}%`, tone: 'wait', detail: msg };
  }
  const seedOp = ops.find(
    (o) =>
      o.state === 'running' &&
      o.kind === 'replica-copy' &&
      o.target.kind === 'Service' &&
      o.target.namespace === namespace &&
      o.target.name === w.service &&
      (!w.member || o.what.includes(w.member))
  );
  if (seedOp) {
    const p = transferPercent(seedOp.bytes, seedOp.totalBytes);
    if (p !== null) {
      return {
        text: `${p}%`,
        tone: 'wait',
        detail: `${bytes(seedOp.bytes)} / ${bytes(seedOp.totalBytes!)}`
      };
    }
    if (seedOp.bytes > 0) return { text: bytes(seedOp.bytes), tone: 'wait' };
    return { text: '0%', tone: 'wait' };
  }
  const seed = (service?.status?.seeding as Record<string, { phase?: string; bytes?: number | string }> | undefined)?.[
    w.member
  ];
  if (seed?.phase === 'seeding') {
    const b = Number(seed.bytes ?? 0);
    return { text: b > 0 ? bytes(b) : '0%', tone: 'wait' };
  }
  if (w.recovering) {
    const pct = w.recoveryPercent;
    if (pct !== null && pct !== undefined) {
      return {
        text: `${t('replay')} ${pct}%`,
        tone: 'wait',
        detail: t('replaying local WAL ({pct}%)', { pct })
      };
    }
    return { text: t('replaying'), tone: 'wait', detail: t('replaying local WAL') };
  }
  if (w.lagBytes !== null && w.lagBytes > 0) {
    return { text: fmtLag(w.lagBytes), tone: 'wait' };
  }
  return { text: t('waiting'), tone: 'wait' };
}

/** Label shown on a ZFS Volume replica line. */
export function copyBadge(
  c: { name: string; state: string; copying: boolean },
  ops: Operation[],
  namespace: string
): EdgeBadge | null {
  const op = ops.find(
    (o) =>
      o.state === 'running' &&
      o.kind === 'replica-copy' &&
      o.target.kind === 'Volume' &&
      o.target.namespace === namespace &&
      o.target.name === c.name
  );
  if (op) {
    const p = transferPercent(op.bytes, op.totalBytes);
    if (p !== null) {
      return {
        text: `${p}%`,
        tone: 'wait',
        detail: `${bytes(op.bytes)} / ${bytes(op.totalBytes!)}`
      };
    }
    if (op.bytes > 0) return { text: bytes(op.bytes), tone: 'wait' };
    return { text: '0%', tone: 'wait' };
  }
  if (c.copying) return { text: t('syncing'), tone: 'wait' };
  if (c.state === 'ready') return { text: '100%', tone: 'copy' };
  if (c.state === 'stale') return { text: t('stale'), tone: 'wait' };
  if (c.state === 'failed') return { text: t('failed'), tone: 'bad' };
  if (c.state === 'pending') return { text: '0%', tone: 'wait' };
  return null;
}

/** Pill width for a short SVG edge badge. */
export function edgePillWidth(text: string): number {
  return Math.max(32, Math.round(text.length * 5.8 + 10));
}

/** Exact midpoint on the WAL cubic Bézier curve, clamped inside the gutter
 * when the Volumes column is shown so it never overlaps a Volume card. */
export function walLabelPos(
  from: number,
  to: number,
  pillW: number,
  hasVolumes: boolean
): { x: number; y: number } {
  const x = X_TASK + TASK_W;
  const bulge = Math.min(70, 22 + Math.abs(to - from) / 3);
  const rawX = x + 0.75 * bulge + 0.75;
  const clampedX = hasVolumes ? Math.min(rawX, X_VOL - pillW / 2 - 4) : rawX;
  return { x: clampedX, y: (from + to) / 2 };
}

/** Point on the ZFS replica cubic Bézier curve (t = 0.35 from the Volume end)
 * so multiple Volumes replicating to the same node keep separated badges. */
export function copyLabelPos(y0: number, y1: number): { x: number; y: number } {
  const t0 = 0.35;
  const u = 1 - t0;
  const x0 = X_VOL;
  const x1 = X_VOL - 40;
  const x2 = BAND_X + BAND_W + 40;
  const x3 = BAND_X + BAND_W + 2;
  const x = u * u * u * x0 + 3 * u * u * t0 * x1 + 3 * u * t0 * t0 * x2 + t0 * t0 * t0 * x3;
  const y = (u * u * u + 3 * u * u * t0) * y0 + (3 * u * t0 * t0 + t0 * t0 * t0) * y1;
  return { x, y };
}

/** What the nodes saw: between two of `shown`'s Services, summed over
 * ports and ways (`between`); and into each from anything but another of
 * them (`into`). */
export function seenSummary(seen: ConnectionEdge[], shown: (service: string) => boolean) {
  const isSvc = (e: ConnectionEnd) => e.kind === 'service' && shown(e.name);
  const between = new Map<string, Seen>();
  const into = new Map<string, Seen>();
  for (const e of seen) {
    if (isSvc(e.from) && isSvc(e.to)) {
      if (e.from.name === e.to.name) continue;
      const key = `${e.from.name}>${e.to.name}`;
      const s = between.get(key) ?? { from: e.from.name, to: e.to.name, n: 0, what: [] };
      s.n += e.connections;
      s.what.push(`${e.port}/${e.protocol}`);
      between.set(key, s);
    } else if (isSvc(e.to)) {
      const s = into.get(e.to.name) ?? { from: '', to: e.to.name, n: 0, what: [] };
      s.n += e.connections;
      s.what.push(endName(e.from));
      into.set(e.to.name, s);
    }
  }
  return { between: [...between.values()], into: [...into.values()] };
}

/** A line's width for `n` connections: wider for more, up to about four
 * times as wide. */
export const width = (n: number) => 1.4 + Math.min(3.6, Math.log2(n + 1));
export const conns = (n: number) => tn('1 connection', '{n} connections', n);

/** One end of a connection, as a person reads it. */
export function endName(e: ConnectionEnd) {
  switch (e.kind) {
    case 'service':
      return e.name;
    case 'job':
      return t('Job {name}', { name: e.name });
    case 'node':
      return t('node {name}', { name: e.name });
    case 'namespace':
      return t('other namespaces');
    default:
      return t('outside');
  }
}

/** What a connection was made to. */
export const viaNote = (e: ConnectionEdge) =>
  e.via === 'service' ? t('to its service address') : e.via === 'published' ? t('to a published port') : t('to the task');

/** The ports a reach edge allows. */
export const ports = (e: ReachEdge) =>
  e.all_ports ? t('all ports') : e.ports.map((p) => `${p.port}/${p.protocol}`).join(', ');

export const isVm = (s: LObject) => Boolean((s.spec?.pod?.containers ?? []).some((c: { vm?: unknown }) => c.vm));
export const isDb = (s: LObject) =>
  /postgres|mysql|maria|redis|mongo|sqlite|db/i.test(`${s.metadata.name} ${s.spec?.pod?.containers?.[0]?.image ?? ''}`);

/** The container ports a Service's pod declares. */
export function containerPorts(s: LObject): number[] {
  const list: number[] = [];
  for (const c of s.spec?.pod?.containers ?? []) {
    for (const p of c.ports ?? []) {
      if (p.containerPort) list.push(p.containerPort);
    }
  }
  return list;
}

/** A Service's health: `idle` when it wants none, `good` when all it wants
 * are ready, `bad` when none are, `wait` between. */
export function serviceHealth(s: LObject) {
  const st = s.status;
  if (!st) return 'wait';
  if ((st.desired ?? 0) === 0) return 'idle';
  return (st.ready ?? 0) >= st.desired ? 'good' : (st.ready ?? 0) === 0 ? 'bad' : 'wait';
}

export function taskHealth(tk: LObject) {
  const st = tk.status?.state;
  if (st === 'running') return 'good';
  if (st === 'failed' || st === 'rejected') return 'bad';
  return 'wait';
}

export function nodeHealth(n: LObject | undefined) {
  const st = n?.status?.state;
  if (st === 'ready') return 'good';
  if (st === 'down') return 'bad';
  return st ? 'wait' : '';
}

/** A node's role and state, and its availability when not active. */
export function nodeNote(n: LObject | undefined) {
  if (!n) return '';
  const parts = [n.spec?.role ?? 'worker', n.status?.state ?? 'unknown'];
  const av = n.spec?.availability;
  if (av && av !== 'active') parts.push(av);
  return parts.join(' · ');
}

export const svcNote = (s: LObject) =>
  s.status
    ? t('{ready}/{desired} ready', { ready: s.status.ready ?? 0, desired: s.status.desired ?? 0 })
    : t('not yet placed');

// What a route and a published port show on their second line, and so
// what their links are named by first.
export const routeAddress = (r: LObject) =>
  `${r.spec?.host ?? ''}${r.spec?.path && r.spec.path !== '/' ? r.spec.path : ''}`;
export const portShown = (p: Published) => `${p.at === null ? p.what : `:${p.at}`} → ${p.what.split('/')[0]}`;
export const portWhere = (p: Published) =>
  p.at === null ? t('not published yet') : p.host ? t('on nodes running it') : t('on every node');

/** The namespace a page of one namespace shows with **All I can see**
 * chosen: the first of `mine` (the namespaces the user has a role in, or
 * every one for the admin) that has Services, else the first of them, else
 * `default`. `withServices` holds the namespaces that have Services, as far
 * as they are known (empty when not). The admin's list was always empty,
 * so the admin always saw `default`, whatever had Services. */
export function homeNamespace(mine: string[], withServices: string[]): string {
  const has = new Set(withServices);
  return mine.find((n) => has.has(n)) ?? mine[0] ?? withServices.slice().sort()[0] ?? 'default';
}

/** A click that the page handles itself rather than following its link:
 * the main button, no modifier (those open the link in a new tab or
 * window, as the browser does). */
export function plainClick(e: Pick<MouseEvent, 'button' | 'ctrlKey' | 'metaKey' | 'shiftKey' | 'altKey'>) {
  return e.button === 0 && !e.ctrlKey && !e.metaKey && !e.shiftKey && !e.altKey;
}

/** Whether a Service or Volume may be dragged onto a node: only with the
 * pods grouped by node (the node boxes are the drop targets), with the
 * right to change the namespace, and with a node that takes tasks. */
export function canDragToNode(byNode: boolean, writable: boolean, nodes: string[]) {
  return byNode && writable && nodes.length > 0;
}

/** The map's hint, saying what dragging does as it is now. */
export function canvasHint(byNode: boolean, dragToNode: boolean) {
  if (dragToNode) {
    return t('Drag to move around; drag a Service or Volume onto a node to move it there; right-click for more');
  }
  return byNode
    ? t('Drag to move around; right-click for more')
    : t('Drag to move around; group pods by node to drag a Service or Volume onto a node; right-click for more');
}

/** Each row's top, from the heights of those before it. */
export function tops(heights: number[]): number[] {
  const out: number[] = [];
  let top = HEADER_H;
  for (const h of heights) {
    out.push(top);
    top += h;
  }
  return out;
}

/** Node bands: each node's pods (in their services' order, then by name),
 * then those not placed on one yet. `order` gives a Service's row. */
export function nodeBands(tasks: LObject[], nodeNames: string[], order: Map<string, number>): Band[] {
  const shown = tasks
    .filter((tk) => order.has(tk.spec?.service))
    .sort(
      (a, b) =>
        order.get(a.spec.service)! - order.get(b.spec.service)! || a.metadata.name.localeCompare(b.metadata.name)
    );
  const groups = nodeNames.map((node) => ({ node, tasks: shown.filter((tk) => tk.spec?.node === node) }));
  const unplaced = shown.filter((tk) => !tk.spec?.node);
  if (unplaced.length) groups.push({ node: '', tasks: unplaced });
  let top = HEADER_H;
  return groups.map((g) => {
    const h = BAND_HEAD + Math.max(1, g.tasks.length) * TASK_STEP + BAND_PAD;
    const band = { ...g, top, h };
    top += h + BAND_GAP;
    return band;
  });
}
