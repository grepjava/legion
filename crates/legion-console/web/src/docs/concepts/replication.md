---
title: Database replication
summary: How a stateful Service replicates a database among its members, one primary and the others replicas, and how Legion fails it over.
order: 30
related: concepts/preferred-placement, concepts/volume-replication, concepts/partitions, apps/service-details, observe/topology
---
A stateful Service can have its members replicate a database among themselves: one **primary**, which takes writes, and **replicas**, which stream its log. Losing the primary then loses seconds of writes (asynchronous) or none (synchronous), and replicas can serve reads.

Legion decides which member is primary, and records it in the cluster's state. A **replication plugin** does the database's part: it makes a data directory ready, reports where the member stands, and promotes and re-points members. Legion ships four plugins: `postgres` (PostgreSQL), `mysql` (MySQL 8.0 / 8.4), `mariadb` (MariaDB 10.11 / 11.4+), and `redis` (Redis / Valkey). Anyone can write one for another database, to a published contract (SPI v1).

> **Note:** A Volume's ZFS replica is a different thing: a copy of the data taken every so often, unusable until it takes over. For a database, replicating the database itself loses less. See [Volume replication](/docs/concepts/volume-replication). A member's claim may not have both.

## The replication spec

```yaml
apiVersion: legion/v1
kind: Service
metadata:
  name: pg
  namespace: data
spec:
  mode: stateful
  replicas: 3
  replication:
    plugin: postgres          # postgres, mysql, mariadb, redis — or command: [PATH, ARGS...]
    container: postgres       # default: the pod's only container
    options:
      replicationPasswordFile: /run/secrets/pg-replication
    failover: automatic       # automatic (the default) or manual
    failoverAfter: 30s        # a primary not ready this long, its node up, counts as lost
    maximumLag: 64Mi          # automatic failover passes over a replica further behind
    synchronous: 1            # replicas that must confirm each commit; 0 is asynchronous
    read: true                # a pg-read address over the replicas
    reclone: deny             # allow: a member that cannot follow is emptied and copied anew
    # seedFromSnapshot: true  # omitted = auto when plugin advertises seedFromSnapshot; false disables
  pod:
    onPartition: stop         # required with failover: automatic
    # containers, the Secret mounted at /run/secrets/pg-replication, a claim for the data...
```

| Field | What it does |
|---|---|
| `plugin` | A plugin from the node's plugin directory (`/usr/local/libexec/legion/replication`), mounted read-only into the container. `postgres`, `mysql`, `mariadb` and `redis` are shipped with Legion. |
| `command` | Or an executable in the image, with its arguments. |
| `options` | Passed to the plugin as given. Secrets go in as files the pod mounts, named here. |
| `failover` | `automatic`: the leader promotes a replica when the primary is lost. `manual`: it fences the primary, reports and waits for you. |
| `failoverAfter` | How long a primary whose node is up may be unready before it counts as lost. 30 s by default, at least 5 s. |
| `maximumLag` | Automatic failover passes over a replica further behind the primary than this. |
| `synchronous` | How many replicas must confirm each commit. Fewer than `replicas`. |
| `read` | A second address and name, `<service>-read`, over the ready replicas. |
| `reclone` | What becomes of a member whose data cannot follow the primary: `deny` waits for you; `allow` empties its data directory and copies the primary anew. |
| `seedFromSnapshot` | ZFS-native replica seeding: when omitted, Legion automatically seeds new replicas from a crash-consistent ZFS snapshot whenever the plugin advertises `seedFromSnapshot: true` (`postgres`, `mysql`, `mariadb`) and a healthy donor exists. Set `false` to disable, or `true` to hold initial replicas until member 0 is up. |

Admission refuses `replication` outside `mode: stateful`, `failover: automatic` without `onPartition: stop`, a claim that also has a ZFS `replica`, and `synchronous` of `replicas` or more.

## Members and routing

Each member is a task `<service>-<ordinal>` with its own Volume, on its own node. The first time, member 0 starts first and becomes primary.

- **Writes**: the Service's own address and name (`<service>.<namespace>`) go to the primary alone, and only while it is ready and its plugin reports it primary and healthy. During a change of primary the address has no endpoint, so connections fail fast rather than reach an old primary.
- **Reads**: with `read: true`, `<service>-read.<namespace>` goes to the ready replicas, or to the primary while none is ready.
- **One member**: `<service>-<n>.<service>.<namespace>` reaches member n.

## ZFS snapshot seeding (`seedFromSnapshot`)

When scaling up a `postgres`, `mysql` or `mariadb` Service, replacing a lost replica's Volume, or adding replicas to a restored Service, Legion avoids streaming a full logical dump or basebackup from the primary:

1. The leader picks a healthy donor member — **preferring a healthy streaming replica** so the primary takes zero extra I/O, falling back to the primary when no replica is available.
2. It takes a temporary crash-consistent ZFS snapshot (`@legion-seed-<volume>`) on the donor's node and streams it directly to an eligible target node via resumable `zfs send | zfs receive -s`.
3. Once transferred, temporary snapshots are removed on both nodes, the new Volume is registered on the target node, and the replica's `prepare` runs with `seeded: true` so the plugin cleans stale donor identity/PID files, completes crash recovery if needed, and joins via WAL or GTID streaming.
4. If ZFS snapshot seeding cannot run (non-ZFS storage or repeated transfer errors), Legion automatically falls back to the plugin's native clone (`pg_basebackup`, MySQL `CLONE`, or `mariadb-dump`).

Active seeding progress appears in `legion replication status` and in a live banner on the Service's **Replication** tab.

## Asynchronous and synchronous

- **Asynchronous** (`synchronous: 0`): the primary commits without waiting. A failover can lose what the promoted replica had not received yet, up to `maximumLag`.
- **Synchronous** (`synchronous: k`): each commit waits for k replicas to confirm it. The primary waits only for replicas that are healthy and streaming, so a lost replica never stops it taking writes; with none left, it runs on without waiting. A failover promotes only a replica of that set, and waits until enough of them have reported to be sure it holds every confirmed commit.

## Failover

The leader handles a lost primary in four steps:

1. **The primary is lost**: its node is down and its task orphaned, or its node is up but the task has not been ready, or healthy, for `failoverAfter`.
2. **Fence it**: on a node that is up, its task is stopped and the stop confirmed. On a node that is down, every task of the Service there must have `onPartition: stop` and have been orphaned for its stop grace period plus 5 s. Otherwise Legion waits and says why.
3. **Pick a replica**: the one furthest ahead, which reported in the last 15 s from a ready node and is within `maximumLag`. Ties go to the lowest ordinal. A member waiting to start, told no primary (all of them restarted, say), reports how far its data goes, and counts too. If the old primary comes back first, waiting to start, and is at least as far ahead as the member that would be picked, which is also waiting, it is named primary again: it holds everything it wrote, so nothing is lost. A replica that is running is always preferred to it.
4. **Record, then act**: the new epoch and primary are recorded first, then the replica is promoted and the others told to follow it.

With `failover: manual`, Legion stops after step 2 and waits for you to name a member.

### The old primary comes back

The old primary's task starts again as a replica. Before it starts, its plugin makes the data follow the new primary: `postgres` rewinds it with `pg_rewind`, `mysql` and `mariadb` rejoin via GTID auto-position when there are no errant transactions, and `redis` resynchronises via PSYNC2. If the history cannot follow and `reclone: allow` is set, the data directory is replaced; with `reclone: deny`, the member is marked `diverged` and waits for you.

A rewind or a copy can take a while on a large database. Meanwhile the task's status says how far it has come, e.g. `replication: preparing as replica: pg_rewind: 1024000/3400000 kB (30%) copied`, updated every 10 s.

### Planned changes hand over first

A drain of the primary's node, a rolling update, and a scale-down past the primary switch over to a healthy replica first, so the primary is never simply stopped. A rolling update replaces the replicas first and the primary last.

## Switchover and manual failover

On the Service's **Replication** tab, under **Change the primary**:

1. Choose the **Kind**, **Switchover (planned, loses nothing)** or **Failover (the primary is lost)**. See the table below.
2. Choose **To**: a member, or for a switchover **the replica furthest ahead**.
3. For a failover only, **Force (pass over lag and synchronous checks)** promotes the member however far behind it is. Commits it lacks are lost.
4. Review the change and select **Ask for the switchover** or **Ask for the failover**.

| Kind | What happens |
|---|---|
| Switchover | The primary is stopped cleanly, and the target promoted once it holds all the primary wrote. Writes fail for the few seconds this takes. |
| Failover | The primary is stopped, or waited for to stop, then the member chosen is promoted. It is refused while that member is further behind than `maximumLag`, or not one the primary waited for, unless forced. |

The request is written into the Service's spec, and the leader acts on it once. The tab then says `Asked for; not yet taken up.`, `Taken up.`, or `Refused: WHY`. While a change is under way, no new one can be asked for.

From the command line:

```sh
legion replication status pg -n data
legion replication switchover pg -n data --to pg-1
legion replication failover pg -n data --to pg-2 --force
legion replication restore pg-then --from pg --to 2026-12-05T10:00:00Z -n data
```

## Which member is primary

Member names give the ordinal, not the role: after a failover, `pg-1` may be the primary. To tell:

| Where | What it shows |
|---|---|
| The Service's **Replication** tab | The **Primary** card names it, with the epoch, database engine and capabilities. In the members table it is tagged `named primary`; the **Role** column says what each member's database reports. |
| [Topology](/topology) | Each member's pod is tagged `primary` or `replica`, with an arrow from the primary to each replica: solid while streaming, with its lag; dashed while not. |
| `legion replication status SVC` | Each member's role, health, position and lag, active ZFS snapshot seeding, archive/restore progress, and the primary Legion names. |

## The Replication tab

The tab is shown on a Service that has `replication`, or had it.

| Part | What it shows |
|---|---|
| **Primary** | The member named primary, epoch, database engine (`PostgreSQL`, `MySQL`, `MariaDB`, `Redis / Valkey`) and plugin capability tags (`ZFS snapshot seeding`, `synchronous`, `rewind`, `PITR`). |
| **Phase** | `forming`, `healthy`, `degraded` (a replica missing, unhealthy or behind), `failing-over` or `split` (a member called a replica says it is primary), and why. |
| **Synchronous** | How many replicas confirm each commit and which, or `async` with the failover mode. |
| Seeding banner | Shown while new replicas are seeded from a donor's ZFS snapshot (member, phase, donor, target node and bytes transferred). |
| Members | **Member**, **Role** (and `streaming`), **Healthy**, **Position** (term/offset plus engine detail such as GTID set, semi-sync clients, or Redis link status), **Lag**, **Heard**, **Task**, and `diverged` or the last error. |
| Archive / Restore | With `archive`, where the log is shipped and when it was last shipped and pruned. On a restored Service, where the backup restore and log replay stand. |
| **Last change** | The last failover or switchover: from, to, how long ago and why. |

## Shipped plugins

| Plugin | Engine | Capabilities | Native seeding fallback |
|---|---|---|---|
| `postgres` | PostgreSQL 13+ | `synchronous`, `readableReplicas`, `rewind`, `seedFromSnapshot`, `probe`, `archive`, `restore` | `pg_basebackup -X stream` |
| `mysql` | MySQL 8.0 / 8.4 | `synchronous` (AFTER_SYNC semi-sync), `readableReplicas`, `seedFromSnapshot`, `probe`, `archive`, `restore` | `CLONE INSTANCE` |
| `mariadb` | MariaDB 10.11 / 11.4+ | `synchronous` (AFTER_SYNC semi-sync), `readableReplicas`, `seedFromSnapshot`, `probe`, `archive`, `restore` | `mariadb-dump --single-transaction --gtid` |
| `redis` | Redis 6.2+ / Valkey 7+ | `synchronous` (`min-replicas-to-write` + `WAIT`), `readableReplicas`, `probe` | PSYNC2 / diskless RDB sync |

For full per-plugin option tables and SPI v1 details, see `docs/REPLICATION.md` in the repository.

## Alerts

| Alert | When |
|---|---|
| `database-degraded` | A replica is missing, unhealthy or behind (warning). |
| `database-split` | A member called a replica says it is primary (critical). |
| `database-stalled` | A change of primary has been under way for over 3 minutes (critical). |
| `archive-late` | Three runs of log archiving in a row failed. |

## Related settings

- To have one member back as primary after a failover, label the Service `legion.primary: "0"`. See [Preferred leader and primary](/docs/concepts/preferred-placement).
- `replication.archive` ships the database's log (WAL for `postgres`, binary logs for `mysql` and `mariadb`) to a BackupTarget, and `legion replication restore` restores it to a point in time.
