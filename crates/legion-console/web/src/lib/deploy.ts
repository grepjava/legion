// "Deploy from an image" (CONSOLE.md phase 5): a form's answers as the
// objects `legion apply` takes, a Service and, when asked, a new Volume
// for it. The form writes YAML only; the server checks it on apply.
import { t } from '#lib/i18n.svelte.ts';

export type Probe = 'none' | 'http' | 'tcp';
export type WorkloadKind = 'jail' | 'vm';
export type VmBoot = 'uefi' | 'freebsd';
export type VmDiskDriver = 'virtio-blk' | 'nvme';

export interface DeployForm {
  workload: WorkloadKind;
  name: string;
  namespace: string;
  image: string;
  replicas: number;
  /** Optional hard cap on placed tasks per node (`>= 1`); 0 for unlimited. */
  maxReplicasPerNode: number;
  /** Arguments replacing the image's command, one per line; none keeps it. */
  command: string;
  /** VM vCPUs (used when `workload === 'vm'`). */
  vmCpus: number;
  /** VM guest memory such as `512Mi` or `2Gi`. */
  vmMemory: string;
  /** VM boot mode (`uefi` or `freebsd`). */
  vmBoot: VmBoot;
  /** VM persistent disk driver (`virtio-blk` or `nvme`). */
  vmDiskDriver: VmDiskDriver;
  /** Thin-provision a new VM block Volume (`sparse: true`). */
  vmDiskSparse: boolean;
  /** Optional cloud-init SSH authorized keys (one public key per line). */
  vmSshKeys: string;
  /** Optional Secret name in the namespace holding cloud-init user-data. */
  vmUserDataSecret: string;
  /** Optional inline cloud-init user-data. */
  vmUserData: string;
  /** The port the container listens on; 0 for none. */
  port: number;
  /** Reachable on every node at this port, through the routing mesh; 0 to
   * stay inside the cluster. */
  publishedPort: number;
  /** `NAME=value`, one per line. */
  env: string;
  /** Where a Volume is mounted (jail); empty for none. */
  mountPath: string;
  /** The Volume's name: one there is, or one made here with `volumeSize`. */
  volume: string;
  /** A size such as `1Gi` makes the Volume; empty uses one there is. */
  volumeSize: string;
  /** Seconds between copies of the Volume made here to another node; 0
   * for no replica. */
  replicaEvery: number;
  /** Who hands the Volume to its replica when its node is gone: automatic
   * also has the tasks stop where they are cut off (`onPartition: stop`),
   * which it needs. */
  failover: 'manual' | 'automatic';
  probe: Probe;
  /** For an HTTP probe. */
  probePath: string;
  /** Such as `256Mi`; empty for no limit. */
  memory: string;
  /** Such as `500m`; empty for no request. */
  cpu: string;
  /** Mount short-lived auto-rotated SPIFFE certificate on tmpfs (jail only). */
  workloadIdentity: boolean;
  /** Optional TTL such as `24h` or `1h`; empty uses the default (`24h`). */
  identityTtl: string;
  /** Also write a signed ES256 OIDC JWT to `<mountPath>/token`. */
  identityToken: boolean;
  /** Automatically roll tasks when a referenced Config or Secret changes. */
  rollOnDataChange: boolean;
  /** Enable automatic replica scaling. */
  autoscale: boolean;
  /** Minimum replicas when autoscaling (0 enables scale-to-zero). */
  autoscaleMin: number;
  /** Maximum replicas when autoscaling. */
  autoscaleMax: number;
  /** Optional target HTTP requests per second per replica; 0 for unset. */
  autoscaleRps: number;
  /** Optional target concurrent in-flight HTTP requests per replica; 0 for unset. */
  autoscaleConcurrency: number;
  /** Optional target p95 HTTP response latency (e.g. `100ms`); empty for unset. */
  autoscaleP95Latency: string;
  /** Optional scale-to-zero idle timeout (e.g. `5m`); empty uses `downDelay`. */
  autoscaleIdleTimeout: string;
}

export function blank(namespace: string): DeployForm {
  return {
    workload: 'jail',
    name: '',
    namespace,
    image: '',
    replicas: 1,
    maxReplicasPerNode: 0,
    command: '',
    vmCpus: 2,
    vmMemory: '512Mi',
    vmBoot: 'uefi',
    vmDiskDriver: 'virtio-blk',
    vmDiskSparse: true,
    vmSshKeys: '',
    vmUserDataSecret: '',
    vmUserData: '',
    port: 0,
    publishedPort: 0,
    env: '',
    mountPath: '',
    volume: '',
    volumeSize: '',
    replicaEvery: 0,
    failover: 'manual',
    probe: 'none',
    probePath: '/',
    memory: '',
    cpu: '',
    workloadIdentity: false,
    identityTtl: '',
    identityToken: false,
    rollOnDataChange: false,
    autoscale: false,
    autoscaleMin: 1,
    autoscaleMax: 4,
    autoscaleRps: 0,
    autoscaleConcurrency: 0,
    autoscaleP95Latency: '',
    autoscaleIdleTimeout: ''
  };
}

/** The env lines as `{name, value}`, or why a line is wrong. */
export function envVars(text: string): { name: string; value: string }[] | string {
  const out: { name: string; value: string }[] = [];
  for (const [i, raw] of text.split('\n').entries()) {
    const line = raw.trim();
    if (!line || line.startsWith('#')) continue;
    const eq = line.indexOf('=');
    if (eq <= 0) return t('environment line {line}: write NAME=value', { line: i + 1 });
    out.push({ name: line.slice(0, eq).trim(), value: line.slice(eq + 1) });
  }
  return out;
}

/** The objects the form describes, in the order to apply them, or why it
 * cannot describe any yet. */
export function objects(f: DeployForm): object[] | string {
  const isVm = f.workload === 'vm';
  const name = f.name.trim();
  const image = f.image.trim();
  if (!name) return t('give the service a name');
  if (!f.namespace) return t('choose a namespace');
  if (!image) return t('give an image');
  const env = isVm ? [] : envVars(f.env);
  if (typeof env === 'string') return env;
  if (isVm) {
    if (!f.vmCpus || f.vmCpus < 1) return t('a VM needs at least 1 vCPU');
    if (!f.vmMemory.trim()) return t('a VM needs guest memory (e.g. 512Mi)');
    if (f.vmUserDataSecret.trim() && f.vmUserData.trim()) {
      return t('set either inline cloud-init user-data or a Secret, not both');
    }
  }
  const mount = f.mountPath.trim();
  const hasVmDisk = isVm && !!(f.volume.trim() || f.volumeSize.trim());
  const hasVolume = isVm ? hasVmDisk : !!mount;
  const volume = f.volume.trim() || name;
  if (f.probe !== 'none' && !f.port) return t('a probe needs the port the container listens on');
  if (f.publishedPort && !f.port) return t('publishing needs the port the container listens on');
  const making = hasVolume && !!f.volumeSize.trim();
  if (f.replicaEvery && !making) return t('a replica is kept of a Volume made here: give its size');
  if (f.replicaEvery && f.replicaEvery < 10) return t('a replica is copied at most every 10 seconds');
  const automatic = !!f.replicaEvery && f.failover === 'automatic';

  const container: Record<string, unknown> = { name, image };
  if (isVm) {
    const vm: Record<string, unknown> = {
      cpus: f.vmCpus,
      memory: f.vmMemory.trim(),
      boot: f.vmBoot
    };
    if (hasVmDisk) {
      const disk: Record<string, unknown> = { volume: 'data' };
      if (f.vmDiskDriver !== 'virtio-blk') disk.driver = f.vmDiskDriver;
      vm.disks = [disk];
    }
    const sshKeys = f.vmSshKeys
      .split('\n')
      .map((l) => l.trim())
      .filter(Boolean);
    const cloudInit: Record<string, unknown> = {};
    if (f.vmUserDataSecret.trim()) cloudInit.userDataSecret = f.vmUserDataSecret.trim();
    else if (f.vmUserData.trim()) cloudInit.userData = f.vmUserData;
    if (sshKeys.length) cloudInit.sshAuthorizedKeys = sshKeys;
    if (Object.keys(cloudInit).length) vm.cloudInit = cloudInit;
    container.vm = vm;
  } else {
    const command = f.command
      .split('\n')
      .map((l) => l.trim())
      .filter(Boolean);
    if (command.length) container.command = command;
    if (env.length) container.env = env;
  }
  if (f.port) container.ports = [{ name: 'main', containerPort: f.port }];
  if (!isVm) {
    const requests: Record<string, string> = {};
    const limits: Record<string, string> = {};
    if (f.cpu.trim()) requests.cpu = f.cpu.trim();
    if (f.memory.trim()) {
      requests.memory = f.memory.trim();
      limits.memory = f.memory.trim();
    }
    const resources: Record<string, unknown> = {};
    if (Object.keys(requests).length) resources.requests = requests;
    if (Object.keys(limits).length) resources.limits = limits;
    if (Object.keys(resources).length) container.resources = resources;
  }
  if (f.probe === 'http') {
    container.probes = { readiness: { http: { path: f.probePath.trim() || '/', port: 'main' } } };
  } else if (f.probe === 'tcp') {
    container.probes = { readiness: { tcp: { port: 'main' } } };
  }
  if (!isVm && mount) container.volumeMounts = [{ name: 'data', path: mount }];

  const pod: Record<string, unknown> = { containers: [container] };
  if (!isVm && f.workloadIdentity) {
    const id: Record<string, unknown> = { enabled: true };
    if (f.identityTtl.trim()) id.ttl = f.identityTtl.trim();
    if (f.identityToken) id.token = true;
    pod.identity = id;
  }
  // Failing over on its own, the Volume needs its writers to stop where
  // they are cut off, so the old copy takes no writes as the replica takes
  // over.
  if (automatic) pod.onPartition = 'stop';
  if (hasVolume) pod.volumes = [{ name: 'data', volume: { name: volume } }];
  const spec: Record<string, unknown> = { mode: 'replicated', replicas: f.replicas, pod };
  if (f.maxReplicasPerNode > 0) {
    spec.placement = { maxReplicasPerNode: Math.floor(f.maxReplicasPerNode) };
  }
  if (f.autoscale) {
    if (f.autoscaleMin < 0) return t('autoscale minimum must be at least 0');
    if (f.autoscaleMax < 1 || f.autoscaleMin > f.autoscaleMax) {
      return t('autoscale minimum must be at most maximum');
    }
    const hasTraffic =
      f.autoscaleRps > 0 || f.autoscaleConcurrency > 0 || !!f.autoscaleP95Latency.trim();
    if (!hasTraffic) {
      return t('set at least one autoscale target (RPS, concurrency, or p95 latency)');
    }
    const auto: Record<string, unknown> = {
      min: f.autoscaleMin,
      max: f.autoscaleMax
    };
    if (f.autoscaleRps > 0) auto.rps = f.autoscaleRps;
    if (f.autoscaleConcurrency > 0) auto.concurrency = f.autoscaleConcurrency;
    if (f.autoscaleP95Latency.trim()) auto.p95Latency = f.autoscaleP95Latency.trim();
    if (f.autoscaleMin === 0 && f.autoscaleIdleTimeout.trim()) {
      auto.idleTimeout = f.autoscaleIdleTimeout.trim();
    }
    spec.autoscale = auto;
  }
  if (f.rollOnDataChange) spec.update = { rollOnDataChange: true };
  if (f.port) {
    const port: Record<string, unknown> = { name: 'main', port: f.port, targetPort: 'main' };
    if (f.publishedPort) {
      port.publish = 'ingress';
      port.publishedPort = f.publishedPort;
    }
    spec.endpoint = { mode: 'vip', ports: [port] };
  }

  const out: object[] = [];
  if (making) {
    const vspec: Record<string, unknown> = { size: f.volumeSize.trim() };
    if (isVm) {
      vspec.driver = 'zfs';
      vspec.volumeMode = 'block';
      if (f.vmDiskSparse) vspec.sparse = true;
    }
    if (f.replicaEvery) {
      vspec.replica = automatic
        ? { everySeconds: f.replicaEvery, failover: 'automatic' }
        : { everySeconds: f.replicaEvery };
    }
    out.push({
      apiVersion: 'legion/v1',
      kind: 'Volume',
      metadata: { name: volume, namespace: f.namespace },
      spec: vspec
    });
  }
  out.push({
    apiVersion: 'legion/v1',
    kind: 'Service',
    metadata: { name, namespace: f.namespace },
    spec
  });
  return out;
}
