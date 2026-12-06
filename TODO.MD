# Legion: next enhancements

Written 22 November 2026, after comparing Legion with
[Sylve](docs/COMPARISON.md#sylve) where the two overlap. Each item says
what Legion does today (checked in the code and docs), what is missing,
a proposed shape, and when it is done. The shapes are proposals, to be
settled in [docs/DESIGN.md](docs/DESIGN.md) before building, as every
phase has been.

In order of priority:

1. [Scheduled Volume snapshots and backups](#1-scheduled-volume-snapshots-and-backups): built
2. [Moving a Volume while it runs](#2-moving-a-volume-while-it-runs): checked, already built
3. [Setting up pf for Legion](#3-setting-up-pf-for-legion): built
4. [Console sign-in with host accounts and passkeys](#4-console-sign-in-with-host-accounts-and-passkeys): not now (decided 22 November 2026: the certificate and one-time link suit, as Kubernetes' do)
5. [Ready-to-deploy applications](#5-ready-to-deploy-applications): built
6. [Console polish](#6-console-polish): built
7. [Console gaps found writing its documentation](#7-console-gaps-found-writing-its-documentation): built
8. [Ingress upgrades: ACME DNS-01, HTTP/2 & gRPC backends, and retries](#8-ingress-upgrades-acme-dns-01-http2--grpc-backends-and-retries): built
9. [ZFS-native database replication (`seedFromSnapshot`) and PITR verification](#9-zfs-native-database-replication-seedfromsnapshot-and-pitr-verification): built
10. [Persistent ZFS Volumes for bhyve VM pods](#10-persistent-zfs-volumes-for-bhyve-vm-pods): built
11. [Built-in GitOps reconciliation (`GitRepo`)](#11-built-in-gitops-reconciliation-gitrepo): built
12. [Weighted/canary `Route`s, path rewrites and rate limiting](#12-weightedcanary-routes-path-rewrites-and-rate-limiting): built
13. [Built-in cluster OCI registry](#13-built-in-cluster-oci-registry): built
14. [Workload identities (auto-rotated pod certificates and tokens)](#14-workload-identities-auto-rotated-pod-certificates-and-tokens): built
15. [Auto-rollout on `Config`/`Secret` change and external secrets](#15-auto-rollout-on-configsecret-change-and-external-secrets): built
16. [Request-based autoscaling and scale-to-zero](#16-request-based-autoscaling-and-scale-to-zero): built
17. [Imperative one-liner CLI (`legion run` and `legion expose`)](#17-imperative-one-liner-cli-legion-run-and-legion-expose): built
18. [Multiplexed Service logs and log shipping (`LogSink`)](#18-multiplexed-service-logs-and-log-shipping-logsink): built
19. [Multi-cluster CLI contexts, `maxReplicasPerNode`, `aarch64` and FreeBSD port](#19-multi-cluster-cli-contexts-maxreplicaspernode-aarch64-and-freebsd-port): built

## 1. Scheduled Volume snapshots and backups

**Today.**
- Snapshots are taken by hand (`legion volume snapshot`, `snapshots`,
  `rollback`, `rm-snapshot`), and by a stateful service's update when it
  asks (`update.snapshot: true`, dropped by the next update).
- A backup is `legion volume backup VOLUME -o FILE`, run by hand, one
  Volume at a time, written where the CLI runs.
- A Volume's `replica` keeps one copy on another node, every
  `everySeconds`. That is for failover, not a backup: it keeps only the
  last snapshot, so a deletion or a corruption reaches the replica at the
  next copy.

Nothing takes snapshots on a schedule, keeps a history of them, or sends
backups off the cluster on its own. Sylve does all three (periodic
snapshot jobs with retention; scheduled backup jobs to a remote ZFS host
over SSH, with retention and restore).

**Proposed.**
- *Snapshot schedule* on a Volume (and a stateful claim):
  `snapshots: { every: 1h, keep: 24 }`, or several, for example hourly
  kept for a day and daily kept for a month. The holding node's agent
  takes them (`@legion-auto-<time>`) and prunes those past `keep`.
  `legion volume snapshots`, the console's Volume page and `legion top`
  list them; restoring is the existing `rollback`, or a new Volume cloned
  from one (`legion volume clone VOLUME@SNAPSHOT NAME`), which needs no
  rollback of the original.
- *Backup targets*: a cluster-scoped `BackupTarget` kind. First a remote
  ZFS host over SSH (host, user, dataset, the key in a Secret, its host
  key pinned), then a directory on a node (the existing file format).
  S3-compatible storage later; Sylve has none, so it would go beyond it.
- *Backup schedule* on a Volume: `backup: { target, every, keep }`.
  Incremental `zfs send` from the last snapshot the target holds, whole
  the first time or when the base has gone; pruned on the target to
  `keep`. Each run is an Activity (bytes, time, outcome), as a
  replica's whole copy is now.
- *Restore* from a target: `legion volume restore --from TARGET VOLUME@TIME
  --node NODE`, through the same checks as a restore from a file.
- *Alerts*: a schedule that fails, or a backup older than twice its
  interval, raises an alert (`AlertReceiver`s), as a stale replica does.

**To settle first.**
- Snapshot names the migrator, the replicator and backups each rely on
  must stay distinct, and pruning must never take a snapshot another one
  needs as its incremental base.
- An update's rollback (`zfs rollback -r`) destroys later snapshots,
  scheduled ones too: say so, or roll back by clone and promote.
- Snapshots use the pool's space: count them against the Volume's quota
  or the namespace's, and say which.

**Done when** a Volume with both schedules keeps its snapshots and
backups pruned to `keep` across a manager failover and a node drain, a
backup restores to another node with the data as at that time, and the
lab covers it.

**Built** (22 November 2026), as proposed, settled in DESIGN.md §4.3 (Volume snapshot schedules, Volume backups):
- `snapshots: [{every, keep}]` on a Volume or a stateful claim, taken by the leader's snapshotter as `legion-auto-<every>-<time>`, pruned per schedule. Its status is in the Volume, so a new leader carries on. `snapshot-late` is raised.
- `legion-` names are Legion's: a person's may not start so, and of Legion's own only a schedule's are listed, rolled back to or deleted. `rollback` says which later snapshots it destroys and asks first. `legion volume clone VOLUME@SNAPSHOT NAME` copies a snapshot into a new Volume.
- `BackupTarget` (cluster-scoped): a ZFS host over SSH (key from a Secret, host key pinned, incremental after the first, each whole backup in a dataset of its own there) or a directory on the node (a whole stream file each).
- `backup: {target, every, keep}` runs each as an Activity, prunes the target and keeps only the next base on the node. `legion volume backups` lists, `restore --from` restores onto a node. `backup-late` is raised.
- Console: the Volume's Data tab shows its schedules, its backups and a restore, and copies a snapshot into a new Volume.
- Checked on the Ryzen: snapshots and directory backups pruned to `keep`; restore and clone hold the data as at their time.
- Lab test: `volumes_keep_scheduled_snapshots_and_backups_that_restore`, n3 as the SSH host.
- S3-compatible targets (24 November 2026): `s3: {endpoint, region, bucket, prefix, accessKeyId, secretKeySecret, virtualHosted}`, each backup a whole object, sent as a multipart upload; signed with Signature Version 4 (checked against AWS's own example) by the agent itself.
- Failover and drain in the lab (28 November 2026, 4cf38ea): the same test then stops n3, the leading manager, and both schedules go on from n2 under the new leader; the Volume is moved to n3 and n2, where it was, drained: the first backup from n3 is whole, the next what changed, both pruned to `keep`, and one restores on n1, a node that never held the data. A drain moves only a stateful service's Volumes (§4.3); a Volume of its own is moved with `legion volume move`, and a drain that would leave its task waiting on it is refused, as the first run found.
- Done.

## 2. Moving a Volume while it runs

**Checked, already built; nothing to do.** Sylve's staged migration
copies a jail or VM while it runs, then stops it for the last changes.
Legion moves Volumes the same way, on a drain and with `legion volume
move`: the full copy is sent while the task runs (`copying`), then the
task stops, the last increment goes (`finishing`), and the next task
starts on the new node (DESIGN.md, "Stateful migration";
`a_volume_moves_where_it_is_asked_to_be_with_its_task`).

Persistent ZFS `zvol` disks for bhyve VM pods (and their staged migration
on drain or `legion volume move`) were added later in [item 10](#10-persistent-zfs-volumes-for-bhyve-vm-pods).

## 3. Setting up pf for Legion

**Today.** The host's `/etc/pf.conf` must call Legion's anchors
(`nat-anchor`, `rdr-anchor` and `anchor "legion/*"`) and pass the
cluster's traffic, edited by hand before the daemon starts. `legion
doctor` checks it and changes nothing; until it is right the node takes
no new tasks (`ready, lacks pf.anchors`). It is the first thing a new
user trips on. Sylve writes the whole ruleset itself.

**Proposed.**
- `legion doctor --fix pf` (and an offer from `legion init` and `legion
  join`, asked first): adds the three anchor lines and the pass rules for
  WireGuard and Legion's interfaces to `/etc/pf.conf`, keeps a dated copy
  of the old file, checks the new one with `pfctl -nf` before loading it,
  enables pf (`sysrc pf_enable=YES`) and loads it. Run again, it changes
  nothing.
- When another tool owns `pf.conf` (Sylve's `# --- sylve:` sections,
  others by their markers), it changes nothing and prints the lines to add
  in that tool's own place for custom rules.
- The same for `legion local`'s anchors (`legion-local/*`).
- The port's `pkg-message` points to it.

**Done when** a fresh FreeBSD 15 host goes from `pkg install legion` to a
node that takes tasks without editing a file by hand, and a second run
changes nothing (lab).

**Built** (22 November 2026), as proposed, recorded in DESIGN.md §5.4:
- `legion doctor --fix pf` and `legion local doctor --fix pf`; `legion join` and `legion init` on the manager's host offer it.
- A file Sylve (or another tool) writes is refused with the lines to add. A default-block ruleset gets a warning, never a changed policy.
- The console's Diagnostics page shows each node's plan for review: the file as it would be, the copy kept, the way back, the command to run.
- Lab test `doctor_puts_pf_right_asks_first_and_changes_nothing_twice`.
- Left: the port's `pkg-message`, at its next update (it lives in the ports tree).

## 4. Console sign-in with host accounts and passkeys

**Today.** A user is a certificate (`legion user create`). The console
signs them in with a one-time code from `legion console login`, or
through an identity provider (OIDC, `legion console oidc -f`). Sylve
also signs in the host's own accounts (PAM) and passkeys.

**Proposed.**
- *Host accounts*: `legion console pam -f` turns on a `pam:` realm on
  the managers. A user signs in with their FreeBSD account and is named
  `pam:<user>`, their Unix groups `pam-group:<group>`, which RoleBindings
  name as they name OIDC users and groups. Sessions are the console's
  existing ones. Attempts are rate-limited per user and address and
  audited.
- Accounts differ from host to host: a PAM sign-in is checked on the
  manager that answers. Say so, or recommend a directory (LDAP, AD)
  behind PAM for clusters with several managers.
- *Passkeys* (WebAuthn): a signed-in user registers one or more; they
  then sign in with it alone, kept in the replicated store with their
  identity. Removing a user removes their passkeys.

**Done when** a FreeBSD account and a passkey each sign in to the
console with exactly the access their RoleBindings give, a wrong
password is refused and counted, and the lab covers both.

## 5. Ready-to-deploy applications

**Today.** `examples/` has a native FreeBSD base and recipes for
PostgreSQL, Redis, nginx (static site), Node.js and Python, built into
images by `legion local`. Sylve offers 117 apps from the daemonless
catalog (`catalog.daemonless.io`): FreeBSD OCI images on
`ghcr.io/daemonless/*` with compose-style manifests, among them Immich,
Paperless-ngx and Actual Budget.

**Proposed.**
- *Try the daemonless images under Legion first.* They are FreeBSD OCI
  images, which Legion already pulls and runs as jails. Check a sample
  (a service, a database and a multi-container stack) for what they
  assume: their init, `PUID`/`PGID`, `network_mode: host` (Legion pods
  have their own address), and the variables their manifests fill in.
- *If they run*, read their compose manifests as Legion stacks
  (`legion stack deploy`), filling the variables from flags or a file,
  rather than copying the catalog: fetch it when asked, as Sylve does.
  Check the catalog's and the images' licences before using or bundling
  anything.
- *An Apps page* in the console and `legion app list|show|deploy`:
  browse, fill in the variables (a Volume where a manifest asks for a ZFS
  dataset), deploy as a stack in a namespace.
- *If they do not run*, add recipes of our own for the most asked-for
  applications, starting from the native base.

**Done when** ten widely used applications deploy from a catalog with one
command or a few clicks, and the lab deploys and reaches three of them.

**Built** (22 November 2026), settled in DESIGN.md §4.3 (Ready-to-deploy apps):
- The daemonless images run under Legion as they are. The catalog (BSD-2-Clause) is read when asked, never bundled.
- `legion app list|show|deploy` and the console's Apps page (132 apps, opening on Import compose with the variables filled in).
- A manifest's variables are typed: storage is a Volume of the stack, a secret not set is made up and printed once, an empty default is left to the app.
- Podman's FreeBSD jail annotations become `security.allow`, and a stack's namespace allows what its containers ask (for `stack deploy`, `app deploy` and the console alike).
- Checked on the Ryzen with twelve apps deployed by `legion app deploy` and reached: PostgreSQL, Redis, Uptime Kuma, Homepage, Vaultwarden, Syncthing, Actual Budget, nginx, File Browser, Navidrome, Gitea, Mealie.
- Two Legion bugs found and fixed on the way: pods now have an `/etc/hosts` naming their containers (Homepage), and a manifest's quoted defaults are read as `.env` files read them (Navidrome).
- Lab test: `apps_of_the_catalog_deploy_and_answer` (Vaultwarden, PostgreSQL, Redis).
- Not honoured: `network_mode: host` (Actual Budget answers on its pod's address, not a node port).

## 6. Console polish

**Today.** Compared screen by screen with Sylve's console on
22 November 2026 (Sylve on weft, ours on the Ryzen): ours is stronger at
showing what a cluster does (Topology, the Overview's health, alerts,
rollouts, the command palette, YAML beside every form), Sylve's is the
more finished management UI. Fixed the same day: the namespace, an
object's tab, a list's filter and the Images tab now stay in the address
(`?ns=`, `?tab=`, `?filter=`) across a reload or a shared link; the
Overview says no tasks ran in a namespace instead of drawing empty CPU
and memory charts; sizes no longer break between number and unit; the
"Dock …" buttons say "Keep … open".

**Done** (22 November 2026):
- *One component kit*.
  - Every list is sorted, searched and paged the same way: `lib/table.svelte.ts` with SortTh, TableBar and Pager, on about 20 lists (alerts, audit, events, log search, long operations, tasks, Volumes, snapshots, images, builds, CA holders, virtual IPs, files).
  - Fixed per-node and per-setting tables are left as they are.
  - One button look with hover states, and one segmented control for chart ranges and Topology's toggles.
  - One Tabs component on Deploy, object pages and Images.
  - Figures in the text font, with monospace kept for addresses and names.
  - Card titles are headings.
- *The sidebar as a tree*: Observe, Applications, Create, Storage and images, Network, Configuration and access, then the Cluster's own.
- *Guided Deploy*:
  - tabs (Basic, Network, Environment, Storage, Resources) with Back and Next, and a mark on a tab filled in;
  - empty port fields instead of `0`;
  - the YAML beside it.
- *Dashboards*:
  - Status cards (lib/Tile.svelte) on the Overview (nodes, managers, workloads, CPU, memory, storage, network, each node's meters), on Volumes (pool health, capacity, last scrub, Volumes) and on a node's Host tab.
  - A range picker on every usage chart.
- *Plainer names*: "Volumes" and "Images".

**Left.**
- *Live pool I/O*: built. The agent reads ZFS's per-dataset counters (`kstat.zfs.<pool>.dataset`) as rates. They are charted (Pool I/O) and shown on the Overview's and Volumes' cards, with a history of 30 days.
- *A review before changing a host*: built with item 3 (Diagnostics).
- *Topology's service links*: built. They are named for what they show (its name, its port, how many are ready), and the ready count is no longer said twice (WCAG 2.5.3).

**Second round** (22 November 2026, "ours needs to be more user friendly and modern"; the Midnight Indigo kept, calmer, as chosen):
- *Colour*: softer navy surfaces; indigo for the main button, the current page and tab, the focus ring and meters; crimson only for the brand's mark and danger (the red rule along the top gone).
- *Type*: Inter in place of Plus Jakarta Sans, a size smaller; tabular figures only where numbers stand in columns (Inter's widen the hyphens in names).
- *Shell*: the namespace picker in the top bar; quieter side bar entries, the current one tinted indigo.
- *Lists*: headers in sentence case on a faint band, rounded tables, names in the text colour, images and other detail muted, an empty cell a dash; a Service's Ready count a pill in its state's colour (`Column.tone`); a cell of buttons stays a cell, so the row's rule runs straight.
- *Cards*: rounder; at most four status cards a row; the Overview's alerts inside its health card, not in a second one; an object's details in a card.
- *Charts*: CSV and PNG as quiet icon buttons, full strength on hover or focus.
- *Images*: a row's less used actions (Scan, Download, Push, Remove) behind a More menu (lib/RowMenu.svelte); names in the text font. Apps' Deploy buttons plain, not a wall of indigo.
- *Topology*: each link's two lines one text, its name starting with what it shows (axe's 2.5.3 rule; the route's and the published port's names did not hold their visible text).
- Checked through the dev server against the Ryzen, dark and light: axe's WCAG 2.2 AA rules pass on Overview, Services, a Service, Volumes, a node, Deploy, Apps, Alerts, Images (its menu open), Topology and Diagnostics.

**Done when** the lab's console tests and an axe-core pass hold after the
change, and the same screens, side by side with Sylve's, read as one
consistent product.

## 7. Console gaps found writing its documentation

Found on 29 November 2026, while the console's built-in documentation was
written from its code; twelve others were fixed that night (CHANGELOG,
Web console). These remain:

1. **The command palette** has no entries for Availability, Builder,
   Backup targets or Clusters, and some of its entries' details are in
   English only, not passed through `t()`.
2. **The Network page's reach matrix** is read once when the page opens
   and never again, unlike the rest of the console; Jobs are not in it.
3. **A CronJob's page** lists none of its runs and has no Events tab; its
   runs are found only by filtering Jobs on `legion.cronjob=NAME`.
4. **Bulk delete** of Volumes, Namespaces or Nodes asks for the count
   chosen to be typed, where an object's own page asks for its name: weaker
   for what cannot come back.
5. **Deleting a Namespace** deletes only its settings; what is in it stays
   (the console now says so). Whether it should take its contents too, as
   Kubernetes' does, is a design question to settle first.
6. **The smaller ones**: Availability's "Every namespace" link (`?ns=*`)
   likely does nothing; Topology's "All I can see" shows `default` for the
   cluster admin, its drag works only grouped by node, and a click opens a
   page rather than filling the side panel; Availability's "Saved." is
   never seen; a task's Files tab takes `edit` even to browse; a Node's
   notes are saved to `default`; a Volume's move under way shows nowhere on
   its page; a Route's page lacks its path, port and ACME state; Route and
   NetworkPolicy rows open an events panel that is always empty; the Data
   tab offers backup and restore for Volumes that are not ZFS; Images says
   "Pruned n unused layers/images" for layers; the admin's namespace picker
   and the user's roles are read once at sign-in; a witness cannot be
   removed from the console; the Builder opened for a Service can deploy a
   new one.

**Done when** each is fixed with a test, or settled as it is, and the
documentation says what the console does.

**Built** (30 November 2026): 1 to 4 and 6, each with its siblings and
tests (CHANGELOG, Web console). 5 settled on 30 November 2026 and built: a
Namespace holding anything is refused, or deleted with its contents when
asked (`--with-contents`, Delete with everything in it), Volumes last. Of 6, a task's Files tab keeps needing
`edit`: the files hold its mounted Secrets, which take `edit` to read.

## 8. Ingress upgrades: ACME DNS-01, HTTP/2 & gRPC backends, and retries

**Today.** Legion's built-in ingress terminates HTTP/1.1, HTTP/2 and TLS
on the front end and obtains ACME certificates via HTTP-01 challenges
only (`DESIGN.md` §5). Wildcard hosts (`*.example.com`) are refused,
backends are reached over HTTP/1.1 only (so gRPC backends and WebSocket
over HTTP/2 do not work), and a backend connection reset during a
rollout fails the request instead of retrying another ready task.

**Proposed.**
- *ACME DNS-01 challenges*: allow wildcard hosts (`*.example.com`) and
  private/non-public routes to obtain certificates via DNS-01, with
  built-in support for common providers (e.g. Cloudflare, RFC 2136) plus
  a pluggable exec/webhook solver configured via Secrets.
- *HTTP/2 & gRPC backends*: allow a Route backend to speak h2c or HTTP/2
  over TLS (preserving trailers for gRPC), and support RFC 8441
  WebSocket over HTTP/2.
- *Idempotent backend retries*: retry safe/idempotent requests (or
  explicitly configured routes) on another ready task when a backend
  refuses or resets a connection before sending response headers.

**To settle first.**
- How DNS-01 credentials and solver configuration live in the API (a
  cluster-scoped `DnsSolver` or per-Route ACME config referencing a
  Secret) and how propagation checks avoid stalling ACME renewals.
- How a Route declares an h2c/gRPC backend (`protocol: h2c` / `grpc`)
  without breaking existing HTTP/1.1 routes or older proxies on rolling
  upgrade.

**Done when** a wildcard Route obtains and renews a certificate via
DNS-01 against Pebble/mock DNS, a gRPC service answers end-to-end
through Legion's ingress, and an idempotent request survives a backend
task stopping mid-rollout (covered by unit and lab tests).

**Built** (5 December 2026), settled in DESIGN.md §5.8:
- *HTTP/2 & gRPC backends*: `RouteSpec.protocol` (`http1` default, `h2c` with alias `grpc`; omitted from JSON when default so older agents still decode it). The ingress agent routes `h2c` backends over pooled HTTP/2 cleartext connections, preserving `TE: trailers` and HTTP/2 trailers (`grpc-status`, `grpc-message`).
- *WebSocket over HTTP/2 (RFC 8441)*: ingress server advertises `SETTINGS_ENABLE_CONNECT_PROTOCOL`; `:protocol = websocket` is translated to an HTTP/1.1 `Upgrade: websocket` handshake (`101` → HTTP/2 `200`) for `http1` backends and forwarded as Extended CONNECT for `h2c` backends.
- *Idempotent backend retries*: `RouteSpec.retries` (`0..=5`; unset retries safe empty-body `GET`/`HEAD`/`OPTIONS` once on another ready task; `0` disables retries; `1..=5` also retries `PUT`/`DELETE` with bodies up to 64 KiB on pre-header connect/reset failures; never retries `POST`, upgrades, or received HTTP responses).
- *ACME DNS-01 challenges*: `tls.acme.dns` unlocks wildcard `*.` hosts and private routes via three built-in providers reading credentials from namespace Secrets — Cloudflare API v4 (with automatic parent-label zone discovery), RFC 2136 Dynamic DNS UPDATE over TCP with RFC 8945 TSIG (HMAC-SHA256/384/512), and a generic HTTPS JSON webhook — plus pure-Rust UDP DNS TXT propagation polling (`propagationTimeoutSeconds`, `propagationNameserver`), guaranteed TXT cleanup on both success and failure, and SSRF protection (`--acme-allow-private-dns` manager flag for private internal DNS servers/webhooks).
- *Tests*: `legion-api` route admission tests, `legion-agent` ingress tests (`h2c_and_grpc_trailers_pass_through`, `websocket_over_http2_to_http1_backend`, `websocket_over_http2_to_h2c_backend`, `retries_safe_and_idempotent_requests_on_dead_backend`), `legion-manager` unit tests (`acme_dns`), and end-to-end `legion-manager` ACME integration tests (`dns01_wildcard_and_apex_via_webhook_present_validate_and_cleanup`, `dns01_wildcard_via_cloudflare_auto_zone_and_cleanup`, `dns01_wildcard_via_rfc2136_tsig_and_udp_propagation`, `dns01_cleans_up_txt_records_when_validation_fails`).

## 9. ZFS-native database replication (`seedFromSnapshot`) and PITR verification

**Today.** Legion ships four native SPI v1 replication plugins
(`postgres`, `mysql`, `mariadb`, `redis`). Seeding a new or diverged
replica currently copies data over the database protocol (`pg_basebackup`,
MySQL `CLONE`, `mariadb-dump`, Redis diskless RDB), which is slow and
adds load to the primary on large datasets (`docs/REPLICATION.md` lists
`seedFromSnapshot` as not in v1). Archive and point-in-time restore
(`legion replication restore`) are implemented for `postgres`, `mysql`
and `mariadb`, but only `postgres` has been exercised live against a
`BackupTarget`.

**Proposed.**
- *`seedFromSnapshot` capability (SPI v1 extension)*: when a plugin
  declares `seedFromSnapshot: true`, Legion takes a coordinated ZFS
  snapshot of a healthy member's Volume (preferring a replica when
  available so the primary stays untouched), transfers it to the target
  member via `zfs send | recv` (reusing the Volume migrator's resumable
  transfer path), and calls `prepare` so the plugin fixes up identity,
  crash-recovers if needed, and catches up via WAL/binlog streaming.
- *End-to-end PITR verification*: live-test `archive` + `legion
  replication restore --to <time>` against a `BackupTarget` for `mysql`
  and `mariadb` as well as `postgres`, and add conformance coverage.
- *Console polish for all four plugins*: verify the Replication tab and
  Guided Deploy surface `postgres`, `mysql`, `mariadb` and `redis`
  cleanly (GTID / offset / semi-sync details, switchover and PITR
  restore).

**To settle first.**
- Whether snapshot coordination needs a pre/post hook in the plugin
  (e.g. `pg_backup_start`/`pg_backup_stop` or `FLUSH TABLES WITH READ
  LOCK`, or crash-consistent ZFS snapshot recovery) per engine.
- Snapshot retention and cleanup so seeding never holds back WAL/binlog
  pruning or breaks scheduled Volume snapshots/backups.

**Done when** a multi-gigabyte `postgres`, `mysql` or `mariadb` replica
seeds from a ZFS snapshot across nodes without streaming a full dump
from the primary, catches up cleanly to `healthy`, and live PITR restore
passes for `postgres`, `mysql` and `mariadb`.

**Built** (5 December 2026), settled in `DESIGN.md` §6.9 and `docs/REPLICATION.md`:
- *`seedFromSnapshot` capability (SPI v1 extension)*: added `replication.seedFromSnapshot` (`Option<bool>`), `TaskReplication.seeded` / SPI request `seeded`, `ReplicationStatus.describe`, `ServiceStatus.seeding` (`SeedStatus` / `SeedPhase`), and resumable ZFS snapshot transfer sessions (`SeedSend` / `SeedReceive`) in `legion-proto`, `legion-api`, `legion-agent`, and `legion-manager`.
- *Leader-side ZFS seeder (`crates/legion-manager/src/seed.rs`)*: prefers a healthy streaming replica as donor (falling back to the primary), takes a temporary `@legion-seed-<vol>` ZFS snapshot, streams it over resumable `zfs send | recv`, removes temporary snapshots on both nodes, registers the target Volume, holds back empty claim Volumes/Tasks until seeded, passes `seeded: true` to `prepare`, prunes `status.seeding` once healthy, and automatically falls back (`SeedPhase::Fallback`) to native cloning after 3 failures or when ZFS is unavailable.
- *Plugin support (`postgres`, `mysql`, `mariadb`)*: all three advertise `seedFromSnapshot: true` and handle `seeded: true` idempotently — PostgreSQL clears `postmaster.pid`, `recovery.signal`, donor `pg_replslot/*` and `legion_wal/*` and recovers as a standby; MySQL removes donor `auto.cnf` and stale runtime/relay/spool files, runs ephemeral InnoDB recovery + `RESET REPLICA ALL` and stamps `legion-seeded-for`; MariaDB clears stale runtime/relay/spool files, runs ephemeral InnoDB recovery + `RESET SLAVE ALL`, advances `gtid_slave_pos = @@global.gtid_current_pos`, and stamps `legion-seeded-for`. (`redis` keeps `seedFromSnapshot: false` and uses PSYNC2 / diskless RDB.)
- *PITR audit & fix (`mysql`, `mariadb`, `postgres`)*: fixed MariaDB `restore` under `gtid_strict_mode = ON` with UTC timezone normalization (`TZ=UTC`, `--no-defaults`, `SET SESSION time_zone = '+00:00'`) and an O(1)-memory streaming GTID filter that skips transactions already covered by `@@global.gtid_current_pos`, and hardened MySQL `restore` stale-file cleanup.
- *CLI & Console polish*: `legion replication status` displays engine `[database]` and live `seeding:` progress; `ServiceReplication.svelte` surfaces engine badges, capability tags, live ZFS snapshot seeding banners, engine-aware lag units (`tx` vs `bytes`), and engine `detail` chips; updated built-in console docs (`replication.md`) for all four plugins.
- *Tests*: unit coverage across `legion-api`, `legion-agent` (`seed_snapshot_transfers_resumes_strips_temp_snap_and_refuses_overwrite`), `legion-manager` (`seed` + `plan_tests` seeding/fallback/hold), `legion-pg`, `legion-mysql`, `legion-mariadb` (including GTID-filtered PITR replay and seeded recovery), `legion-redis`, `legion` CLI, and `legion-console` web (`vitest`, `svelte-check`, `messages --check`), verified on Windows and FreeBSD (`ryzenbsd`).

## 10. Persistent ZFS Volumes for bhyve VM pods

**Today.** Legion runs bhyve VM pods on the pod network (`DESIGN.md`
§6.8), but VM tasks cannot attach Legion Volumes (`TODO.MD` §2). As a
result, VM workloads have no persistent storage managed by Legion and
cannot use scheduled snapshots, off-cluster backups, Volume replicas or
staged migration on drain.

**Proposed.**
- *ZFS zvol Volumes for VMs*: allow a `Volume` (and stateful claim) to
  back a bhyve VM disk as a ZFS `zvol` attached via `virtio-blk` (or
  `nvme`), alongside existing filesystem datasets for jail pods.
- *Snapshots, backups and staged migration*: wire zvol-backed Volumes
  through Legion's existing snapshot schedules, `BackupTarget` backups,
  Volume replicas and `legion volume move` / `legion node drain` flows.
- *Cloud-init / seed ISO support*: optional read-only seed volume from a
  ConfigMap/Secret so Linux and FreeBSD guest VMs boot configured on the
  pod's network without baking credentials into disk images.

**To settle first.**
- API representation (`volumeMode: block` vs filesystem, zvol `volblocksize`
  and sparse provisioning) and admission rules preventing a jail pod
  from mounting a block Volume or vice versa unless explicitly intended.
- Clean guest shutdown (`ACPI` poweroff within `stopGracePeriod`) before
  final incremental `zfs send` during staged migration.

**Done when** a stateful bhyve VM pod boots with a persistent zvol
Volume, survives a restart and a node drain/migration to another host
with its data intact, and takes scheduled snapshots and backups that
restore cleanly (lab).

**Built** (5 December 2026), settled in `DESIGN.md` §6.8:
- *API & admission (protocol 5)*: added `VolumeMode` (`filesystem` default | `block`), `sparse: bool`, and `volblocksize: Option<Bytes>` (`512B..=128Ki` power of 2, `size` required and multiple of `volblocksize`) on `VolumeSpec` and stateful `ClaimSource`; added `vm.disks` (up to 26 `virtio-blk` or `nvme` disks with `readOnly` and `serial`) and `vm.cloudInit` (`userData` / `userDataSecret` / `userDataConfig`, `sshAuthorizedKeys`, `metaData`) in `legion-api` and `legion-runtime`. Admission enforces VM↔`block`/ZFS and jail↔`filesystem` both per-object and cross-object in `legion-manager`, refuses shrinking block Volumes, and gates VM disks/cloud-init tasks to agents speaking protocol `>= 5`.
- *ZFS zvols & bhyve lifecycle*: updated `legion-sys` (`zfs_list`/`zfs_space` with `-t filesystem,volume`, `zfs_create_zvol`, `makefs_iso`, and `FakeSys` zvol/ISO support), `legion-agent` (`volumes::zfs`, `volumes::mount` skip on zvols, `keep_quota` grow-only `volsize`, `backups.rs` `-t filesystem,volume` + restored zvol metadata), `legion-manager` (stateful claim creation/no-shrink, clone & backup restore preserving `volumeMode`/`sparse`/`volblocksize`), and `legion-jail` (`vm.rs` PCI slots `5..=30` + `VM_SEED_ISO`, process-group `setpgid` + forced `bhyve` kill/destroy on stop grace expiry and partition fencing so `/dev/zvol/<ds>` closes before final incremental `zfs send` or failover).
- *Cloud-init NoCloud seed ISO*: `files::stage_vm_seed` builds `cidata` (`meta-data`, `user-data`, `network-config`) via `makefs` inside a private `0700` tmpfs at `<files dir>/<task uid>/vm-seed` so `Secret` contents never touch ZFS disk, attached at `-s 4,ahci-cd,<seed.iso>` for both `uefi` and `freebsd` boots.
- *CLI & Web Console*: added `MODE` (`filesystem`, `block`, `block (thin)`) to `legion get volume`; updated Volumes table, Create Volume dialog (`volumeMode`, required `size`, `sparse`, `volblocksize`), Volume detail columns, VM Service/Task details (attached disks & cloud-init summary, hiding jail-only `Files` tab), and built-in console docs (`storage/volumes.md`).
- *Tests*: unit coverage across `legion-api`, `legion-runtime`, `legion-sys`, `legion-jail`, `legion-agent`, `legion-manager`, `legion` CLI, and `legion-console`, plus isolated live FreeBSD ZFS zvol + `makefs` verification on `ryzenbsd`.

## 11. Built-in GitOps reconciliation (`GitRepo`)

**Today.** Workloads are applied imperatively via `legion apply`,
`legion stack deploy` or CI pipelines holding a client certificate. There
is no built-in reconciler watching a Git repository for declarative
cluster state (what ArgoCD, Flux and OpenShift GitOps provide on
Kubernetes).

**Proposed.**
- *`GitRepo` resource* (namespace- or cluster-scoped): declares `url`,
  `ref` (branch/tag/commit), `path`, `interval`, optional `authSecret`
  (SSH deploy key or HTTPS token), `prune: bool` and optional webhook
  trigger secret.
- *Leader-side reconciler*: clones/fetches shallowly, validates and runs
  the existing server-side `diff` + `apply` engine, tracks owned objects
  for safe pruning, and records sync status, resolved commit SHA, drift
  diff and last error on `status`.
- *CLI & Console*: `legion gitops sync|status|diff` and a GitOps view in
  the web console and `legion top` showing synced/drifted state and
  one-click manual sync.

**To settle first.**
- Namespace RBAC boundaries: a namespace-scoped `GitRepo` must never
  create or prune cluster-scoped kinds or objects in other namespaces.
- Pure-Rust git fetch vs shelling out to `git`, and handling secret
  material (e.g. pairing with item 15's `age`-encrypted secrets).

**Done when** pushing a commit to a Git repository reconciles Services,
Configs and Routes automatically on the lab cluster, manual out-of-band
edits show as drifted and self-heal on sync, and deleting a manifest
prunes the object cleanly when `prune: true`.

**Built** (5 December 2026), settled in `DESIGN.md` §3.3:
- *API, admission, events & alerts (`crates/legion-api`)*: added namespaced `Kind::GitRepo` (`git_repo.rs`) with `GitRepoSpec` (`url`, `ref`, `path`, `intervalSeconds`, `authSecret`, `hostKey`, `webhookSecret`, `prune`, `suspend`, `syncRequestedAt`), `GitRepoStatus` (`phase`, `commit`, `lastSyncMs`, `managed`, `diff`, `history`, `message`), strict URL/path/pinned-`hostKey` admission, `Kind::GitRepo` events (`event.rs`), and `AlertKind::GitRepoSyncFailed` (`alert.rs`).
- *Leader-side reconciler & webhooks (`crates/legion-manager`)*: added `gitops.rs` (`CliGitFetcher` with `ls-remote` fast path, shallow clone + dumb-HTTP/commit-SHA fallback, `GIT_ASKPASS` and pinned-`known_hosts` SSH auth, symlink confinement, 200-file / 4 MiB manifest cap), strict namespace and allowed-kind containment, cross-repo ownership guard (`legion.gitops`), in-memory drift detection & self-healing, `Secret` redaction from `status.diff`, safe reverse-order pruning, audit trail, namespace-delete ordering (`GitRepo` first), manual sync (`actions::sync_git_repo`, `POST /api/gitrepo-sync`), and verified push webhooks (`POST /api/gitops/webhook/{namespace}/{name}` supporting GitHub `X-Hub-Signature-256`, Gitea `X-Gitea-Signature`, and GitLab `X-Gitlab-Token`).
- *CLI, `legion top` TUI & Web Console*: added `legion get gitrepo` (`gr`), `legion gitrepo sync [--wait]|suspend|resume|status [--diff]`, `legion top` Workloads integration (`s` sync, `u` suspend/resume, `e` events), and Web Console `GitRepo` views (`GitRepoStatus.svelte` managed inventory, unified diff, sync history, `Sync now` / `Suspend` / `Resume` actions, starter YAML snippet, Command Palette, and built-in Codex doc `apps/git-repos.md`).
- *Tests*: unit and integration coverage across `legion-api`, `legion-manager` (webhook HMAC/token verification, `/api/gitrepo-sync` and `/api/gitops/webhook` RBAC & signatures in `tests/console.rs`, namespace/kind containment, drift heal, pruning, ownership conflict, and live `CliGitFetcher` HTTP bare-repo sync/update/prune), `legion` CLI/TUI (`tests/cli.rs` + `top::tests`), `legion-console` web (`vitest` 79/79, `svelte-check`, `messages --check`), and live FreeBSD 15.1 lab qualification (`tests/gitops.rs::a_git_repo_reconciles_heals_drift_and_prunes` + workspace `clippy` on `lab1`, 0 leftovers / 0 foreign).

## 12. Weighted/canary `Route`s, path rewrites and rate limiting

**Today.** `RouteSpec` routes a host and path prefix to a single
`service` (`crates/legion-api/src/route.rs`). Canary traffic splitting,
blue-green cutovers, prefix stripping, custom response headers and
per-route rate limiting are not supported.

**Proposed.**
- *Weighted backends*: allow `backends: [{ service, port, weight }]`
  alongside the existing single `service` shorthand (keeping full
  backward compatibility), plus optional header/cookie match rules for
  targeted canary testing.
- *Path rewrites & headers*: `stripPrefix: bool` or `rewritePath`, plus
  basic CORS and security response headers.
- *Rate limiting*: per-client-IP or per-route token-bucket limits
  enforced in the agent ingress proxy (`429 Too Many Requests` with
  `Retry-After`).
- *Console*: extend the Guided Route form and Route detail page with
  weight sliders and one-click promote/abort for canary splits.

**To settle first.**
- Protocol-version gating and backward-compatible serialization so older
  agents safely reject or ignore weighted routes during upgrades.
- Whether weighted split state lives solely on `Route` or also integrates
  with automated progressive rollout steps on `Service`.

**Done when** a weighted `Route` splits live HTTP/HTTPS traffic across two
Services within expected ratios, `stripPrefix` rewrites backend paths
correctly, rate-limited clients receive `429`, and the lab covers it.

**Built** (6 December 2026), settled in DESIGN.md §5.8 (protocol 6):
- *API & rolling-upgrade gating*: extended `RouteSpec` (`crates/legion-api/src/route.rs`) with `backends: [{ service, port, weight }]` (mutually exclusive with single `service`, up to 16 entries), `matches: [{ headers, cookies, service, port }]`, `stripPrefix` / `rewritePath` (mutually exclusive, preserving query strings), `headers: { responseSet, responseRemove }`, `cors`, and `rateLimit: { requestsPerSecond, burst, by: clientIp | route }`. Bumped `protocol::SPEAKS` to `6`; classic routes omit all new fields on the wire and `Dispatcher::routes` filters out v6 routes for agents speaking `< 6` with a warning log.
- *Ingress proxy*: added `crates/legion-agent/src/ingress_controls.rs` and wired into `crates/legion-agent/src/ingress.rs`: GCD-reduced smooth weighted round-robin (`WeightedPicker`), header/cookie AND-match overrides, bounded per-client-IP / per-route token-bucket `RateLimiter` (`429 Too Many Requests` + `Retry-After`, ACME HTTP-01 exempted), direct `204` CORS preflight handling, path rewriting across HTTP/1.1, `h2c`/gRPC, and WebSocket/RFC 8441 upgrades, and response header mutation on proxied and `429` responses.
- *CLI, Topology, `legion top` & Web Console*: `legion list route` shows `BACKENDS` and `CONTROLS`; `legion topology` and `legion top` surface weighted splits, match rules, rewrites, rate limits, CORS, and headers; the Web Console updates `RouteForm.svelte`, `columns.ts`, `ports.ts`, `TopologyInspector.svelte`, and Topology edges, and adds `RouteTraffic.svelte` on the Route detail page with live weight sliders, `90/10` / `50/50` / `10/90` presets, and one-click Promote / Abort canary actions, plus updated built-in docs (`routes.md`).
- *Tests*: unit and integration coverage across `legion-api`, `legion-manager` (`protocol_6_routes_are_filtered_for_older_agents`), `legion-agent` (SWRR, rate limiter, and 4 end-to-end async HTTP ingress tests), `legion` CLI/topology/`legion top`, `legion-console` web (`vitest` 82/82, `svelte-check`, `messages --check`), and live FreeBSD 15.1 lab qualification (`tests/route_controls.rs::weighted_routes_rewrites_headers_cors_and_rate_limits_work_live` passed in 116s + workspace `clippy` on `lab1`, 0 leftovers / 0 foreign).

## 13. Built-in cluster OCI registry

**Today.** `Build` objects build OCI images on builder nodes (`legion
local`), but sharing built images across cluster nodes still requires
pushing to an external container registry.

**Proposed.**
- *Optional internal OCI Distribution v2 registry*: enabled via manager/cluster
  configuration, backed by a replicated ZFS Volume or an S3 `BackupTarget`,
  authenticated automatically with the cluster CA and namespace RBAC.
- *Zero-config integration*: `Build` can push directly to the cluster
  registry (`local://<ns>/<name>:<tag>`), `Service` pulls from it without
  manual `imagePullSecrets`, and garbage collection prunes unreferenced
  manifests/blobs.

**To settle first.**
- Storage layout and HA story (single active registry pod with replicated
  ZFS Volume vs stateless registry replicas backed by S3 `BackupTarget`).
- How registry TLS trusts the cluster CA across both internal nodes and
  optional external `legion build --push` clients.

**Done when** a `Build` produces an image, pushes it to the built-in
registry and rolls out a multi-node `Service` from it with zero external
registry dependency on the lab cluster.

**Built** (6 December 2026), settled in DESIGN.md §6.10 (protocol 7):
- *Manager-hosted HTTPS OCI Distribution v2 registry*: enabled on any manager via `--registry-listen <addr>` (optional `--registry-advertise`, `--registry-dir` for local/ZFS directory storage or `--registry-s3-target <BackupTarget>` for multi-manager stateless HA over S3 with AWS SigV4, `--registry-cert`/`--registry-key`, `--registry-gc-interval`), serving `/v2/` tags, manifests, OCI 1.1 referrers (`?artifactType=` with `OCI-Filters-Applied`), chunked/monolithic/cross-repo-mounted blob uploads, range downloads, and RBAC-filtered `/v2/_catalog`, with Prometheus metrics (`legion_registry_*`).
- *Cluster CA mTLS, stateless tokens & namespace RBAC*: auto-issues a server certificate signed by the cluster CA (`Ca::issue_server`) with SANs for listen/advertise/VIP addresses; verifies cluster mTLS certificates (`admin`/`manager` full access, `worker` pull-only, `user` live `RoleBinding` `view`=pull / `edit`/`admin`=push+delete) alongside stateless HMAC-SHA256 Bearer/Basic tokens (`legion-system` `registry-token-key`) for in-cluster `Build` pushes and external OCI clients. Cross-namespace `local://` references are enforced at `Objects.Apply` time, and protocol 7 gates `local://` pods and builds during rolling upgrades.
- *Zero-config `local://` integration & GC*: `local://<ns>/<name>[:<tag>|@sha256:...]` is discovered automatically by agents via heartbeat (`ClusterRegistryEndpoint`) and resolved without `pushSecret` or `imagePullSecrets` across `Build`, `Service`, `Job`, `CronJob`, and `legion local` (`--ca-cert`, `--cluster-registry`). Mark-and-sweep GC (`legion registry gc [--dry-run] [--grace <dur>]`) protects live tags, OCI 1.1 referrers, and referenced `Service`/`Task`/`Job`/`CronJob`/`Build` digests before reclaiming unreferenced manifests, blobs, and stale uploads.
- *CLI, `legion top` & Web Console*: `legion registry status|list|delete|gc|token|login` (updates standard OCI authfile + exports cluster CA PEM); `legion top` header shows enabled registry address, repo count, and usage; Web Console adds `/api/registry*` gateway endpoints, the **Images → Cluster Registry** tab (status cards, searchable/sortable table, Copy `local://`, Deploy, Delete, Mint CLI/Docker token, GC dry-run/run), a one-click `Use cluster registry (local://)` target in Build Image, and updated built-in docs (`images.md`, `builds.md`).
- *Tests*: unit and integration coverage across `legion-pki`, `legion-api`, `legion-image`, `legion-manager` (`fs_storage_round_trip`, `s3_storage_round_trip_against_mock_s3`, `tokens_round_trip_and_reject_tampering`, `controller::plan::tests::cluster_registry_image_requires_protocol_7`, and end-to-end `tests/registry.rs::oci_push_pull_rbac_mount_referrers_gc_and_gateway` over real HTTPS), `legion` (`top::tests::summary_shows_enabled_cluster_registry`), `legion-console` web (`vitest` 82/82, `svelte-check`, `messages --check`), FreeBSD workspace `clippy --workspace --all-targets -- -D warnings`, and live multi-node FreeBSD 15.1 lab qualification (`tests/registry.rs::cluster_registry_builds_pulls_rolls_out_and_gcs_without_secrets` passed in 185s on `lab1`–`lab3`, `15.1-RELEASE-p7`, 0 leftovers / 0 foreign).

## 14. Workload identities (auto-rotated pod certificates and tokens)

**Today.** `RoleBinding` binds human users (`cert` or `oidc:`) and OIDC
groups only (`crates/legion-api/src/rbac.rs`). Pods have no native
cluster-issued identity for authenticating to the Legion API, external
OIDC verifiers or peer services over mTLS.

**Proposed.**
- *Short-lived workload certificates*: opt-in (or default) X.509 client/server
  certificates per Service signed by the cluster CA with a
  `spiffe://<cluster>/ns/<ns>/svc/<svc>` URI SAN, written into the pod's
  private `tmpfs` and auto-rotated by the agent before expiry.
- *RBAC integration*: allow `RoleBinding` to name `service:<ns>/<svc>`
  (scoped to its namespace or explicitly granted) so automation/CI pods
  call the Legion API without static user certificates.

**To settle first.**
- Certificate TTL, rotation margin and atomic symlink swap inside the
  jail's `tmpfs` mount so running apps can reload cleanly.
- Whether to also expose an OIDC discovery document / JWT issuer for
  cloud workload identity federation.

**Done when** a pod reads its auto-rotated certificate from `tmpfs`,
authenticates to another Service with verified mTLS and accesses only the
Legion API endpoints its `RoleBinding` allows, surviving a rotation
without restart (lab).

**Built** (6 December 2026), settled in DESIGN.md §6.11 (protocol 8):
- *Opt-in SPIFFE X.509 certificates & PKI*: added `PodSpec.identity` (`enabled`, `mountPath` default `/var/run/legion/identity`, `ttl` `1m`..=`24h` default `1h`, `token`, `audiences`), `Role::Workload`, `Ca::sign_workload`, and `uri_sans_der`/`uri_sans` in `legion-pki`. Certificates carry `CN=<kind>:<ns>/<owner>`, `O=workload`, a `spiffe://<trust-domain>/ns/<ns>/<svc|job|cronjob>/<owner>` URI SAN (`--trust-domain`, default `legion.local`), and service DNS SANs (`<svc>`, `<svc>.<ns>`, `<svc>.<ns>.legion`, plus ordinal for stateful tasks) — never `SERVER_NAME = "legion"`. Bumped `protocol::SPEAKS` to `8` and gated `pod.identity` scheduling on protocol-8 agents in `controller/plan.rs`.
- *Leader issuance, live RBAC, registry auth & OIDC JWKS*: added `Dispatcher.IssueWorkloadIdentity` RPC (`crates/legion-manager/src/workload_identity.rs`) verifying mTLS worker node ownership, task UID, non-terminal state, and `identity.enabled` before signing the CSR on the leader. Extended `RoleBinding.spec.user` with `service:<ns>/<svc>`, `job:<ns>/<job>`, and `cronjob:<ns>/<cj>`: zero Legion API and built-in cluster registry (`§6.10`) access by default, live grant/revocation via namespace `RoleBinding`s, and hard denial on cluster-scoped RPCs, `Dispatcher`, `Raft`, and `ConsoleCode`. Optional ES256 OIDC JWTs are signed by a cluster P-256 key (`legion-system` `workload-oidc-key`) and published unauthenticated at `GET /.well-known/openid-configuration` and `GET /.well-known/jwks.json` on the HTTPS console gateway.
- *Agent private `tmpfs`, atomic `..data` swap & auto-rotation*: `crates/legion-agent/src/identity.rs` generates private keys locally in the pod's `0700` `tmpfs` (never touching ZFS disk), nullfs-mounts the directory read-only into every init and app container, injects default `LEGION_IDENTITY_DIR`/`LEGION_IDENTITY`/`LEGION_SPIFFE_ID`/`LEGION_SERVER` env vars, swaps `..data` atomically on every renewal (`cert.pem`, `key.pem`, `ca.pem`, `bundle.pem`, `spiffe-id`, optional `token`), rotates at 2/3 TTL and on cluster CA rotation with exponential retry (`5s`..=`30s`) without restarting containers, and recovers generation/expiry across agent restarts (`adopt`).
- *CLI & Web Console*: added `--trust-domain` on `legion daemon`, workload identity options (checkbox, TTL, OIDC JWT toggle) in Guided Deploy, Workload identity details (mount path, TTL, OIDC JWT badge, `RoleBinding` user) on Service/Job/CronJob/Task pages, and built-in docs (`config/workload-identity.md` and `config/access.md`).
- *Tests*: unit and integration coverage across `legion-pki`, `legion-api`, `legion-agent` (`atomic_swap_rotates_cleanly_and_inspect_recovers_state`, 91/91), `legion-manager` (308/308 + end-to-end `tests/workload_identity.rs::workload_identity_issuance_rbac_registry_and_oidc_jwks`), `legion-console` web (`vitest`, `svelte-check`, `messages --check`), FreeBSD workspace `clippy --workspace --all-targets -- -D warnings`, and live multi-node FreeBSD 15.1 lab qualification (`tests/workload_identity.rs::workload_identities_mount_mtls_rbac_oidc_and_auto_rotate_without_restart` passed in 181s on `lab1`–`lab3`, `15.1-RELEASE-p7`, 0 leftovers / 0 foreign).

## 15. Auto-rollout on `Config`/`Secret` change and external secrets

**Today.** Updating a `Config` or `Secret` writes the new version to the
store, but running Services referencing it keep their old staged files or
environment variables until manually restarted or updated. Secrets are
also static YAML objects with no external secret-store sync.

**Proposed.**
- *Automatic rollout on change*: include a content digest of referenced
  `Config` and `Secret` objects in the controller's pod-change check (opt-in
  or default on `Service.spec.update.rollOnDataChange`) so updating a
  `Config` or `Secret` triggers a normal rolling update automatically.
- *External secret sync*: optional `Secret.spec.external` (or sync
  source) pulling values from Vault, AWS/S3 Secrets or decrypting `age`
  ciphertexts in GitOps repositories on the leader without storing
  plaintext in Git.

**To settle first.**
- Default behavior on existing clusters (`rollOnDataChange` opt-in vs
  default, ensuring cluster upgrades never spuriously roll all Services).
- Refresh interval, failure retention (keep last good secret value when
  an external provider is unreachable) and audit redaction.

**Done when** editing a `Config` or `Secret` rolls its consuming Service
through the normal update strategy without manual restarts, and an
external/encrypted secret materializes cleanly on pod `tmpfs`.

**Built** (6 December 2026), settled in DESIGN.md §6.12 (no agent protocol bump):
- *Opt-in auto-rollout on `Config`/`Secret` change*: added `Service.spec.update.rollOnDataChange: bool` (default `false` so upgrades never spuriously roll existing Services) and `ServiceStatus.dataDigest`. The controller hashes all runtime `Config` and `Secret` refs from `PodSpec::container_data_refs()` (file mounts, `env.secret`/`config`, `vm.cloudInit.userData{Secret,Config}`, excluding `imagePullSecrets`) with deterministic length-prefixed SHA-256 (`data:sha256:...`), stamps `legion.data-digest` on tasks when `rollOnDataChange` is enabled, and drives normal rolling updates (`parallelism`, `order`, `delay`, `monitor`, `snapshot`) on change. Data-only updates safely pause on `FailureAction::Rollback` instead of looping endlessly against the live store.
- *External & `age`-encrypted `Secret`s*: added optional `Secret.spec.external` (`refreshInterval`, `vault`, `aws`, `s3`, `age`) and `SecretStatus.external` (`state`, `lastSync`, `lastAttempt`, `observedDigest`, `providerVersion`, `error`, `consecutiveFailures`, `syncRequestedAt`). Leader-side reconciler (`crates/legion-manager/src/external_secrets.rs`) supports HashiCorp Vault / OpenBao (KV v2 & v1, namespaces, custom CA), AWS Secrets Manager (SigV4 `GetSecretValue`, `SecretString` & `SecretBinary`), S3-compatible objects (via cluster `BackupTarget` with `BackupTarget` read RBAC enforcement on `Objects::apply` or inline namespace config), and `age` v1 decryption (ASCII-armored or base64 binary via same-namespace `keySecret`). Preserves the last good plaintext on provider outage, applies exponential backoff, preserves synced `data`/status/markers across declarative re-applies (`keep_markers`), and raises/clears `AlertKind::ExternalSecretSyncFailed` (`external-secret-sync-failed`) with zero secret plaintext in logs, alerts, or API diffs.
- *CLI & Web Console*: added `legion secret sync <name> [--wait] [--timeout]`, `legion secret age-keygen [-o]`, `legion secret encrypt -r <pub> [--text|--file] [--name -n --key-secret]`, and `SOURCE`/`STATE`/`LAST SYNC` columns on `legion list secret`. Web Console adds `POST /api/secret-sync`, a `Sync now` action button on external `Secret` pages, `rollOnDataChange` in Guided Deploy, `Roll on data change`/`Data digest` on Service details, external-sync status on Secret details, and built-in docs (`apps/services.md`, `config/secrets.md`, `observe/alerts.md`).
- *Tests*: `legion-api` (169/169), `legion-manager` unit + planner tests (316/316) and end-to-end `tests/external_secrets.rs` (Vault KV v2/v1, AWS SigV4, S3 inline & `BackupTarget`, `age` decryption/rotation, `keep_markers`, RBAC denial, failure retention + alert raise/clear, `rollOnDataChange` true vs false), `legion-console` web (`messages`, `vitest`, `svelte-check`, `build`), FreeBSD workspace `clippy --workspace --all-targets -- -D warnings`, and live FreeBSD 15.1 lab qualification (`tests/data_rollout_external_secrets.rs::auto_rollout_age_and_vault_external_secrets_work_live` passed in 68s on `lab1`, `15.1-RELEASE-p7`, 0 leftovers / 0 foreign).

## 16. Request-based autoscaling and scale-to-zero

**Today.** Built-in autoscaling (`Service.spec.scale`) evaluates `rctl`
CPU and memory utilization only. Services cannot scale on HTTP traffic or
scale down to zero replicas when idle.

**Proposed.**
- *Ingress metrics in the autoscaler*: aggregate per-Service RPS,
  in-flight request count and p95 latency from the agents' built-in
  `Route` proxy into the leader's autoscaler targets.
- *Scale-to-zero (`minReplicas: 0`)*: when a Service scales to 0, the
  `Route` proxy holds incoming HTTP requests briefly, asks the leader to
  wake 1 replica (ZFS-cloned FreeBSD jails start in tens of milliseconds),
  and forwards once ready.

**To settle first.**
- Wake-up coordination path (agent → leader fast path vs heartbeat lag)
  and request queue timeout / concurrency cap while cold-starting.
- Interaction with `maxUnavailable`, health probes and stateful Services
  (scale-to-zero restricted to stateless Services).

**Done when** a load spike against a `Route` scales replicas up on RPS
even at low CPU, idle traffic scales the Service to 0, and the next HTTP
request wakes a replica and succeeds transparently on the lab.

**Built** (6 December 2026), settled in DESIGN.md §6.13 (protocol 9):
- *API & protocol 9*: bumped agent protocol `SPEAKS = 9` (`OLDEST = 1`). Extended `Service.spec.scale` (`Autoscale`) with optional `rps`, `concurrency`, `p95Latency`, `idleTimeout` (default `300s`), `wakeTimeout` (default `30s`), and `maxWakeQueue` (default `64`), allowing `min: 0` on stateless `Mode::Replicated` Services (rejected on `global`/`stateful` or with `maxUnavailable: 0`). Extended `AutoscaleStatus` (`rps`, `inFlight`, `p95LatencyMs`, `scaledToZero`) and `ServiceEndpoints.scaleToZero` (`ScaleToZeroEndpoint`), added 17-bucket millisecond latency histograms (`LATENCY_BUCKETS_MS`, `ServiceIngressMetrics`), and added `HeartbeatRequest.ingress_json` plus `Dispatcher.WakeService` RPC in `legion-proto`.
- *Leader aggregation, autoscaling & boot protection*: `Usage` aggregates per-agent 5s-windowed RPS, in-flight concurrency, and merged p95 latency histograms (evicting stale entries and exposing `legion_service_http_rps`, `legion_service_http_in_flight`, `legion_service_http_p95_latency_ms`, and `legion_service_scaled_to_zero` on `/metrics`). The autoscaler (`controller/plan/autoscale.rs`) takes the maximum desired replica count across configured CPU, memory, RPS, concurrency, and p95 latency targets, scales stateless Services with `min: 0` down to 0 after `idleTimeout` of zero traffic while holding `last_traffic` fresh during initial/cold-start `Preparing`/`Starting` image pulls and boot, and wakes `0 -> 1` immediately upon `Dispatcher.WakeService` without flapping (`scaledToZero: false` while waking).
- *Agent ingress metrics & wake proxy*: `IngressMetrics` tracks per-Service sliding-window RPS (instant-ramp span), RAII in-flight gauges, and latency histograms (resetting the latency timer post-wake so container cold-start does not spike p95). `WakeCoordinator` bounds per-Service waiting requests (`maxWakeQueue`, returning `503 Service Unavailable` + `Retry-After: 1` when full and `504 Gateway Timeout` on `wakeTimeout`), coalesces `Dispatcher.WakeService` calls per Service with leader-failover retry, and retries transient post-wake `ConnectionRefused` up to `wake_deadline` before forwarding transparently.
- *CLI & Web Console*: `legion list service` prints `0/0 (idle)` when scaled to zero; Web Console displays `idle` state, `0/0 (idle)` Ready, `Autoscale` and `Traffic` detail fields, HTTP traffic autoscaling inputs (`min: 0+`, `rps`, `concurrency`, `p95Latency`, `idleTimeout`) in Guided Deploy, and updated `apps/services.md` docs.
- *Tests*: `legion-api` (171/171), `legion-manager` unit + planner (319/319) and `tests/request_autoscaling.rs` (1/1), `legion-agent` unit + proxy (96/96), `legion-console` web (`messages`, `vitest`, `svelte-check`, `build`), FreeBSD workspace `clippy --workspace --all-targets -- -D warnings`, and live FreeBSD 15.1 lab qualification (`tests/request_autoscaling.rs::request_autoscaling_and_scale_to_zero_work_live` passed in 110.56s on `lab1`, `15.1-RELEASE-p7`: RPS burst scale-up `1 -> >= 2`, scale-to-zero `0/0 (idle)`, and transparent cold-start HTTP wake in 2.42s, 0 leftovers / 0 foreign).

## 17. Imperative one-liner CLI (`legion run` and `legion expose`)

**Today.** Creating a Service or Route from the CLI requires writing a
YAML manifest (`legion apply -f`) or a Compose file (`legion stack
deploy`).

**Proposed.**
- *`legion run <name> --image <img[:tag]>`*: flags for `--replicas`,
  `--port`, `--env`, `--volume`, `--route <host>`, `--acme`, `--memory`,
  `--cpu`, `--namespace` and `--dry-run -o yaml` (printing the generated
  declarative manifest so quick experiments graduate cleanly to Git).
- *`legion expose <service> --host <host> [--port <p>] [--acme] [--protocol h2c]`*:
  creates or updates a matching `Route` object.

**To settle first.**
- Keep flag surface small and aligned with Guided Deploy / Guided Route
  fields rather than mirroring every nested YAML field.

**Done when** a single `legion run` command deploys a reachable HTTPS
Service (or emits clean YAML with `--dry-run -o yaml`), covered by CLI
unit tests.

**Built** (6 December 2026), settled in DESIGN.md §6.14 (no agent protocol bump):
- *`legion run <name> --image <img[:tag]>`* (`crates/legion/src/imperative.rs`): compact flag surface aligned with Guided Deploy (`-n/--namespace`, `--replicas`, repeatable `-p/--port` accepting `<container>[/tcp|/udp]` or `<published>:<container>[/tcp|/udp]`, `-e/--env KEY=VALUE`, `-v/--volume` accepting `<name>:<path>[:<size>][:ro]` with automatic `Volume` declaration when `<size>` is given plus `tmpfs:<path>[:<size>]`, `--memory`, `--cpu`, `--probe-http`, `--route` / `--route-path` / `--acme` / `--acme-email` / `--tls-secret`, `-l/--label`, and trailing `-- <command>...`). Validates every object locally via `legion_api::admit::admit`, runs `--dry-run` (`-o yaml` default or `-o json`) completely offline emitting canonical multi-doc manifests via `legion_api::manifest::yaml`, and on live apply ensures missing non-`default` namespaces exist before applying `Volume` -> `Service` -> `Route`.
- *`legion expose <service> --host <host>`*: creates or updates a matching `Route` (`--name`, `-n/--namespace`, `--path`, `-p/--port`, `--protocol http1|h2c|grpc`, `--strip-prefix` / `--rewrite-path`, `--retries`, `--acme`, `--acme-email`, `--tls-secret`, `-l/--label`, and offline `--dry-run -o yaml|json`).
- *Tests*: `legion` binary unit tests (125/125 including `imperative::tests`), offline binary integration test (`tests/imperative_cli.rs::imperative_dry_run_emits_valid_yaml_without_cluster`), FreeBSD workspace `clippy --workspace --all-targets -- -D warnings`, and live FreeBSD 15.1 lab qualification (`tests/imperative_cli.rs::imperative_run_and_expose_deploy_https_service_live` passed in 99s on `lab1`, `15.1-RELEASE-p7`: single `legion run` deployed ZFS Volume + Service + verified HTTPS Route, `legion expose` attached a `/v2` `stripPrefix` HTTP Route, 0 leftovers / 0 foreign).

## 18. Multiplexed Service logs and log shipping (`LogSink`)

**Today.** `legion logs` fetches or follows one task's log stream at a
time from its node, and logs live only on the node's local disk until
rotated or the node is replaced.

**Proposed.**
- *Multiplexed Service tailing*: `legion logs -f service/<name>` (and
  label selectors) streaming all replicas and containers concurrently with
  colored `[task/container]` prefixes and automatic follow as rolling
  updates replace tasks.
- *Log shipping (`LogSink`)*: optional cluster/namespace resource
  configuring agents to ship structured JSON task logs off-node to Loki,
  S3 (`BackupTarget`), OpenTelemetry (OTLP/HTTP) or syslog with local
  backpressure bounds.

**To settle first.**
- Memory and disk-buffer limits in the agent so an unreachable sink never
  stalls jail stdout/stderr or exhausts memory.
- Namespace scoping and secret references for sink credentials.

**Done when** `legion logs -f service/<name>` streams across a live
rolling update without dropping the new replica, and a `LogSink` delivers
task logs to a test receiver with zero impact when the receiver is down.

**Built** (6 December 2026; settled in `docs/DESIGN.md` §6.15, protocol 10):
- *Multiplexed CLI log tailing (`crates/legion/src/logs.rs`, `session.rs`,
  `main.rs`, `cli.rs`)*: `legion logs service/<name>` (`svc/<name>`),
  `job/<name>`, and repeatable `-l/--selector key=val` stream all matching
  tasks and containers concurrently with deterministic FNV-1a ANSI-colored
  `[task/container]` prefixes (respecting `--no-color`, `NO_COLOR`, non-TTY,
  `--timestamps`, `--container`, `--tail`), line-buffered per stream so
  concurrent replicas never interleave mid-line. With `-f/--follow`, watches
  `Objects.Watch` and automatically attaches to replacement replicas across
  rolling updates with `tail: None` and startup retry on bidirectional
  `Pods.Session` errors so zero startup lines are dropped.
- *Log shipping (`Kind::LogSink`, `crates/legion-api/src/logsink.rs`,
  `crates/legion-manager/src/logsinks.rs`, `crates/legion-agent/src/logsinks.rs`)*:
  namespaced resource (with cluster-admin-only `allNamespaces: true` and
  `BackupTarget` read RBAC for `s3.target`) streamed to agents via
  `Dispatcher.LogSinks` (protocol 10). Agents tail container log files
  asynchronously outside jail stdout/stderr pipes into a strictly bounded
  two-tier memory + optional disk-spill FIFO ring (`maxMemoryBytes`,
  `maxDiskBytes`, `batchLines`, `flushInterval`) and deliver structured JSON
  `LogRecord` batches to Grafana Loki (`/loki/api/v1/push`), OpenTelemetry
  OTLP/HTTP JSON (`/v1/logs`), S3-compatible buckets (NDJSON/gzip with SigV4),
  or RFC 5424 syslog (`udp`/`tcp`/`tls`). Per-node `sent`, `dropped`,
  `errors`, `bufferedBytes`, and `lastError` flow back on
  `HeartbeatRequest.logsinks_json` into `LogSink.status.nodes`, Prometheus
  `/metrics`, `legion list logsink`, `legion top`, and the Web Console
  (**Observe → LogSinks**, Apply YAML starter, and built-in `observe/log-sinks`
  docs).
- *Qualified live* on FreeBSD 15.1 (`crates/legion/tests/logs_and_sinks.rs` ->
  `multiplexed_service_logs_and_logsink_work_live`, registered in
  `scripts/legion.qualify`): verified concurrent multiplexed streaming across
  a live rolling update, selector + `--timestamps` mode, live Loki delivery,
  receiver outage with zero workload/CLI stall, and clean delivery recovery.

## 19. Multi-cluster CLI contexts, `maxReplicasPerNode`, `aarch64` and FreeBSD port

**Today.** Switching between multiple clusters requires passing
`--url`/`--cert`/`--key` or juggling environment variables; scheduling has
no explicit `maxReplicasPerNode` cap (`docs/COMPARISON.md`); `aarch64`
builds are not yet lab-qualified; and the FreeBSD port (`sysutils/legion`)
is not yet submitted to the ports tree.

**Proposed.**
- *CLI contexts*: `~/.config/legion/contexts.yaml` with `legion context
  list|use|add|rm|current` (mirroring `kubectl config use-context`).
- *`placement.maxReplicasPerNode`*: optional integer cap per node in the
  scheduler (`crates/legion-manager/src/controller/plan.rs`).
- *`aarch64` qualification & FreeBSD port*: qualify `aarch64` FreeBSD
  builds in the lab/CI, refresh `packaging/freebsd/` for `poudriere
  testport`, and submit `sysutils/legion` to the FreeBSD ports tree.

**To settle first.**
- Context file permissions (`0600`) and precedence rules with existing
  `LEGION_*` environment variables and CLI flags.

**Done when** `legion context use` switches seamlessly between clusters,
`maxReplicasPerNode` is enforced in planner unit/integration tests,
`aarch64` passes qualification, and `poudriere testport` passes cleanly.

**Built** (6 December 2026), settled in `DESIGN.md` §6.16:
- *Multi-cluster CLI contexts (`crates/legion/src/context.rs`, `main.rs`, `cli.rs`, `imperative.rs`)*:
  stores named cluster contexts (`server`, `identity`, optional default `namespace`) in `~/.config/legion/contexts.yaml` (override via `$LEGION_CONTEXTS_FILE` or `$XDG_CONFIG_HOME/legion/contexts.yaml`) with atomic temp-file + `fsync` + `rename` writes, `0700` parent directory and `0600` file permissions on Unix (warning on looser modes). Added offline `legion context` (alias `ctx`) `list|current|use|add|rm|unset`, global `--context` / `LEGION_CONTEXT`, strict precedence (`--server`/`--identity` > `LEGION_SERVER`/`LEGION_IDENTITY` > `--context`/`LEGION_CONTEXT` > active `current` context > built-in defaults; `-n` > `LEGION_NAMESPACE` > context `namespace` > `default`), and namespace-scoped defaulting (never leaking into cluster-scoped, `-A`, stack, or manifest commands). Updated `CLI.md` and `man/legion.1`.
- *`placement.maxReplicasPerNode` (`crates/legion-api`, `crates/legion-manager`, `crates/legion-console`)*:
  added optional `placement.maxReplicasPerNode` (`>= 1`, `Some(0)` rejected at admission; Compose `deploy.placement.max_replicas_per_node` mapped directly) on `Service` and `Job`. Enforced in the scheduler (`controller/plan.rs`, recording rejection reason `maxReplicasPerNode`), stateful Volume migration (`controller/plan/migrate.rs`), and drain `dry_run` checks (`controller/plan/dryrun.rs`), plus Web Console Guided Deploy Basic tab and built-in `apps/services.md` docs.
- *FreeBSD port & `aarch64` packaging/CI (`packaging/freebsd/`, `.github/workflows/ci.yml`)*:
  regenerated `packaging/freebsd/port/Makefile.crates` against `Cargo.lock` (518 registry crates), added POSIX `packaging/freebsd/update-crates.sh` (`--check` wired into `.github/workflows/ci.yml` alongside the existing FreeBSD 15.1 `x86_64` and `aarch64` CI test matrix), and updated `packaging/freebsd/port/README.md`. Upstream `sysutils/legion` is already in the FreeBSD ports tree; bumping `DISTVERSION`/`distinfo` and running `poudriere testport` runs on release tags (`docs/RELEASING.md`), and bare-metal/VM `aarch64` lab qualification remains tracked under P0.1.
- *Tests & qualification*:
  unit tests in `legion-api` (`placement_max_replicas_per_node_admission`, `deploy_placement_max_replicas_per_node_maps_directly`), `legion-manager` (`max_replicas_per_node_caps_placement_and_unblocks_when_raised`, `dry_run_drain_flags_unschedulable_replicas_under_max_replicas_per_node`), `legion` (`context::tests::*`, `clap_cli_definition_is_valid`, `default_namespace_applies_to_namespaced_commands_only`, offline `cli_context_lifecycle_and_permissions`), `legion-console` web (`vitest`, `svelte-check`, `messages --check`, `vite build`), native FreeBSD `sh packaging/freebsd/update-crates.sh --check` and `mandoc -Tlint man/legion.1`, FreeBSD workspace `clippy --workspace --all-targets -- -D warnings`, and live FreeBSD 15.1 lab qualification (`crates/legion/tests/contexts_and_placement.rs::contexts_and_max_replicas_per_node_work_live`, registered in `scripts/legion.qualify`: passed in 46s on `lab1`, `15.1-RELEASE-p7`, 0 leftovers / 0 foreign).
