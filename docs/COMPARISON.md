# Legion compared with Docker Swarm, Kubernetes, CBSD, BastilleBSD and Sylve

How Legion's features compare with Docker's cluster mode (Swarm) and
Kubernetes, with the FreeBSD jail managers [CBSD and BastilleBSD](#cbsd-and-bastillebsd),
and with the FreeBSD host management plane [Sylve](#sylve).
Legion takes Swarm's way of running a cluster (one binary,
built-in Raft and PKI, `init` and `join`, compose files) and adds the parts
of Kubernetes that teams sharing a cluster need (namespaces, RBAC, network
policy, quotas, jobs, stateful services, autoscaling). It runs only on
FreeBSD, with jails instead of Linux containers. [DESIGN.md](DESIGN.md)
has the design and [PHASE.md](../PHASE.md) what is built.

In the tables, **Add-on** means Kubernetes defines the feature but a
cluster needs a separate component to provide it (a CNI plugin, an
ingress controller, metrics-server and so on). Legion's column describes
what is built today, not what is planned.

## In short

| | Legion | Docker Swarm | Kubernetes |
|---|---|---|---|
| Hosts | FreeBSD 15 and newer (amd64; aarch64 builds but is not yet qualified) | Linux, Windows | Linux (Windows workers) |
| Workloads | Jails, run by Legion itself (no Docker, containerd or Podman); their root file systems come from OCI images pulled from any registry into ZFS. Linux images run in jails through FreeBSD's Linux compatibility layer | Linux and Windows containers | Linux and Windows containers |
| What you install | One binary on every node | Docker Engine on every node | Control plane (API server, etcd, scheduler, controllers), kubelet, a container runtime, a CNI plugin, then add-ons |
| Configuration | YAML objects, or compose files as stacks | Compose files, `docker service` flags | YAML objects, Helm charts, operators |
| Extensible API | No (fixed kinds) | No | Yes (CRDs, operators, webhooks) |
| Scale it is built for | Up to 256 nodes (one /24 of the pod network each) and about 20,000 tasks | Hundreds of nodes | Thousands of nodes |
| Maturity | New (v0.4.0), qualified on FreeBSD VMs, not used in production | Mature, in maintenance | Mature, very widely used |

Choose Legion to run services on FreeBSD hosts with ZFS, pf and jails,
without assembling a stack of components. Choose Swarm or Kubernetes for
Linux hosts, an ecosystem of tools and charts, or proven production use.

## Cluster and control plane

| Feature | Legion | Docker Swarm | Kubernetes |
|---|---|---|---|
| Set-up | `legion init`; `legion join <token>` | `docker swarm init`; `docker swarm join` | kubeadm, a distribution, or a managed service |
| Cluster store | Raft (openraft) built into the daemon, on redb | Raft built into the engine | etcd, a separate process |
| Join tokens | Separate worker and manager tokens; the token holds the CA's digest | Same | Bootstrap tokens (kubeadm) |
| Cluster CA and node certificates | Built in; renewed automatically; the CA rotated in place with `legion ca rotate` | Built in; rotated automatically | kubeadm creates them; kubelet client certificates rotate |
| Revoking a node's certificate | Removing the node refuses its certificates, a manager's too; not one certificate by itself | No | No (certificates expire; remove RBAC rights) |
| Store encrypted at rest | Always | Always (Raft log) | Optional (`EncryptionConfiguration`, per resource type) |
| Locking the managers' keys | `legion autolock`; `legion unlock` after a restart | `docker swarm --autolock`; `unlock` | No |
| Backup and restore | `legion backup`; offline `legion restore` | Copy `/var/lib/docker/swarm` offline | etcd snapshot and restore |
| Floating API address | Built in (CARP, `--vip`) | No (external load balancer) | No (external load balancer or keepalived) |
| Promoting and demoting managers | `legion node promote`, `demote` | `docker node promote`, `demote` | Not applicable (control-plane nodes are set up as such) |
| Node health | Heartbeats every 2 s; `suspect` after 10 s takes its tasks out of load balancing; `down` after 40 s replaces them | Heartbeats; down after missed heartbeats | Node leases; tasks evicted after a timeout (5 min by default) |
| Drain and pause | `legion node drain`, `pause`, `activate` | `docker node update --availability` | `kubectl drain`, `cordon`, `uncordon` |

## Workloads

| Feature | Legion | Docker Swarm | Kubernetes |
|---|---|---|---|
| Unit of scheduling | Pod: containers sharing a network stack, each its own jail | Task: one container | Pod |
| Sidecars | Yes (more containers in the pod) | No | Yes |
| Init containers | Yes | No | Yes |
| Replicated services | Yes | Yes | Deployment |
| One task per node | `mode: global` | `--mode global` | DaemonSet |
| Stateful services | `mode: stateful`: names `<svc>-<n>`, a volume per ordinal, ordered start and updates | No | StatefulSet |
| Jobs | Replicated and global, with completions, parallelism, backoff and deadline | `replicated-job`, `global-job` | Job (no global form) |
| Scheduled jobs | CronJob (UTC), with concurrency policy | No | CronJob |
| Rolling updates | Parallelism, delay, `start-first` or `stop-first`, failure action, monitor window | Same | maxSurge, maxUnavailable |
| Rollback | Automatic on failure, or `legion rollback` | Automatic, or `docker service rollback` | `kubectl rollout undo` |
| Disruption budgets | `maxUnavailable` on the service, honoured by drains and updates | No | PodDisruptionBudget |
| Autoscaling | Built in: `rctl` CPU/memory plus HTTP RPS, in-flight concurrency and p95 latency from the `Route` proxy, and scale-to-zero (`min: 0`) with request-holding wake-up; no metrics server | No | HorizontalPodAutoscaler (needs metrics-server add-on); request-based scaling and scale-to-zero via KEDA or Knative (add-ons) |
| Probes | Startup, liveness and readiness: exec, TCP, HTTP, gRPC | One healthcheck (exec) | Startup, liveness and readiness: exec, TCP, HTTP, gRPC |
| Restart policy | `any`, `on-failure`, `none`, with delay and attempts | Same | Always, OnFailure, Never |
| Private registries | `imagePullSecrets` (external); automatic cluster CA mTLS for `local://` (built-in) | `--with-registry-auth` | `imagePullSecrets` |
| Built-in OCI registry | Optional built-in HTTPS OCI v2 registry in the manager (`--registry-listen`, local/ZFS or S3 `BackupTarget` backend, cluster CA + RBAC, `local://<ns>/<name>:<tag>`, GC) | No (deploy `registry:2` separately) | No (external registry or add-on; OpenShift ships one) |
| Building images | `Build` objects, run with `legion local` on nodes labelled `legion.builder=true`; or `legion build`, buildah or Podman by hand ([IMAGES.md](IMAGES.md)); a native base and recipes for PostgreSQL, Redis, nginx, Node.js and Python in `examples/` | `docker build` | No (external tools) |
| Linux images | Run through FreeBSD's Linux layer (`linux64`) on nodes started with `--linux`, not on a Linux kernel; a Service running one is pointed to a native recipe where there is one | Native | Native |

## Scheduling

| Feature | Legion | Docker Swarm | Kubernetes |
|---|---|---|---|
| Requests (for placement) and limits (enforced) | Yes; limits through rctl | Reservations and limits | Requests and limits |
| Nodes without enforceable limits | Pods with limits are not placed on them (no `kern.racct`) | Not applicable | Not applicable |
| Constraints on node labels and attributes | Yes | Yes | nodeSelector, node affinity |
| Spreading over a label (such as zone) | `spread` preferences, nested | `--placement-pref spread` | topologySpreadConstraints |
| Affinity and anti-affinity between pods | Between services: `placement.affinity` and `antiAffinity`, required or preferred | No | Yes |
| Taints and tolerations | `NoSchedule`, `PreferNoSchedule`, `NoExecute` | No | Yes |
| Most replicas per node | Yes (`placement.maxReplicasPerNode`; Compose `deploy.placement.max_replicas_per_node`) | `--replicas-max-per-node` | Through spread constraints or anti-affinity |
| Priority and preemption | A service's `priority`; a task that fits nowhere stops lower ones | No | PriorityClass |

## Networking

| Feature | Legion | Docker Swarm | Kubernetes |
|---|---|---|---|
| Pod network | Routed: one subnet per node, a WireGuard mesh between nodes | VXLAN overlay networks | Add-on (a CNI plugin: routed, overlay or eBPF) |
| Encryption between nodes | Always (WireGuard) | Optional per network (IPsec) | Depends on the CNI plugin |
| IPv6 | Dual-stack: every address has an IPv6 twin | Optional per network | Dual-stack |
| Service virtual IPs | Yes, balanced by pf | Yes, by IPVS | Yes, by kube-proxy or the CNI plugin |
| DNS round robin instead of a VIP | `endpoint: { mode: dnsrr }` | `--endpoint-mode dnsrr` | Headless Services |
| Service DNS | `<svc>`, `<svc>.<ns>`, `<svc>.<ns>.legion`, AAAA too | Service names on shared networks | `<svc>.<ns>.svc.cluster.local` |
| Publishing a port on every node | `publish: ingress` (routing mesh) | Ingress routing mesh | NodePort |
| Publishing on the node running the task | `publish: host` | `mode=host` | hostPort |
| External load balancer integration | An address on the nodes' network held by one ready node with CARP (`endpoint.loadBalancer`), as MetalLB's layer 2 mode | No | LoadBalancer Services (cloud or MetalLB) |
| HTTP routing by host and path | `Route` objects, served by a proxy in the agent: weighted/canary backends, header/cookie matches, `stripPrefix`/`rewritePath`, response headers, CORS, token-bucket rate limiting (`429`), and HTTPS by SNI from Secrets | No | Ingress or Gateway API, with a controller (add-on) |
| HTTP/2 to backends | Yes (`protocol: h2c` / `grpc`), plus RFC 8441 WebSocket over HTTP/2 and backend retries | Not applicable | Depends on the controller |
| Automatic certificates (ACME) | Yes, for `Route` objects (HTTP-01 and DNS-01 for wildcards via Cloudflare, RFC 2136 or webhook) | Not applicable | Depends on the controller |
| Namespace isolation by default | Yes (a namespace's tasks reach only each other, unless `open`) | Through separate networks | No (everything reaches everything) |
| Network policy | Ingress and egress by namespace, labels, ports and CIDR; enforced by pf | No | NetworkPolicy, enforced by the CNI plugin |
| Nodes behind NAT | Workers, reached through their keepalives; two behind NATs through a relay node (`--mesh-nat`, `--mesh-relay`); managers need a reachable address | Needs reachable addresses | Depends on the CNI plugin |

## Storage

| Feature | Legion | Docker Swarm | Kubernetes |
|---|---|---|---|
| Local volumes | ZFS datasets, a size as quota | Local driver | hostPath, local PersistentVolumes |
| Network volumes | NFS, iSCSI (UFS on the LUN), plugins as executables (`hostpath`, `sshfs` and `rclone` shipped); or NFS and iSCSI a node of the cluster provides from its ZFS | Volume plugins | CSI drivers (add-on) |
| Per-replica volumes | From claims in stateful services | No | volumeClaimTemplates |
| Moving a volume between nodes | `zfs send` when a node drains, or `legion volume move` | No | Only with network storage |
| Replicated local volumes | A ZFS Volume's `replica`: incremental `zfs send` to another node every so often; the Volume carries on there when its node is removed, or is down (automatically, or by hand with `legion volume promote`) | No | With a replicating CSI driver |
| Snapshots | Before each update of a stateful service; rolled back with it | No | VolumeSnapshot, with a CSI driver |
| Scratch space in memory | `tmpfs` volumes | `--mount type=tmpfs` | `emptyDir: { medium: Memory }` |

## Configuration and secrets

| Feature | Legion | Docker Swarm | Kubernetes |
|---|---|---|---|
| Secrets | Files on a tmpfs per task, or environment variables; optional leader-side external sync (`vault`, `aws`, `s3`) and `age` decryption (`Secret.spec.external`, `legion secret age-keygen|encrypt|sync`) | Files on a tmpfs (static) | Files or environment variables (external/encrypted secrets via add-ons: External Secrets Operator, Sealed Secrets, SOPS) |
| Configs | Yes | Yes | ConfigMaps |
| Auto-rollout on Config/Secret change | Opt-in per Service (`update.rollOnDataChange: true`), rolling through the normal update strategy | Immutable configs/secrets (rotate by creating a new name) | No built-in rollout on edit (hash annotations, Reloader add-on, or immutable ConfigMaps/Secrets) |
| Compose files | `legion stack deploy`; `stack convert` writes native YAML | `docker stack deploy` | No (Kompose converts) |
| Server-side diff | `legion diff` | No | `kubectl diff` |

## Multi-tenancy and security

| Feature | Legion | Docker Swarm | Kubernetes |
|---|---|---|---|
| Namespaces | Yes; scope names, DNS, quotas, RBAC and isolation | No | Yes |
| Users and roles | Certificates per user; `view`, `edit`, `admin` per namespace | No (one admin) | RBAC with custom roles; many authentication methods |
| Workload identities | Opt-in auto-rotated SPIFFE X.509 certs (`spiffe://<trust-domain>/ns/<ns>/...`) and ES256 OIDC JWTs (`/.well-known/jwks.json`) on private pod `tmpfs` via atomic `..data` swap; live namespace `RoleBinding`s for API & cluster registry | No | Projected ServiceAccount JWTs (X.509 mTLS via SPIRE / cert-manager / service mesh add-ons) |
| Custom roles | No | No | Yes |
| Quotas | CPU, memory, tasks, volumes and storage per namespace | No | ResourceQuota, LimitRange |
| Workload isolation | A jail per container, with its own network stack | Linux namespaces and cgroups | Linux namespaces and cgroups |
| Hardened by default | No raw sockets, chflags, mlock, SysV IPC or mounts; securelevel 2 | Default capabilities, seccomp profile | Depends on Pod Security Admission |
| Loosening per workload | `security.allow`, only as far as the namespace permits | `--cap-add` and similar | securityContext, limited by Pod Security levels |
| Admission webhooks | No | No | Yes |
| Image signatures and attestations | `ImagePolicy`: cosign key-pair signatures, and signed SLSA provenance and SBOM attestations, enforced or warned per repository pattern; Builds sign and attest with `legion local` | Docker Content Trust, checked by the client | With a policy add-on (Sigstore policy-controller, Kyverno) |

## Operations

| Feature | Legion | Docker Swarm | Kubernetes |
|---|---|---|---|
| Logs | `legion logs` through any manager, including multiplexed `service/<name>` / `-l` follow across rolling updates and built-in `LogSink` shipping (Loki, OTLP/HTTP, S3, syslog); a finished task's output is kept | `docker service logs` | `kubectl logs` |
| Host readiness | Each agent runs `legion doctor`'s checks every minute; a node lacking a requirement (pf anchors, ZFS root, kernel modules, or what its spec requires) takes no new tasks | No | Node conditions and their taints |
| Starting a workload from the command line | `legion run` (Service + optional Volume and HTTPS Route) and `legion expose` (Route), plus `--dry-run -o yaml` to graduate straight to `legion apply` / GitOps | `docker service create`, and `docker run` on one node | `kubectl run`, `kubectl create deployment`, `kubectl expose` |
| Exec into a task | `legion exec`, through any manager | Only on the node (`docker exec`) | `kubectl exec` |
| Port forwarding | `legion port-forward` | No | `kubectl port-forward` |
| Watching objects | `legion watch` | `docker events` | `kubectl get --watch` |
| Multi-cluster CLI contexts | `legion context add|use|list|current|rm|unset` and `--context` / `LEGION_CONTEXT` (`0600` `~/.config/legion/contexts.yaml`) | `docker context` | `kubectl config use-context` (`kubeconfig`) |
| Live view in the terminal | `legion top`: every kind of object, CPU and memory with graphs, details and YAML, a log of changes, and keys to drain, scale, roll back, move, delete, follow logs and open shells | `docker stats` (one node), `docker service ps` | `kubectl top`; k9s and others, separately |
| Web UI | Built in (`--console-listen`): every kind of object, deploying, logs, shells, files, image details and scans, alerts, usage over 30 days, topology, replication, pools, long operations, checks before a drain or deletion, as the signed-in user; a Grafana dashboard for its metrics | No; Portainer and others, separately | The Kubernetes Dashboard, an add-on |
| Metrics | Prometheus endpoint: cluster state (each task's state, node, image and start), ZFS space per node and Volume, and each container's CPU, memory and I/O; a Grafana dashboard | Engine metrics endpoint | metrics-server, kube-state-metrics, cAdvisor in kubelet |
| Alerts sent | Built in: node down, pool degraded, replica stale and others, sent by `AlertReceiver`s by webhook, ntfy or SMTP | No | Prometheus Alertmanager (add-on) |
| Packaging | rc.d script under daemon(8), newsyslog entry, release tarballs built by a script, FreeBSD port (`sysutils/legion`, synced in `packaging/freebsd/port/` with CI-checked `Makefile.crates`); release tarballs for amd64 on GitHub | Distribution packages | Distribution packages, many installers |
| Running containers by hand beside the cluster | Yes; Legion touches only its own jails and pf anchors | Yes | Not recommended |

## Not in Legion

Things Swarm or Kubernetes have that Legion does not, and is not
planning soon:

- Linux or Windows hosts, and any Linux kernel feature that FreeBSD's
  Linux layer does not provide.
- Custom resources, operators, admission webhooks, Helm or the Kubernetes
  API (non-goals; see [DESIGN.md](DESIGN.md) §2).
- Custom roles.
- Integration with cloud load balancers (a `loadBalancer` address is held
  on the nodes' own network).
- Revoking one certificate by itself: a node's certificates stop working
  when it is removed, a user's access goes with their RoleBindings, and
  `legion ca rotate` replaces every certificate at once.
- Managers behind NAT, and IPv6 NAT to the outside.
- A virtual machine sharing its pod with other containers: a VM is its
  pod's only container.

## CBSD and BastilleBSD

CBSD and BastilleBSD also manage jails on FreeBSD, but solve a different
problem from Legion:

- **Legion** is a multi-node container orchestrator. Workloads are pods of
  disposable jails built from OCI images (or Docker Compose stacks),
  scheduled across a cluster with built-in Raft state, mTLS, a WireGuard
  mesh, service discovery, probes and rolling updates.
- **CBSD** is a virtual environment framework (C utilities, shell scripts
  and per-node SQLite) that manages both FreeBSD jails and `bhyve`, Xen or
  QEMU virtual machines, with interactive `bsdconfig`-style TUI menus and
  full-OS jail lifecycles.
- **BastilleBSD** is a lightweight single-host jail manager written in
  POSIX shell that provisions thin (`nullfs`) or thick jails from FreeBSD
  base releases and automates them with `Bastillefile` templates.

| Feature | Legion | CBSD | BastilleBSD |
|---|---|---|---|
| Primary role | Multi-node declarative container orchestrator | Single- or multi-host jail and VM (`bhyve`/Xen) management framework | Single-host jail provisioning and templating tool |
| Implementation | One Rust binary (`legion` daemon and CLI), no external dependencies | C binaries, shell scripts and per-node SQLite | POSIX `/bin/sh` scripts |
| Packaging and images | OCI images from any registry (plus Linux OCI images via `linux64`), Compose files (`legion stack deploy`) | FreeBSD base releases, `CBSDfile`, exported image archives, VM disk/ISO images | FreeBSD base releases (`bastille bootstrap`) and `Bastillefile` templates |
| Unit of workload | Pod (one or more container jails sharing a VNET stack, plus init and sidecar containers) | Individual jail (thin or thick) or virtual machine (`bhyve`) | Individual jail (thin `nullfs` or thick ZFS/UFS) |
| Cluster state | Built-in Raft (`openraft` on `redb`), automatic CA and mTLS, `legion init` and `legion join` | Per-node SQLite; multi-node relies on external brokers (`cbsd-mq`), Reggae or configuration management | Single host (multi-host via external tools such as Ansible or Salt) |
| Scheduling and failover | Controllers reconcile desired replicas, `global` and `stateful` services, `Job`/`CronJob`, probes, rolling updates, rollbacks, `rctl` and HTTP traffic autoscaling (with scale-to-zero) and automatic replacement when a node goes down | Imperative start/stop (`jstart`, `bstart`) and manual or scripted cold/live migration (`jcoldmigrate`) between hosts | Imperative start/stop/upgrade (`bastille start`, `stop`, `upgrade`) on the host |
| Networking | Cluster-wide routed VNET (`/24` per node over an automatic WireGuard mesh, dual-stack IPv6), `pf` Service VIPs, ingress routing mesh, built-in DNS (`<svc>.<ns>.legion`), L7 `Route` proxy and `NetworkPolicy` | Host bridges, VNET/`epair`, shared IP, NAT helpers; cross-host overlays configured externally | Shared IP (`lo1` with `pf` rdr), VNET (`epair` and bridge) or interface binding on the host |
| Storage | Required ZFS pool (`--zfs-root`): OCI layer clones, quota-enforced ZFS volumes, `zfs send` on drain or `volume move`, stateful pre-update snapshots, NFS and iSCSI | ZFS datasets and zvols, UFS, `md`, NFS/Gluster/Ceph helpers | ZFS datasets or UFS directories with `nullfs` mounts |
| Multi-tenancy and security | Namespaces, per-user client certificates and RBAC (`view`, `edit`, `admin`), namespace quotas, hardened default jail profile (`securelevel 2`, no raw sockets or mounts) | Host root/operator tool; per-jail `rctl` limits, sysctls and `devfs` rulesets | Host root/operator tool; per-jail `rctl` limits and `jail.conf` settings |
| Observability | Web console and `legion top` cluster TUI, Prometheus metrics endpoint, `legion logs`, `exec` and `port-forward` through any manager | `cbsd jstatus`, TUI dialogs, optional Prometheus exporter | `bastille list`, `bastille top` (wraps host `top`/`jls`) |

Choose **Legion** to run replicated, self-healing services from OCI images
or Compose files across one or more FreeBSD 15 hosts with built-in
clustering, service discovery, load balancing and multi-tenant isolation.
Choose **CBSD** when you need `bhyve` virtual machines alongside full-OS
FreeBSD jails or interactive TUI management. Choose **BastilleBSD** when you
want a minimal shell tool on a single host to manage traditional FreeBSD
base or thin jails with `Bastillefile` templates. Because Legion touches
only its own ZFS subtree (`<pool>/legion`), bridge (`legion0`) and `pf`
anchors (`legion/*`), it can run on the same host beside CBSD or
BastilleBSD jails.

## Sylve

[Sylve](https://sylve.io) also runs on FreeBSD 15, uses jails, ZFS, pf
and WireGuard, keeps its cluster in Raft and has a web UI, so it can look
like the same thing. It is a different kind of tool: a management plane
for hosts, in the way Proxmox is for Linux, where Legion is an
orchestrator for applications.

- **Legion** runs applications: you declare a Service (an image, how many
  replicas, its ports, volumes and routes) and controllers keep it so,
  choosing the nodes, replacing what fails, rolling updates out and
  balancing traffic to the replicas.
- **Sylve** manages machines and what is on them: you create each bhyve
  VM, jail or Podman container by hand in its web UI, API or
  CLI, on the node you choose, and look after it there, beside the host's
  ZFS pools, network, firewall, file shares and backups.

This compares with Sylve as its main branch stands (`6993ec1a`,
2026-11-21), which Sylve ships as its rolling `tip` build and its
[documentation](https://sylve.io/docs/) describes; its latest tagged
release is v0.3.1. It was checked on 2026-11-22 against that
documentation and the source.

| Feature | Legion | Sylve |
|---|---|---|
| Primary role | Multi-node declarative orchestrator for services and jobs | Web management plane for FreeBSD hosts: VMs, jails, storage, networking, backups |
| Implementation | One Rust binary (daemon and CLI); Raft (`openraft` on `redb`) | One Go daemon per host with an embedded SvelteKit UI on port 8181, a REST API and a local CLI over a Unix socket; SQLite per node, HashiCorp Raft for the cluster's shared state |
| Workloads | Pods of jails run by Legion itself; a container can be a bhyve VM (FreeBSD or UEFI with cloud-init), its pod's only container | bhyve VMs through libvirt (PCI passthrough, TPM, cloud-init, VNC and serial consoles, templates, VMware import); FreeBSD jails; Linux jails (experimental); OCI containers through Podman and `ocijail` |
| Where root file systems come from | OCI images from any registry, pulled into ZFS; Linux images through `linux64` | Jails: a pkgbase bootstrap or an extracted `base.txz` or Linux root-FS tarball, then templates; containers: images pulled by Podman |
| Compose and app catalogs | Compose files as stacks (`legion stack deploy`) plus on-demand daemonless.io app catalog (`legion app`, console Apps page) | A catalog of 117 apps from daemonless.io, rendered into a container or a stack of them; their compose-style YAML is read for 12 keys (no health checks, replicas or builds); no upload of your own compose file |
| Declarative configuration | Every object is YAML, applied and reconciled (`legion apply`) | Imperative (UI, API, CLI); only a first-boot JSON for a host's pools, services, DNS and switches, not workloads |
| Where workloads run | The scheduler picks the node (resources, constraints, spread) | You pick the node for each VM, jail or container |
| Replicas and self-healing | Replicated and global Services, Jobs and CronJobs; a failed task is replaced, on another node when its node is down | One instance each; no replicas. Jails and VMs start at boot; restarted after a crash only under a replication policy; containers have Podman's restart policies |
| Failover when a node is lost | Tasks are rescheduled on other nodes; a Volume carries on from its replica | Per VM or jail, through a replication policy: needs three voters; manual, safe hand-off or forced recovery (which can lose the latest writes); early access, hidden behind Experimental Features |
| Moving a workload | Tasks are replaced, not moved; a Volume moves with `zfs send` (`legion volume move`, or on drain) | Staged migration of a VM or jail with ZFS send: copied while it runs, then stopped for the last changes ("not live migration", in Sylve's words) |
| Service discovery and load balancing | Cluster DNS (`<svc>.<ns>.legion`), a virtual IP per Service balanced by pf across nodes | Names between one stack's containers (`cni-dnsname`), dnsmasq lease names, mDNS; no load balancing |
| Ingress and TLS for workloads | `Route` objects by host and path, served by a proxy in the agent: weighted/canary backends, header/cookie match rules, path rewrites (`stripPrefix`/`rewritePath`), custom headers, CORS, token-bucket rate limiting (`429`), HTTP/1.1, HTTP/2 & `h2c`/gRPC backends, WebSocket over H2, retries, HTTPS by SNI with ACME HTTP-01 and DNS-01 (wildcards); a routing mesh for published ports | None for workloads; pf DNAT to a guest; certificates (Let's Encrypt and others) are for Sylve itself |
| Rolling updates and health checks | Rolling updates with parallelism, start-first or stop-first, rollback; readiness and liveness probes act on tasks | Neither for workloads; containers can check for a newer image and be upgraded one at a time |
| Networking across nodes | A routed pod network over an automatic WireGuard mesh, IPv4 and IPv6, with `NetworkPolicy` | Per node: managed bridges ("switches"), VLANs, dnsmasq DHCP and DNS, pf rules and NAT, a WireGuard server and clients, Dynamic DNS; no overlay between nodes |
| Storage | A required ZFS pool: image layer clones, ZFS filesystem Volumes and block `zvols` (thin/thick, `virtio-blk`/`nvme` for bhyve VMs) with quotas, NFS and iSCSI sources, scheduled snapshots with retention and clones | Pools, datasets, zvols, encryption, scrubs, S.M.A.R.T., scheduled snapshots with retention |
| Replication and backups | Volume replicas by incremental `zfs send` with manual or automatic failover; scheduled Volume backups to SSH ZFS, directory, or S3-compatible targets with retention and restore; native DB replication plugins (PostgreSQL, MySQL, MariaDB, Redis) with ZFS `seedFromSnapshot` and PITR; `legion backup` of cluster state | Replication policies between nodes (early access); scheduled backup jobs of datasets, jails and VMs to a remote ZFS host over SSH, with retention and restore |
| File sharing | None (not a NAS) | Samba (with AD and Kerberos), iSCSI targets, NFS |
| Users and access | Namespaces, per-user client certificates, RBAC (`view`, `edit`, `admin`), quotas | Local users, PAM, passkeys and OIDC; Proxmox-style roles with path ACLs |
| Metrics and alerts | Prometheus endpoint and Grafana dashboard; alerts (node down, pool degraded, replica stale and others) to webhooks, ntfy or SMTP | Charts in the UI; a Prometheus endpoint and Grafana dashboard; notifications to ntfy, Pushover, SMTP or Discord on disk S.M.A.R.T. and pool state |
| Platform | FreeBSD 15 and newer; amd64 (aarch64 builds) | FreeBSD 15.0 and newer (-STABLE advised); amd64 and arm64; libvirt for VMs |
| Maturity | New (v0.4.0), qualified on FreeBSD VMs, not used in production | v0.1.0 in March 2026, v0.3.1 the latest; one main developer, backed by Alchemilla and the FreeBSD Foundation; a large test suite |

Choose **Sylve** to run a few FreeBSD hosts as a small private cloud or
home lab, Proxmox-style: VMs with passthrough and consoles, hand-built
jails, ZFS pools, file shares and backups, all from a web UI. Choose
**Legion** to deploy applications from images and keep them running:
replicas spread over nodes, rescheduled when a node fails, updated in
rolling steps, found by name and reached through load-balanced routes,
all declared in files you can keep in Git. They meet at the edges: Sylve
has started on containers (one node at a time), and
Legion runs simple VMs as tasks.

They have not been tried on the same host. Legion keeps to its own ZFS
subtree (`<pool>/legion`), bridge and `pf` anchors, but when Sylve
manages the firewall it writes the whole of `/etc/pf.conf`, so Legion's
anchors would have to go into Sylve's advanced firewall sections. Separate
hosts are the safe arrangement.
