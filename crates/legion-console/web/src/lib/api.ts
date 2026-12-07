// The gateway's API (DESIGN.md §3.9). Every call is made by the gateway as
// the signed-in user, so what comes back is what the CLI would show them.
import { t } from '#lib/i18n.svelte.ts';
import { live } from '#lib/live.svelte.ts';

export interface Meta {
  name: string;
  namespace?: string;
  uid: string;
  version: number;
  generation: number;
  labels?: Record<string, string>;
}

export interface LObject {
  apiVersion: string;
  kind: string;
  metadata: Meta;
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  spec: any;
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  status: any;
}

export interface Me {
  name: string;
  role: 'admin' | 'user';
  all: boolean;
  namespaces: Record<string, string>;
  /** The token every write carries (DESIGN.md §3.9); not sent to
   * another cluster's page. */
  csrf: string;
  /** This cluster's name, as its console settings give it. */
  cluster?: string;
}

export interface KindInfo {
  kind: string;
  clusterScoped: boolean;
}

export interface Status {
  node: string;
  name: string;
  leader: string | null;
  state: string;
  term: number;
  version: number;
  protocol: number;
  /** Each manager; a witness votes, runs no tasks and never leads. */
  members: { id: string; addr: string; voter: boolean; witness?: boolean; name?: string }[];
  /** This manager is a witness. */
  witness?: boolean;
  /** The leader by name, empty if none or not known yet. */
  leaderName?: string;
}

export class ApiError extends Error {
  constructor(
    public status: number,
    message: string
  ) {
    super(message);
  }
}

/** Called when a request finds the session gone, to send the user to sign in. */
let onSignedOut: () => void = () => {};
export function whenSignedOut(f: () => void) {
  onSignedOut = f;
}

/** The signed-in session's token for writes, from `/api/me`. */
let csrf = '';
export function setToken(token: string) {
  csrf = token;
}

/** How long to wait before asking again, after each failed try of a read. */
export const READ_RETRIES = [500, 1000];

/**
 * `send` tried again after each of `waits` (ms) while it fails without an
 * answer (the connection dropped, a network change): a read is safe to
 * repeat, so a blip does not leave a page saying "Failed to fetch". A
 * change (`retry` false) is sent once, as it may have gone through.
 */
export async function sendRetrying(
  send: () => Promise<Response>,
  retry: boolean,
  waits: number[] = READ_RETRIES,
  sleep: (ms: number) => Promise<void> = (ms) => new Promise((r) => setTimeout(r, ms))
): Promise<Response> {
  for (const wait of retry ? waits : []) {
    try {
      return await send();
    } catch {
      await sleep(wait);
    }
  }
  return send();
}

async function call<T>(method: string, path: string, body?: unknown): Promise<T> {
  const headers: Record<string, string> = {};
  if (body !== undefined) headers['content-type'] = 'application/json';
  if (method !== 'GET' && csrf) headers['x-legion-csrf'] = csrf;
  const res = await sendRetrying(
    () =>
      fetch(path, {
        method,
        credentials: 'same-origin',
        headers,
        body: body === undefined ? undefined : JSON.stringify(body)
      }),
    method === 'GET'
  );
  if (res.status === 204) return undefined as T;
  const data = await res.json().catch(() => ({}));
  if (res.status === 401) onSignedOut();
  if (!res.ok) throw new ApiError(res.status, data.error ?? res.statusText);
  return data as T;
}

const q = (ns: string) => (ns ? `?namespace=${encodeURIComponent(ns)}` : '');

export const api = {
  login: (code: string) =>
    call<{ name: string; role: string; expires_ms: number }>('POST', '/api/login', { code }),
  logout: () => call<void>('POST', '/api/logout'),
  me: () => call<Me>('GET', '/api/me'),
  kinds: () => call<KindInfo[]>('GET', '/api/kinds'),
  list: (kind: string, namespace = '') =>
    call<{ objects: LObject[]; version: number }>(
      'GET',
      `/api/objects/${encodeURIComponent(kind)}${q(namespace)}`
    ),
  get: (kind: string, namespace: string, name: string) =>
    call<LObject>(
      'GET',
      `/api/objects/${encodeURIComponent(kind)}/${encodeURIComponent(namespace || '_')}/${encodeURIComponent(name)}`
    ),
  usage: (namespace = '') => call<{ nodes: NodeUsage[] }>('GET', `/api/usage${q(namespace)}`),
  /** The cluster's single points of failure, as `legion ha`. */
  availability: (namespace = '') => call<HaReport>('GET', `/api/availability${q(namespace)}`),
  /** What may reach what among a namespace's services, as `legion reach`. */
  reach: (namespace: string) =>
    call<Reach>('GET', `/api/reach${q(namespace)}`),

  // Writes, as the user, each checked by the API as the CLI's are.
  manifest: (kind: string, namespace: string, name: string) =>
    call<{ yaml: string; version: number }>('GET', `/api/manifest/${path(kind, namespace, name)}`),
  apply: (body: {
    yaml?: string;
    object?: unknown;
    dryRun?: boolean;
    expectedVersion?: number;
  }) => call<{ results: ApplyResult[] }>('POST', '/api/apply', body),
  remove: (kind: string, namespace: string, name: string, version?: number) =>
    call<{ version: number }>(
      'DELETE',
      `/api/objects/${path(kind, namespace, name)}${version === undefined ? '' : `?version=${version}`}`
    ),
  /** A namespace with everything in it: its workloads first, its Volumes
   * last; answered once it has all gone, which can take minutes. */
  removeNamespaceWithContents: (name: string) =>
    call<{ version: number }>('DELETE', `/api/objects/${path('Namespace', '', name)}?contents=true`),
  set: (kind: string, namespace: string, name: string, field: string, value: unknown) =>
    call<{ key: string; changed: boolean }>('POST', '/api/set', {
      kind,
      namespace,
      name,
      field,
      value
    }),
  labels: (kind: string, namespace: string, name: string, changes: Record<string, string | null>) =>
    call<{ key: string; changed: boolean }>('POST', '/api/labels', {
      kind,
      namespace,
      name,
      changes
    }),
  rollback: (namespace: string, service: string) =>
    call<{ message: string }>('POST', '/api/rollback', { namespace, service }),
  restart: (namespace: string, service: string) =>
    call<{ message: string }>('POST', '/api/restart', { namespace, service }),
  runNow: (namespace: string, cronJob: string) =>
    call<{ message: string }>('POST', '/api/run-now', { namespace, cronJob }),
  syncGitRepo: (namespace: string, name: string) =>
    call<{ message: string }>('POST', '/api/gitrepo-sync', { namespace, name }),
  syncSecret: (namespace: string, name: string) =>
    call<{ message: string }>('POST', '/api/secret-sync', { namespace, name }),
  /** Leadership handed to the manager `node`, nothing brought down (`legion node lead`). */
  lead: (node: string) => call<{ leader: string; tookMs: number }>('POST', '/api/lead', { node }),
  nodeRole: (node: string, role: 'manager' | 'worker') =>
    call<void>('POST', '/api/node-role', { node, role }),
  /** Renames `node` in place to `newName` (`legion node rename`). */
  nodeRename: (node: string, newName: string) =>
    call<void>('POST', '/api/node-rename', { node, newName }),
  /** What a change would do, changing nothing (`--dry-run`). */
  dryRun: (change: Change) => call<DryRun>('POST', '/api/dry-run', change),

  // Cluster operations; the API lets only admins do most.
  audit: (filter: AuditFilter) => {
    const params = new URLSearchParams();
    for (const [k, v] of Object.entries(filter)) if (v !== undefined && v !== '') params.set(k, String(v));
    return call<{ events: AuditEvent[]; truncated: boolean }>('GET', `/api/audit?${params}`);
  },
  joinToken: (role: 'manager' | 'worker', rotate = false) =>
    call<{ token: string }>('POST', '/api/join-token', { role, rotate }),
  rotateCa: () => call<CaStatus>('POST', '/api/ca'),
  autolock: (action: 'show' | 'enable' | 'disable' | 'rotate') =>
    call<{ key: string }>('POST', '/api/autolock', { action }),
  createUser: (user: { name: string; role?: string; namespace?: string; days?: number }) =>
    call<{ pem: string; binding: string | null; days: number }>('POST', '/api/users', user),
  /** Uploads a volume backup file to a Volume on `node`. */
  restoreVolume: async (
    file: File,
    to: { node: string; namespace?: string; name?: string; replace?: boolean }
  ) => {
    const params = new URLSearchParams({ node: to.node });
    if (to.namespace) params.set('namespace', to.namespace);
    if (to.name) params.set('name', to.name);
    if (to.replace) params.set('replace', 'true');
    const res = await fetch(`/api/volume-restore?${params}`, {
      method: 'POST',
      credentials: 'same-origin',
      headers: { 'x-legion-csrf': csrf, 'content-type': 'application/octet-stream' },
      body: file
    });
    const data = await res.json().catch(() => ({}));
    if (res.status === 401) onSignedOut();
    if (!res.ok) throw new ApiError(res.status, data.error ?? res.statusText);
    return data as { namespace: string; name: string; node: string; bytes: number; taken: number };
  },

  /** Lists ZFS snapshots of a Volume (`legion volume snapshots`). */
  volumeSnapshots: (namespace: string, name: string) =>
    call<{ snapshots: string[] }>(
      'GET',
      `/api/volume-snapshots/${encodeURIComponent(namespace)}/${encodeURIComponent(name)}`
    ),
  /** Creates, rolls back, or deletes a ZFS snapshot on a Volume. */
  /** `legion alerts test RECEIVER`: a test through an AlertReceiver, now. */
  testReceiver: (name: string) =>
    call<{ sent: boolean }>('POST', `/api/alert-receiver-test/${encodeURIComponent(name)}`, {}),
  /** `legion volume promote`: a Volume whose node is down handed to its replica. */
  volumePromote: (namespace: string, name: string) =>
    call<{ node: string; promoted: string }>(
      'POST',
      `/api/volume-promote/${encodeURIComponent(namespace)}/${encodeURIComponent(name)}`,
      {}
    ),

  /** The daemonless catalog's apps. */
  apps: () => call<{ name: string; apps: CatalogApp[] }>('GET', '/api/apps'),
  /** One app, ready for Import compose. */
  app: (id: string, variant = '') =>
    call<AppManifest>(
      'GET',
      `/api/apps/${encodeURIComponent(id)}${variant ? `?variant=${encodeURIComponent(variant)}` : ''}`
    ),

  /** What a Volume's BackupTarget holds of it, oldest first. */
  volumeBackups: (namespace: string, name: string, target = '') =>
    call<{ backups: string[] }>(
      'GET',
      `/api/volume-backups/${encodeURIComponent(namespace)}/${encodeURIComponent(name)}${target ? `?target=${encodeURIComponent(target)}` : ''}`
    ),
  /** One of them restored onto `node` as the Volume `into`. */
  volumeRestoreFrom: (
    namespace: string,
    name: string,
    body: { target?: string; backup: string; node: string; into?: string }
  ) =>
    call<object>(
      'POST',
      `/api/volume-backups/${encodeURIComponent(namespace)}/${encodeURIComponent(name)}`,
      body
    ),

  volumeSnapshotOp: (
    namespace: string,
    name: string,
    op: 'create' | 'rollback' | 'delete' | 'clone',
    snapshot: string,
    /** For `clone`: the new Volume's name. */
    into = ''
  ) =>
    call<{ snapshots: string[] }>(
      'POST',
      `/api/volume-snapshots/${encodeURIComponent(namespace)}/${encodeURIComponent(name)}`,
      { op, snapshot, into }
    ),

  /** Lists cached OCI jail images across ready nodes (`legion image ls`). */
  nodeImages: (node = '') =>
    call<{ images: CachedNodeImage[] }>(
      'GET',
      `/api/images${node ? `?node=${encodeURIComponent(node)}` : ''}`
    ),
  /** Pulls, pushes, removes, or prunes cached images on a node or across nodes. */
  nodeImageOp: (body: {
    op: 'pull' | 'push' | 'remove' | 'prune' | 'prune-builds';
    node?: string;
    image?: string;
    target?: string;
    namespace?: string;
    secret?: string;
  }) => call<{ removed: number; digest: string }>('POST', '/api/images', body),
  /** Uploads an OCI/Docker `.tar` archive onto `node` (`legion image load --node`). */
  loadImage: async (file: File, to: { node: string; reference?: string }) => {
    const params = new URLSearchParams({ node: to.node });
    if (to.reference) params.set('reference', to.reference);
    const res = await fetch(`/api/image-load?${params}`, {
      method: 'POST',
      credentials: 'same-origin',
      headers: { 'x-legion-csrf': csrf, 'content-type': 'application/octet-stream' },
      body: file
    });
    const data = await res.json().catch(() => ({}));
    if (res.status === 401) onSignedOut();
    if (!res.ok) throw new ApiError(res.status, data.error ?? res.statusText);
    return data as { node: string; bytes: number; digest: string; images: CachedNodeImage[] };
  },
  /** Searches FreeBSD jail catalog and Docker Hub (`legion image search`). */
  registrySearch: (query = '', limit = 20, namespace = '', secret = '') => {
    const params = new URLSearchParams({ limit: String(limit) });
    if (query) params.set('query', query);
    if (secret) {
      params.set('namespace', namespace);
      params.set('secret', secret);
    }
    return call<{ results: RegistrySearchHit[] }>('GET', `/api/registry/search?${params}`);
  },
  /** A node's cached image audited: its packages and their known vulnerabilities (`legion image scan`). */
  scanImage: (node: string, image: string) =>
    call<ImageScan>('GET', `/api/images/scan?${new URLSearchParams({ node, image })}`),
  /** A directory in a task's container (`legion files`). */
  files: (namespace: string, task: string, path: string, container = '') => {
    const params = new URLSearchParams({ path });
    if (container) params.set('container', container);
    return call<{ entries: FileEntry[] }>(
      'GET',
      `/api/files/${encodeURIComponent(namespace)}/${encodeURIComponent(task)}?${params}`
    );
  },
  /** `file` written to `path` in a task's container (`legion cp`), whole or not at all. */
  putFile: async (namespace: string, task: string, path: string, file: File, container = '') => {
    const params = new URLSearchParams({ path });
    if (container) params.set('container', container);
    const res = await fetch(
      `/api/files/${encodeURIComponent(namespace)}/${encodeURIComponent(task)}?${params}`,
      {
        method: 'POST',
        credentials: 'same-origin',
        headers: { 'x-legion-csrf': csrf, 'content-type': 'application/octet-stream' },
        body: file
      }
    );
    const data = await res.json().catch(() => ({}));
    if (res.status === 401) onSignedOut();
    if (!res.ok) throw new ApiError(res.status, data.error ?? res.statusText);
    return data as { path: string; bytes: number };
  },
  /** What `legion doctor` finds on each node, or on `node` (`legion diagnose`). */
  diagnose: (node = '') =>
    call<{ nodes: NodeDiagnosis[] }>(
      'GET',
      `/api/diagnose${node ? `?node=${encodeURIComponent(node)}` : ''}`
    ),
  /** Inspects an OCI/`ghcr.io`/Docker image (`legion image inspect`). */
  registryInspect: (image: string, namespace = '', secret = '', node = '') => {
    const params = new URLSearchParams({ image });
    if (namespace) params.set('namespace', namespace);
    if (secret) params.set('secret', secret);
    // A node's cached copy instead of the registry.
    if (node) params.set('node', node);
    return call<RegistryImageInspect>('GET', `/api/registry/inspect?${params}`);
  },
  /** Built-in cluster OCI registry status and repositories (`legion registry status/list`). */
  clusterRegistry: (namespace = '') =>
    call<{ status: ClusterRegistryStatus; repos: ClusterRegistryRepo[] }>(
      'GET',
      `/api/registry${namespace ? `?namespace=${encodeURIComponent(namespace)}` : ''}`
    ),
  /** Deletes a tag or digest from the built-in cluster registry (`legion registry delete`). */
  clusterRegistryDelete: (repository: string, reference: string) =>
    call<object>('POST', '/api/registry/delete', { repository, reference }),
  /** Runs mark-and-sweep GC on the built-in cluster registry (`legion registry gc`). */
  clusterRegistryGc: (body: { dry_run?: boolean; grace_secs?: number; force_grace?: boolean } = {}) =>
    call<ClusterRegistryGcReport>('POST', '/api/registry/gc', body),
  /** Mints a short-lived registry login token (`legion registry token`). */
  clusterRegistryToken: (body: { namespace?: string; push?: boolean; ttl_secs?: number } = {}) =>
    call<ClusterRegistryToken>('POST', '/api/registry/token', body)
};

/** Downloads, which the browser saves as files. */
export const downloads = {
  backup: '/api/backup',
  /** `legion support-bundle`: the cluster, Secrets left out, to send with a report. */
  supportBundle: '/api/support-bundle',
  file: (namespace: string, task: string, path: string, container = '') => {
    const params = new URLSearchParams({ path, op: 'read' });
    if (container) params.set('container', container);
    return `/api/files/${encodeURIComponent(namespace)}/${encodeURIComponent(task)}?${params}`;
  },
  volume: (namespace: string, name: string) =>
    `/api/volume-backup/${encodeURIComponent(namespace)}/${encodeURIComponent(name)}`,
  image: (node: string, image: string, tag = '') => {
    const params = new URLSearchParams({ node, image });
    if (tag) params.set('tag', tag);
    return `/api/image-export?${params}`;
  }
};

export interface ImageScan {
  image: string;
  node: string;
  /** Every FreeBSD package in it; none without a package database. */
  packages: { name: string; version: string }[];
  vulnerable: {
    name: string;
    version: string;
    issues: { description: string; cves: string[]; url: string; affected: string[] }[];
  }[];
  used_by: string[];
}

export interface FileEntry {
  name: string;
  kind: 'file' | 'dir' | 'link' | 'other';
  size: number;
  /** Permission bits in octal: `644`. */
  mode: string;
  /** Unix seconds. */
  modified: number;
  /** Where a link points, as written. */
  target?: string;
}

export interface NodeDiagnosis {
  node: string;
  /** Why the node could not be asked. */
  error: string;
  ready: boolean;
  findings: {
    id: string;
    state: 'met' | 'unmet' | 'unknown' | 'unsupported';
    need: 'required' | 'advised';
    detail: string;
    remedy: string;
  }[];
  /** What `legion doctor --fix pf` would do there; absent from older agents. */
  pfFix?: PfFix | null;
}

/** A node's /etc/pf.conf as `legion doctor --fix pf` would leave it
 * (legion_sys::pffix's plan). */
export interface PfFix {
  path: string;
  error?: string;
  plan?:
    | { action: 'nothing' }
    | { action: 'change'; new: string; added: string[]; note?: string }
    | { action: 'refused'; why: string; lines: string[] };
}

export interface CachedNodeImage {
  node: string;
  reference: string;
  digest: string;
  os: string;
  arch: string;
  layers: number;
  /** `Kind namespace/name` of each service, Job and cron job naming it. */
  used_by: string[];
  /** A VM image (`legion.vm.image`), not a jail's. */
  vm?: boolean;
}


export interface ClusterRegistryEndpoint {
  nodeId: number;
  nodeName: string;
  address: string;
  backend: string;
  updatedMs: number;
}

export interface ClusterRegistryGcReport {
  dryRun: boolean;
  ranAtMs: number;
  manifestsRemoved: number;
  blobsRemoved: number;
  uploadsRemoved: number;
  bytesReclaimed: number;
}

export interface ClusterRegistryStatus {
  enabled: boolean;
  address: string;
  backend: string;
  endpoints: ClusterRegistryEndpoint[];
  repositories: number;
  blobs: number;
  bytes: number;
  lastGc?: ClusterRegistryGcReport | null;
}

export interface ClusterRegistryTag {
  tag: string;
  digest: string;
  mediaType: string;
  size: number;
  updatedMs: number;
}

export interface ClusterRegistryRepo {
  name: string;
  namespace: string;
  tags: ClusterRegistryTag[];
  untaggedManifests: number;
}

export interface ClusterRegistryToken {
  token: string;
  address: string;
  expiresAtMs: number;
  scopes: string[];
}

export interface RegistrySearchHit {
  name: string;
  description: string;
  stars: number;
  official: boolean;
  source: string;
  suggested_tag: string;
  /** `freebsd`, `linux`, or empty when the search does not know. */
  os: string;
}

export interface RegistryImageInspect {
  image: string;
  digest: string;
  platforms: { os: string; arch: string; digest: string }[];
  tags: string[];
  signed: boolean;
  os: string;
  arch: string;
  created: string;
  history: { created: string; created_by: string; empty_layer: boolean; size: number }[];
  run: {
    entrypoint: string[];
    cmd: string[];
    env: string[];
    user: string;
    working_dir: string;
    exposed_ports: string[];
    labels: Record<string, string>;
  } | null;
  /** All layers, compressed; 0 when not known. */
  size: number;
  used_by: string[];
  /** cosign attestations, each checked against the keys of the
   * ImagePolicies covering the image. */
  attestations: {
    predicate_type: string;
    /** The key that signed it; empty when none of those did. */
    verified_key: string;
    why: string;
    /** An SBOM's packages. */
    packages: { name: string; version: string }[];
    /** Anything else's predicate, as JSON. */
    predicate_json: string;
  }[];
}

export interface AuditFilter {
  since_ms?: number;
  actor?: string;
  action?: string;
  namespace?: string;
  kind?: string;
  result?: '' | 'ok' | 'denied' | 'error';
  limit?: number;
}

export interface AuditEvent {
  timeMs: number;
  actor: { kind: string; name?: string };
  action: string;
  target?: { kind?: string; namespace?: string; name?: string };
  result: 'ok' | 'denied' | 'error';
  message?: string;
  manager: string;
}

export interface CaStatus {
  digest: string;
  /** While a rotation runs, the CA before it; empty after. */
  previous: string;
  since_ms: number;
  holders: { name: string; kind: string; issuer: string }[];
}

export interface Balancer {
  service: string;
  address: string;
  vhid: number;
  /** By CARP skew, the lowest meant to be master; `state` as the node last
   * reported it (`master`, `backup`, `init`), empty when it has not. */
  nodes: { node: string; skew: number; state: string }[];
}

export interface ReachEdge {
  /** A service or Job of the namespace; empty for other namespaces' tasks. */
  from: string;
  /** `from` is a Job's tasks (a Job and a service may share a name). */
  from_job?: boolean;
  to: string;
  all_ports: boolean;
  ports: { protocol: string; port: number }[];
}

/** An end of a connection: a service or Job of the namespace by name; a
 * task of another namespace, a node by name, or anything outside. */
export interface ConnectionEnd {
  kind: 'service' | 'job' | 'namespace' | 'node' | 'outside';
  name: string;
}

export interface ConnectionEdge {
  from: ConnectionEnd;
  to: ConnectionEnd;
  protocol: string;
  /** The port that answered. */
  port: number;
  /** `service`: sent to the service's address; `published`: to a port a node publishes; empty: to the task's own. */
  via: '' | 'service' | 'published';
  connections: number;
  /** Distinct addresses among the opening ends. */
  clients: number;
}

export interface ApplyResult {
  key: string;
  result: 'created' | 'updated' | 'unchanged' | 'applied';
  version: number;
  /** With a dry run: the stored object's manifest to what would be stored. */
  diff?: string;
}

function path(kind: string, namespace: string, name: string): string {
  return [kind, namespace || '_', name].map(encodeURIComponent).join('/');
}

/**
 * A command in a task's container under a terminal: `output` gets what it
 * writes, `ended` its exit code or why it failed. Returns what to send it.
 */
export function exec(
  namespace: string,
  task: string,
  opts: { container?: string; command?: string[]; cols: number; rows: number },
  output: (data: Uint8Array) => void,
  ended: (exit: number | null, error: string | null) => void
): { input: (data: string | Uint8Array) => void; resize: (cols: number, rows: number) => void; close: () => void } {
  const params = new URLSearchParams({ cols: String(opts.cols), rows: String(opts.rows), csrf });
  if (opts.container) params.set('container', opts.container);
  if (opts.command) params.set('command', JSON.stringify(opts.command));
  const proto = location.protocol === 'https:' ? 'wss:' : 'ws:';
  const socket = new WebSocket(
    `${proto}//${location.host}/api/exec/${encodeURIComponent(namespace)}/${encodeURIComponent(task)}?${params}`
  );
  socket.binaryType = 'arraybuffer';
  let done = false;
  const end = (exit: number | null, error: string | null) => {
    if (!done) ended(exit, error);
    done = true;
  };
  socket.onmessage = (m) => {
    if (m.data instanceof ArrayBuffer) return output(new Uint8Array(m.data));
    const e = JSON.parse(m.data);
    if (typeof e.exit === 'number') end(e.exit, null);
    else if (e.error) end(null, e.error);
  };
  socket.onclose = () => end(null, t('the terminal could not be opened, or its connection ended'));
  const encoder = new TextEncoder();
  const send = (data: string | ArrayBufferView) => {
    if (socket.readyState === WebSocket.OPEN) socket.send(data as never);
  };
  return {
    input: (data) => send(typeof data === 'string' ? encoder.encode(data) : data),
    resize: (cols, rows) => send(JSON.stringify({ resize: [cols, rows] })),
    close: () => {
      done = true;
      socket.close();
    }
  };
}

export interface VolumeSpace {
  namespace: string;
  /** The Volume's name, as the gateway sends it. */
  volume: string;
  used_bytes: number;
  avail_bytes: number;
}

export interface NodeUsage {
  node: string;
  tasks: { namespace: string; task: string; cpu_percent: number; memory_bytes: number }[];
  zfs_used_bytes?: number;
  zfs_avail_bytes?: number;
  net_rx_bps?: number;
  net_tx_bps?: number;
  /** The ZFS root's pool: bytes read and written, and read and write operations, per second. */
  zfs_read_bps?: number;
  zfs_write_bps?: number;
  zfs_read_iops?: number;
  zfs_write_iops?: number;
  volumes?: VolumeSpace[];
  /** Of `zfs_used_bytes`: the image store's and the tasks' roots'. */
  images_bytes?: number;
  jails_bytes?: number;
  /** jailer's store on a builder, outside Legion's ZFS root. */
  build_bytes?: number;
  /** The host's load averages over 1, 5 and 15 minutes, in hundredths. */
  load?: [number, number, number];
}

/** Load averages, in hundredths, as `uptime` writes them. */
export const loadText = (l?: number[]) =>
  l && l.some((x) => x > 0) ? l.map((x) => (x / 100).toFixed(2)).join(' · ') : '';

/**
 * A task's output as it comes: `out` gets each piece (and whether it was
 * stderr), `done` the end, with the reason when it failed. Returns a
 * function that stops it.
 */
export function logs(
  namespace: string,
  task: string,
  opts: { container?: string; tail?: number; follow?: boolean },
  out: (text: string, stderr: boolean) => void,
  done: (error: string | null) => void
): () => void {
  const params = new URLSearchParams();
  if (opts.container) params.set('container', opts.container);
  if (opts.tail !== undefined) params.set('tail', String(opts.tail));
  if (opts.follow) params.set('follow', 'true');
  return logStream(
    {
      what: 'logs',
      namespace,
      task,
      container: opts.container || undefined,
      tail: opts.tail,
      follow: !!opts.follow
    },
    out,
    done
  );
}

/**
 * A Build's log (CONSOLE.md phase 5), followed while it runs with `follow`:
 * as `logs` gives a task's.
 */
export function buildLog(
  namespace: string,
  name: string,
  follow: boolean,
  out: (text: string, stderr: boolean) => void,
  done: (error: string | null) => void
): () => void {
  return logStream({ what: 'build-logs', namespace, name, follow }, out, done);
}

/** A log followed on the tab's stream: `{out}` or `{err}` as it comes, then
 * `{end}` or `{error}`. Read once: not followed again after a break. */
function logStream(
  follow: Follow,
  out: (text: string, stderr: boolean) => void,
  done: (error: string | null) => void
): () => void {
  const key = `log${++streams}`;
  let ended = false;
  const end = (e: string | null) => {
    hubForget(key);
    if (!ended) done(e);
    ended = true;
  };
  hubFollow(key, follow, {
    receive: (e) => {
      if (e.out !== undefined) out(e.out, false);
      else if (e.err !== undefined) out(e.err, true);
      else if (e.error) end(e.error);
      else if (e.end) end(null);
    },
    opened: () => {},
    refused: (_status, why) => end(why),
    dropped: () => end(t('the logs could not be read'))
  });
  return () => {
    ended = true;
    hubForget(key);
  };
}

/** A byte count as people read it: 1.5 GiB. The number and its unit are
 * joined by a no-break space, so a narrow card never puts the unit on a
 * line of its own. */
export function bytes(n: number): string {
  const units = ['B', 'KiB', 'MiB', 'GiB', 'TiB'];
  let i = 0;
  while (n >= 1024 && i < units.length - 1) {
    n /= 1024;
    i++;
  }
  return `${i ? n.toFixed(1) : n}\u00a0${units[i]}`;
}

export function key(o: LObject): string {
  return `${o.metadata.namespace ?? ''}/${o.metadata.name}`;
}

/**
 * The objects of `kind` (in `namespace`, or every namespace the user may
 * read), kept current from the store's watch: `update` gets the whole list
 * after each change. Reconnects after a break. Returns a function that
 * stops it.
 */
let streams = 0;

/** What the console follows: as the gateway's `Follow`. */
export type Follow =
  | { what: 'watch'; kind: string; namespace?: string; from?: number }
  | { what: 'alerts'; namespace?: string }
  | { what: 'events'; namespace?: string; kind?: string; name?: string }
  | { what: 'activity' }
  | { what: 'usage'; namespace?: string }
  | { what: 'status' }
  | { what: 'history'; namespace?: string; task?: string; range_ms?: number }
  | { what: 'connections'; namespace: string }
  | { what: 'load-balancers'; namespace: string }
  | { what: 'ca' }
  | {
      what: 'logs';
      namespace: string;
      task: string;
      container?: string;
      tail?: number;
      follow?: boolean;
    }
  | { what: 'build-logs'; namespace: string; name: string; follow?: boolean };

/** What a follower is told of what it follows on the tab's stream. */
interface Followed {
  /** Each of its messages. */
  receive: (message: any) => void;
  /** Taken on: the gateway follows it now. */
  opened: () => void;
  /** Not taken on (not allowed, say), with the answer's status. */
  refused: (status: number, why: string) => void;
  /** The tab's stream broke: what it followed went with it. */
  dropped: (why: string) => void;
}

/**
 * The tab's one stream (`/api/stream`): one connection, whatever a page
 * follows, so a browser speaking HTTP/1.1 to the console (six connections
 * to a site: through a proxy, or the dev server) is not held up by its own
 * streams. What is followed is added and dropped with `POST
 * /api/stream/ID`, gathered into one request; messages come back tagged
 * with the follower's key. Broken, every follower is told, and the stream
 * is opened again, waiting longer each time up to 30 s; a session gone
 * ends it, the request that found so sending the user to sign in.
 */
const hub = {
  source: null as EventSource | null,
  id: '',
  followers: new Map<string, { follow: Follow; told: Followed }>(),
  /** Followers to start again on a new stream: keepOpen's, not a log's. */
  restart: new Map<string, () => void>(),
  adds: new Set<string>(),
  removes: new Set<string>(),
  flushing: null as Promise<void> | null,
  wait: 1000,
  retry: null as ReturnType<typeof setTimeout> | null,
  idle: null as ReturnType<typeof setTimeout> | null
};

function hubOpen() {
  if (hub.idle) {
    clearTimeout(hub.idle);
    hub.idle = null;
  }
  if (hub.source || hub.retry) return;
  const source = new EventSource('/api/stream');
  hub.source = source;
  source.onmessage = (m) => {
    const e = JSON.parse(m.data);
    if (e.stream) {
      hub.id = e.stream;
      hub.wait = 1000;
      for (const key of hub.followers.keys()) hub.adds.add(key);
      hub.removes.clear();
      hubFlush();
      return;
    }
    hub.followers.get(e.id)?.told.receive(e.data);
  };
  source.onerror = () => hubLost(t('the connection to the console dropped'));
}

/** The tab's stream broke: each follower is told, and it is opened again
 * after a wait, its followers started again (a watch lists again). */
function hubLost(why: string) {
  hub.source?.close();
  hub.source = null;
  hub.id = '';
  hub.adds.clear();
  hub.removes.clear();
  const told = [...hub.followers.values()];
  hub.followers.clear();
  for (const f of told) f.told.dropped(why);
  if (!hub.restart.size || hub.retry) return;
  const wait = hub.wait;
  hub.wait = Math.min(hub.wait * 2, 30_000);
  // The session may be what ended it: a request finds out, and a 401
  // sends the user to sign in.
  api.me().then(
    () => again(wait),
    (e) => {
      if (!(e instanceof ApiError && e.status === 401)) again(wait);
    }
  );
  function again(after: number) {
    hub.retry = setTimeout(() => {
      hub.retry = null;
      for (const start of [...hub.restart.values()]) start();
      // Something followed since, that is not started again (a log):
      // the stream opened for it.
      if (hub.followers.size) hubOpen();
    }, after);
  }
}

function hubFollow(key: string, follow: Follow, told: Followed) {
  hub.followers.set(key, { follow, told });
  hub.removes.delete(key);
  if (hub.id) {
    hub.adds.add(key);
    hubFlush();
  } else hubOpen();
}

function hubForget(key: string) {
  hub.restart.delete(key);
  if (!hub.followers.delete(key)) return;
  hub.adds.delete(key);
  if (hub.id) {
    hub.removes.add(key);
    hubFlush();
  }
  // Nothing followed for a while: the stream is closed, not kept for
  // nothing; a page that follows again opens another.
  if (!hub.followers.size && !hub.idle) {
    hub.idle = setTimeout(() => {
      hub.idle = null;
      if (hub.followers.size) return;
      hub.source?.close();
      hub.source = null;
      hub.id = '';
    }, 5000);
  }
}

/** What was added and dropped since the last, in one request, once the
 * changes of this moment are all in. */
function hubFlush() {
  if (hub.flushing) return;
  hub.flushing = Promise.resolve().then(async () => {
    while (hub.id && (hub.adds.size || hub.removes.size)) {
      const id = hub.id;
      const adds = [...hub.adds].filter((k) => hub.followers.has(k));
      const removes = [...hub.removes];
      hub.adds.clear();
      hub.removes.clear();
      const add = adds.map((key) => ({ id: key, ...hub.followers.get(key)!.follow }));
      try {
        const r = await call<{ refused: Record<string, { status: number; error: string }> }>(
          'POST',
          `/api/stream/${encodeURIComponent(id)}`,
          { add, remove: removes }
        );
        for (const key of adds) {
          const f = hub.followers.get(key);
          if (!f) continue;
          const no = r.refused?.[key];
          if (no) {
            hub.followers.delete(key);
            f.told.refused(no.status, no.error);
          } else f.told.opened();
        }
      } catch (e) {
        if (id !== hub.id) continue;
        // The stream gone (the connection dropped meanwhile), or the
        // request failing: opened again, all followed again.
        hubLost(e instanceof Error ? e.message : String(e));
      }
    }
    hub.flushing = null;
  });
}

/**
 * Keeps something followed on the tab's stream: `connect` gets ready
 * (reading what it starts from: a watch lists first) and says what to
 * follow, `receive` gets each message. Its own failure (`{error}`) or the
 * tab's stream breaking: it says so in `live` and is followed again, its
 * own failures after a wait growing up to 30 s; refused as not allowed, or
 * signed out, it stops. Returns a function that stops it.
 */
function keepOpen(
  connect: () => Promise<Follow>,
  receive: (message: any) => void,
  failed: (why: string) => void = () => {}
): () => void {
  const id = ++streams;
  const key = `s${id}`;
  let stopped = false;
  let retry: ReturnType<typeof setTimeout> | null = null;
  let wait = 1000;
  const broken = (why: string) => {
    if (stopped) return;
    live.down[id] = why;
    failed(why);
  };
  const again = () => {
    if (stopped || retry) return;
    retry = setTimeout(() => {
      retry = null;
      start();
    }, wait);
    wait = Math.min(wait * 2, 30_000);
  };
  async function start() {
    if (stopped) return;
    let follow: Follow;
    try {
      follow = await connect();
    } catch (e) {
      broken(e instanceof Error ? e.message : String(e));
      // Signed out (sent to sign in) or not allowed: trying again won't do.
      if (e instanceof ApiError && (e.status === 401 || e.status === 403)) return;
      again();
      return;
    }
    if (stopped) return;
    hubFollow(key, follow, {
      opened: () => {
        delete live.down[id];
        failed('');
        wait = 1000;
      },
      receive: (e) => {
        if (!e.error) return receive(e);
        // Ended with a reason: followed again after a wait.
        hubForget(key);
        hub.restart.set(key, start);
        broken(e.error);
        again();
      },
      refused: (status, why) => {
        broken(why);
        if (status !== 401 && status !== 403) again();
      },
      // The hub starts it again once the tab's stream is back.
      dropped: (why) => broken(why)
    });
  }
  hub.restart.set(key, start);
  start();
  return () => {
    stopped = true;
    delete live.down[id];
    if (retry) clearTimeout(retry);
    hubForget(key);
  };
}

export function follow(
  kind: string,
  namespace: string,
  update: (objects: LObject[]) => void,
  failed: (e: ApiError) => void
): () => void {
  const objects = new Map<string, LObject>();
  const publish = () =>
    update([...objects.values()].sort((a, b) => key(a).localeCompare(key(b))));
  return keepOpen(
    async () => {
      // Listed again on every reconnect, so nothing missed meanwhile stays.
      let listed;
      try {
        listed = await api.list(kind, namespace);
      } catch (e) {
        if (e instanceof ApiError) failed(e);
        throw e;
      }
      objects.clear();
      for (const o of listed.objects) objects.set(key(o), o);
      publish();
      return { what: 'watch', kind, namespace: namespace || undefined, from: listed.version };
    },
    (e) => {
      if (e.object.kind !== kind) return;
      if (e.type === 'delete') objects.delete(key(e.object));
      else objects.set(key(e.object), e.object);
      publish();
    }
  );
}

/** A manager, as `legion ha` counts it. */
export interface HaManager {
  name: string;
  voter: boolean;
  /** Votes, runs no tasks, never leads. */
  witness: boolean;
}

/** A single point of failure and how to put it right (legion_api::ha). */
export interface HaFinding {
  severity: 'risk' | 'warning';
  /** A stable word: managers, leaders, nodes, one-replica, one-node, published, no-replica, manual-failover. */
  reason: string;
  /** `Kind namespace/name`; absent for the cluster. */
  object?: string;
  namespace?: string;
  message: string;
  fix: string;
}

/** What `legion ha` says of the cluster. */
export interface HaReport {
  findings: HaFinding[];
  managers: HaManager[];
  /** Nodes that may run tasks now. */
  nodes: number;
  /** Findings in namespaces the user may not read. */
  hidden: number;
}

/** What an operator acts on now (`legion alerts`). */
export interface Alert {
  kind: string;
  severity: 'critical' | 'warning';
  namespace: string;
  /** `Kind/name`, or empty for the cluster itself. */
  object: string;
  message: string;
  since_ms: number;
}

/**
 * The user's alerts as they change: `update` gets the whole list each
 * time, `failed` why the stream broke. Reconnects after a break. Returns a
 * function that stops it.
 */
export interface ObjectEvent {
  at_ms: number;
  kind: string;
  namespace: string;
  name: string;
  reason: string;
  message: string;
  /** A task's Service or Job. */
  owner: string;
}

/** What happened to an object lately (a Service's or Job's with its
 * tasks'), as `legion events -w`: those kept, then each as it comes; open
 * again when the connection drops, from the start. */
export function followEvents(
  namespace: string,
  kind: string,
  name: string,
  update: (events: ObjectEvent[]) => void,
  failed: (why: string) => void
): () => void {
  let all: ObjectEvent[] = [];
  return keepOpen(
    async () => {
      // Each opening sends those kept again, from the start.
      all = [];
      return { what: 'events', namespace, kind, name };
    },
    (e) => {
      all = [...all, ...e.events];
      update(all);
    },
    failed
  );
}

export function followAlerts(
  update: (alerts: Alert[]) => void,
  failed: (why: string) => void
): () => void {
  return keepOpen(
    async () => ({ what: 'alerts' }),
    (e) => update(e.alerts),
    failed
  );
}

/** What tasks and nodes use now (`/api/usage`), followed: `update` gets all
 * of it at once, then again each time a node's report changes it. */
export function followUsage(
  namespace: string,
  update: (nodes: NodeUsage[]) => void,
  failed: (why: string) => void = () => {}
): () => void {
  return keepOpen(
    async () => ({ what: 'usage', namespace: namespace || undefined }),
    (e) => update(e.nodes),
    failed
  );
}

/** This manager's status (Raft's leader, term, version applied), followed:
 * `update` gets it at once, then again each time it changes. */
export function followStatus(
  update: (s: Status) => void,
  failed: (why: string) => void = () => {}
): () => void {
  return keepOpen(async () => ({ what: 'status' }), update, failed);
}

/** Where the cluster's CA stands (`legion ca status`), followed: at once,
 * then again each time it changes, as a rotation moves its holders. */
export function followCa(
  update: (ca: CaStatus) => void,
  failed: (why: string) => void = () => {}
): () => void {
  return keepOpen(async () => ({ what: 'ca' }), update, failed);
}

/** A namespace's load balancer addresses and which node holds each,
 * followed: at once, then again each time a node's CARP state or a
 * Service changes them. */
export function followLoadBalancers(
  namespace: string,
  update: (balancers: Balancer[]) => void,
  failed: (why: string) => void = () => {}
): () => void {
  return keepOpen(
    async () => ({ what: 'load-balancers', namespace }),
    (e) => update(e.balancers),
    failed
  );
}

/** What may reach what in a namespace (`legion reach`): its services, its
 * Jobs (sources alone) and the edges between. */
export type Reach = { services: string[]; jobs?: string[]; edges: ReachEdge[] };

/** A namespace's reach, followed: read at once, then again whenever what
 * decides it changes: its Services' and Jobs' labels and specs, its
 * NetworkPolicies, and (`namespaces`, for who may list them) the
 * Namespaces' isolation. The Network page read it once and went stale. */
export function followReach(
  namespace: string,
  update: (r: Reach) => void,
  failed: (why: string) => void,
  namespaces = false
): () => void {
  let stopped = false;
  let timer: ReturnType<typeof setTimeout> | undefined;
  const read = () =>
    api
      .reach(namespace)
      .then((r) => stopped || update(r))
      .catch((e) => stopped || failed((e as Error).message));
  // Only a change to what decides reach reads it again, not each status.
  const seen = new Map<string, string>();
  const changed = (kind: string) => (objects: LObject[]) => {
    const now = JSON.stringify(objects.map((o) => [o.metadata.name, o.metadata.labels, o.spec]));
    const before = seen.get(kind);
    seen.set(kind, now);
    if (before === undefined || before === now) return;
    clearTimeout(timer);
    timer = setTimeout(read, 400);
  };
  const quiet = () => {};
  const stops = [
    follow('Service', namespace, changed('Service'), quiet),
    follow('Job', namespace, changed('Job'), quiet),
    follow('NetworkPolicy', namespace, changed('NetworkPolicy'), quiet),
    ...(namespaces ? [follow('Namespace', '', changed('Namespace'), quiet)] : [])
  ];
  read();
  return () => {
    stopped = true;
    clearTimeout(timer);
    stops.forEach((s) => s());
  };
}

/** The connections a namespace's tasks open or answer, followed: at once,
 * then again each time they change (the nodes are asked every 10 s). */
export function followConnections(
  namespace: string,
  update: (r: { edges: ConnectionEdge[]; unanswered: { node: string; error: string }[] }) => void,
  failed: (why: string) => void = () => {}
): () => void {
  return keepOpen(async () => ({ what: 'connections', namespace }), update, failed);
}

/** Where an alert's cause is in the console. */
export function alertHref(a: Alert): string {
  if (!a.object) return '/cluster';
  const [kind, name] = a.object.split('/', 2);
  // A manager is not an object (a witness has no Node): the managers are
  // on the Availability page.
  if (kind === 'Manager') return '/availability';
  return `/k/${encodeURIComponent(kind)}/${encodeURIComponent(a.namespace || '_')}/${encodeURIComponent(name)}`;
}

/** A task's samples over the last hour: [ms since the epoch, % of a CPU, bytes]. */
export interface TaskSeries {
  namespace: string;
  task: string;
  node: string;
  service: string;
  samples: [number, number, number][];
  /** As the store has it now; 0 for none, or a task since removed. */
  cpu_request_percent: number;
  memory_request_bytes: number;
  cpu_limit_percent: number;
  memory_limit_bytes: number;
}

/**
 * A node's ZFS & network samples over the last hour: [at_ms, zfs_used_bytes, zfs_avail_bytes, net_rx_bps, net_tx_bps,
 * zfs_read_bps, zfs_write_bps, zfs_read_iops, zfs_write_iops]. A manager from before the pool's I/O sends only the first five.
 */
export interface NodeSeries {
  node: string;
  samples: [number, number, number, number, number, number?, number?, number?, number?][];
}

/** `legion usage`: what tasks and nodes used over the last hour as the
 * leader sampled it, or over `rangeMs` from what the managers keep,
 * followed: at once, then again each time a sample is added. */
export function followHistory(
  namespace: string,
  task: string,
  rangeMs: number,
  update: (r: { step_ms: number; tasks: TaskSeries[]; nodes?: NodeSeries[] }) => void,
  failed: (why: string) => void = () => {}
): () => void {
  return keepOpen(
    async () => ({
      what: 'history',
      namespace: namespace || undefined,
      task: task || undefined,
      range_ms: rangeMs || undefined
    }),
    update,
    failed
  );
}


/** A namespace's quota and what it uses of it: CPU in cores, memory and storage in bytes. */
export interface NamespaceQuota {
  namespace: string;
  resources: { resource: string; limit: number; used: number }[];
}

/** `legion quota`: the namespaces with a quota the user may read, or `namespace`'s. */
export function quotas(namespace = ''): Promise<{ namespaces: NamespaceQuota[] }> {
  const params = new URLSearchParams();
  if (namespace) params.set('namespace', namespace);
  return call('GET', `/api/quotas?${params}`);
}

/** A line `logSearch` found. */
export interface FoundLine {
  at_ms: number;
  task: string;
  container: string;
  stderr: boolean;
  text: string;
}

/** `legion logs-search`: a service's lines across its tasks, oldest first. */
export function logSearch(q: {
  namespace: string;
  service: string;
  since_ms: number;
  until_ms?: number;
  text?: string;
  limit?: number;
}): Promise<{ lines: FoundLine[]; truncated: boolean; unread: string[] }> {
  const params = new URLSearchParams({
    namespace: q.namespace,
    service: q.service,
    since_ms: String(q.since_ms)
  });
  if (q.until_ms !== undefined) params.set('until_ms', String(q.until_ms));
  if (q.text) params.set('text', q.text);
  if (q.limit) params.set('limit', String(q.limit));
  return call('GET', `/api/log-search?${params}`);
}

/** A variable a compose file reads, with its default. */
export interface ComposeVariable {
  name: string;
  default: string | null;
  required: boolean;
}

/** A compose file as Legion objects, as `legion stack convert` gives
 * them, nothing written; the namespace first when it is missing. */
export function compose(body: {
  compose: string;
  stack: string;
  namespace?: string;
  env: Record<string, string>;
}): Promise<{ objects: object[]; warnings: string[]; variables: ComposeVariable[] }> {
  return call('POST', '/api/compose', body);
}

/** An app in the daemonless catalog (legion_api::app). */
export interface CatalogApp {
  id: string;
  name: string;
  category: string;
  description: string;
  image: string;
  version: string;
  web_url?: string;
}

/** An app as Import compose deploys it: its compose file and its
 * variables' values (defaults, a secret made up). */
export interface AppManifest {
  id: string;
  name: string;
  description: string;
  compose: string;
  values: Record<string, string>;
  variables: { name: string; label?: string; type?: string }[];
  variants: { id: string; label?: string; default?: boolean }[];
  variant?: string;
}

/** A compose file to deploy from: an example (namespace empty), or one
 * saved as a Config labelled `legion.template`. */
export interface Template {
  name: string;
  namespace: string;
  about: string;
  compose: string;
}

export function templates(): Promise<{ templates: Template[] }> {
  return call('GET', '/api/templates');
}

/** The console's settings (`legion console settings`): before signing in,
 * the banner alone. */
/** Another cluster's console. */
export interface Peer {
  name: string;
  url: string;
}

export interface ConsoleSettings {
  /** This cluster's name. */
  name?: string;
  banner?: { text: string; level?: 'info' | 'warning' | 'danger' };
  links?: { label: string; url: string }[];
  /** The other clusters' consoles. */
  clusters?: Peer[];
  defaultNamespace?: string;
  /** Such as `8h`. */
  session?: string;
  /** Single sign-on, when it is on: what its button says. */
  sso?: { label: string };
}

export function consoleSettings(): Promise<ConsoleSettings> {
  return call('GET', '/api/console-settings');
}

/** `legion console configure`: the cluster admin only. */
export function setConsoleSettings(s: ConsoleSettings): Promise<ConsoleSettings> {
  return call('POST', '/api/console-settings', s);
}

/** Who the user is in another cluster, asked of its console, which answers
 * only if it lists this one back: signed in there, not, or no answer. */
export async function meIn(peer: Peer): Promise<Me | 'signed-out' | string> {
  try {
    const res = await sendRetrying(
      () => fetch(new URL('/api/me', peer.url), { credentials: 'include' }),
      true
    );
    if (res.status === 401) return 'signed-out';
    if (!res.ok) return t('it answered {status}', { status: res.status });
    return (await res.json()) as Me;
  } catch {
    return t('no answer it lets this console read; it may not list this cluster');
  }
}

/** A plugin's page (CONSOLE.md phase 6): a Config so labelled. */
export interface Plugin {
  namespace: string;
  name: string;
}

/** The plugins in the namespaces the user may read. */
export function plugins(): Promise<{ plugins: Plugin[] }> {
  return call('GET', '/api/plugins');
}

/** A change checked before it is made (legion_api::dryrun). */
export type Change =
  | { change: 'drain'; node: string }
  | { change: 'move-volume'; namespace: string; volume: string; node: string }
  | { change: 'remove-node'; node: string }
  | { change: 'delete-service'; namespace: string; service: string }
  | { change: 'demote'; node: string }
  | { change: 'move-services'; namespace: string; services: string[]; node: string };

/** The check a deletion is given first: a node's removal or a Service's
 * deletion; none for other kinds. */
export function removal(kind: string, namespace: string, name: string): Change[] | undefined {
  if (kind === 'Node') return [{ change: 'remove-node', node: name }];
  if (kind === 'Service') return [{ change: 'delete-service', namespace, service: name }];
  return undefined;
}

/** What a change would do, as the leader works it out. */
export interface DryRun {
  change: Change;
  /** Blocking first. */
  findings: {
    severity: 'blocking' | 'warning';
    reason: string;
    object?: string;
    namespace?: string;
    message: string;
  }[];
  moves: { namespace: string; volume: string; from: string; to: string; bytes?: number }[];
  /** Tasks it would stop where they run. */
  stopped: number;
  /** Findings in namespaces the user may not read. */
  hidden?: number;
}

/** A long operation (`legion activity`, legion_api::activity). */
export interface Operation {
  id: string;
  kind: 'drain' | 'move' | 'restore' | 'replica-copy' | 'backup' | 'delete-namespace';
  target: { kind?: string; namespace?: string; name?: string };
  what: string;
  /** Who asked: for the cluster admin only. */
  by?: string;
  /** The drain a move is part of. */
  partOf?: string;
  beganMs: number;
  endedMs?: number;
  state: 'running' | 'succeeded' | 'failed' | 'cancelled';
  stage: string;
  bytes: number;
  totalBytes?: number;
  message?: string;
  stages?: { stage: string; atMs: number }[];
  output?: { atMs: number; text: string }[];
}

/** Long operations as the leader follows them, as `legion activity -w`:
 * all of them first, then each as it changes; `update` gets them all,
 * oldest first, each time. Open again when the connection drops. */
export function followActivity(
  update: (ops: Operation[]) => void,
  failed: (why: string) => void
): () => void {
  const ops = new Map<string, Operation>();
  let first = true;
  return keepOpen(
    async () => {
      first = true;
      return { what: 'activity' };
    },
    (e) => {
      if (first) ops.clear();
      first = false;
      for (const op of e.operations as Operation[]) ops.set(op.id, op);
      update([...ops.values()].sort((a, b) => a.beganMs - b.beganMs));
    },
    failed
  );
}
