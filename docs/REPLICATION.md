# Database replication plugins (SPI v1)

**Status: SPI v1, built** (2026-11-24). The Legion side is in DESIGN.md
6.9.

A stateful Service can have its members replicate a database among
themselves: one primary, the others replicas streaming from it. Legion
decides which member is primary. A **replication plugin** does what
that takes for one database: it makes a data directory ready, reports
where the member stands, and promotes and re-points it. This document is
the contract between the two. Anyone can write a plugin for any database
without changing Legion. Legion's own PostgreSQL plugin (at the end) is
written to this contract and nothing more.

## Principles

1. **Legion decides, the plugin executes.** Which member is primary is
   recorded in Legion's store (Raft) and nowhere else. A plugin never
   elects, never promotes on its own, and never reaches another member
   except to replicate from the primary Legion named. Fencing (making
   sure an old primary has stopped) is also Legion's work.
2. **Every operation may be repeated.** An agent restarts, a leader
   changes, a connection drops after the plugin finished: Legion calls
   again with the same request. Each operation must leave the same state
   when called twice. `promote` on a primary succeeds and does nothing.
3. **Small, versioned, extended by capabilities.** v1 has five
   operations, and `probe` for the conformance check where a plugin
   declares it. Additions come as capabilities a plugin declares in
   `describe`, never as changed meanings.

## Running a plugin

A plugin is an executable. Legion finds it in one of two places, set on
the Service (DESIGN.md 6.9):

- `plugin: NAME`: `<dir>/NAME` on the node (`legion daemon
  --replication-plugins DIR`, by default
  `/usr/local/libexec/legion/replication`), mounted read-only into the
  container at `/.legion/replication/NAME`. Plugins shipped with Legion
  come this way, so an image needs no change beyond the database.
- `command: [PATH, ARGS...]`: an executable in the image. Third parties
  can ship their plugin inside their database image this way.

The agent runs it **inside the replicated container's jail**, as the
container's user unless the Service says otherwise, with the container's
environment, mounts and secrets. The database's own tools and socket are
therefore at hand.

Each call is:

```
<plugin> <operation>        request JSON on standard input
                            response JSON on standard output
                            log lines on standard error (into the task's log)
```

- Exit 0 means success, and standard output holds the response.
- Any other exit is a failure. Standard output may then hold
  `{"error": {"code": "...", "message": "..."}}`. Without it, the last
  lines of standard error are the message.
- Every request carries `deadline` (Unix milliseconds). A call still
  running then is killed (SIGTERM, then SIGKILL 10 s later) and counts
  as failed. A plugin should finish, or stop safely, before it.
- Unknown fields in a request must be ignored, and Legion ignores
  unknown fields in a response. This is how minor additions stay
  compatible.

Error codes Legion acts on:

| Code | Meaning | Legion |
|------|---------|--------|
| `retry` | Transient: the primary is not up yet, a lock is held | Calls again with backoff |
| `restart` | Cannot be done while the database runs (a primary told to follow) | Stops the task. Its next start runs `prepare` in the new role |
| `diverged` | Data cannot follow this primary and cannot be repaired here | Marks the member `diverged`. With `reclone: allow`, it empties the data directory and restarts the task. Otherwise it waits for the operator |
| anything else | Failed | Recorded, retried with backoff, shown on the Service |

## The request

Every request has these fields. Operations add their own.

```json
{
  "spiVersion": "1",
  "operation": "status",
  "deadline": 1764000000000,
  "service": { "namespace": "data", "name": "pg" },
  "epoch": 4,
  "self": {
    "member": "pg-1",
    "ordinal": 1,
    "address": "10.200.1.17",
    "dns": "pg-1.pg.data.legion"
  },
  "topology": {
    "primary": { "member": "pg-0", "address": "10.200.0.9", "dns": "pg-0.pg.data.legion" },
    "members": [
      { "member": "pg-0", "address": "10.200.0.9", "dns": "pg-0.pg.data.legion" },
      { "member": "pg-1", "address": "10.200.1.17", "dns": "pg-1.pg.data.legion" },
      { "member": "pg-2", "address": "10.200.2.4", "dns": "pg-2.pg.data" }
    ],
    "synchronous": { "count": 1, "members": ["pg-1", "pg-2"] }
  },
  "options": { }
}
```

- `epoch` goes up by one each time Legion names a new primary. A plugin
  may store it with the data. Legion never sends a request with an
  epoch lower than one it already sent to that member.
- `topology` is Legion's current view. `primary` is absent while there
  is none (before the first start, or during a failover).
- `role` (`prepare` only) is the role to start in. `reclone` (`prepare`
  of a replica only) is true when the member answered `diverged` before
  and the Service allows it to be copied anew: discard the data and copy
  the primary's. `seeded` (`prepare` of a replica only, capability
  `seedFromSnapshot`) is true when Legion populated the member's data
  Volume from a ZFS snapshot of another healthy member before starting
  the task: skip a full network copy, clear any donor-specific runtime
  or identity files, crash-recover if needed, and follow
  `topology.primary` from the snapshot's position.
- `archive` (capability `archive`) is true when the Service archives
  its log (`replication.archive`): the plugin keeps each finished piece of
  the database's log in a spool directory and says where in `status`
  (`spool`). Legion ships what is there to the target and removes it.
  Files ending `.part` are being written and are left alone.
- `restore` (`prepare` of the primary only, capability `restore`) is
  `{"id", "log", "to"}` when the data directory holds a restored backup
  of another database to replay to a point in time (below, Restoring to a
  point in time). `log` is a directory, as the container sees it, holding
  the log files as the database archived them. `to` is an RFC 3339 time
  in UTC; absent, all the log there is.
- `options` is the Service's `replication.options`, passed as given.
  Secrets go in as files the Service mounts (`/run/secrets/...`), named
  in options. Legion never sends a secret's value in a request.

## Operations

### `describe`

Called once per plugin and image, before anything else.

```json
{ "spiVersions": ["1"],
  "database": "postgresql",
  "capabilities": {
    "synchronous": true,
    "readableReplicas": true,
    "rewind": true,
    "seedFromSnapshot": true,
    "probe": true,
    "archive": true,
    "restore": true
  } }
```

Legion uses the highest version both support, and refuses a Service
whose settings need a capability the plugin lacks: `synchronous` above
0 needs `synchronous`, a read endpoint needs `readableReplicas`,
`archive` needs `archive`, and `restore` needs `restore`.

### `prepare`

Run before the container's main process starts, each time the task
starts. The data directory is mounted, and the database is not running.
It adds `"role": "primary" | "replica"`.

It makes the data directory ready to start in that role:

- **Primary, empty data directory:** create the database, configured to
  be replicated (users, access rules, settings), so the first start
  serves.
- **Primary, existing data:** make sure the replication configuration is
  in place, and nothing more. Data that was a replica's (a member named
  primary while it waited to start) starts as a replica with no primary
  to follow; Legion then calls `promote`, which puts it on a history of
  its own.
- **Primary, told to `restore`:** set the data directory up to replay the
  files in `log` up to `to`, then serve as the primary on a history of its
  own. Only once per `id`: told the same again (a restart while it
  replays, or once it is done), it carries on as it is. Until it serves,
  `status` says `role: primary`, `healthy: false` and
  `detail.restoring: true`, and `configure` and `promote` answer `retry`.
  Data that is no database is refused, never replaced by a new one.
- **Replica:** whatever it takes to start as a replica of
  `topology.primary`. That means copying it when the directory is empty,
  rewinding when this member's history diverged (an old primary coming
  back), and doing nothing when it already follows. Data of another
  database (a different system identifier) is `diverged`.

A replica's `prepare` may need the primary running. If it is not, the
code is `retry`. Response: `{}`, or `{"action": "cloned" | "seeded" |
"rewound" | "none"}` for the record.

Waiting (`retry`), it should say how far its data goes, read from its
files with the database stopped, next to the error:
`{"error": {...}, "position": {"term": 1, "offset": "..."}}`. A failover
chooses among the members that say so, as among replicas running. Without
it, a failover under way while every member waits to start (their tasks
all restarted, told no primary) could never choose one, and the members
would wait for a primary to be named for good. Legion counts the
position as a floor: a member is never ahead of what it says.

A copy or a rewind can take an hour. While it runs, `prepare` should say
how far it has come on lines of standard error that begin `progress: `,
e.g. `progress: pg_rewind: 1024000/3400000 kB (30%) copied`. Every 10 s
Legion shows the last one in the task's status (`replication: preparing
as replica: pg_rewind: …`), which `legion replication status` shows for
the member too. Progress lines are never taken as a failure's message.

### `status`

Run every 5 s on every running member, like a probe. It must be quick
(the deadline is 4 s) and must not change anything.

```json
{ "role": "replica",
  "healthy": true,
  "position": { "term": 7, "offset": "50331744" },
  "upstream": "pg-0",
  "streaming": true,
  "synchronous": true,
  "lag": { "bytes": "8192", "seconds": 0.4 },
  "detail": { } }
```

- `role` is what the database says it is: `primary`, `replica`, or
  `unknown`.
- `position` is how far this member's data goes, comparable across
  members. Positions are ordered by `term`, then `offset`, an unsigned
  64-bit integer written as a decimal string. A replica reports what it
  has **received**, which promotion would keep, not only what it has
  applied. Legion compares positions only and never parses `detail`.
- `lag` is optional. A replica reports it from its own view. A primary
  may leave it out.
- `detail` is free-form, shown to operators as given.
- `spool`, asked to `archive`: the directory, as the container sees it,
  holding finished pieces of the log for Legion to ship. It must be on one
  of the pod's claimed Volumes, so the node can reach it.

Legion routes writes to a member only while Legion names it primary
**and** its `status` says `primary` and healthy. A member Legion calls a
replica that reports `primary` is reported as split, and Legion stops it.

### `probe` (capability `probe`)

Only for the conformance check below, never called by Legion's agents.
The request adds `"probe": {"write": KEY}` or `"read": KEY`, where KEY
is letters, digits, `-` and `_`, up to 64. A write, on the primary,
stores a marker under KEY, committed as any write is (so synchronous
replicas confirm it). A read, on any member, says whether it is there.
Response: `{"found": true | false}`. The deadline is 30 s. A plugin
without it is still checked, except that data is not seen to travel.

### `promote`

Make this replica the primary, with the request's `topology` (it is
named primary there, and `epoch` is the new one). Legion calls it only
once the old primary is fenced (stopped, or out of reach and certain to
have stopped). It returns once the database accepts writes. On a member
already primary in this epoch, it succeeds.

Response: `{"position": {...}}`, where the new history starts.

### `configure`

Apply a changed topology. It is called on every running member after a
promotion, when members join or leave, and when the synchronous settings
change.

- **On the primary:** accept and keep data for the listed members (for
  example, retention or slots per member) and apply `synchronous`: wait
  for `count` of its `members` to confirm each commit, or for none when it
  is absent. Legion lists only the replicas healthy and streaming, so a
  lost one never stops the primary taking writes.
- **On a replica:** follow `topology.primary`, without a restart where
  the database allows. A member that is still primary in an older epoch
  answers `restart`.

Response: `{}`.

## What Legion guarantees a plugin

- Two members never get `promote` for the same epoch.
- A failover promotes the replica furthest ahead, of those running or
  waiting to start that said how far they are. One exception: when the
  members that would be chosen all wait to start, or none can be, and
  the old primary is back (a new task of its member, waiting to start)
  and at least as far ahead, it is named primary again. It holds all it
  wrote, and the replicas only what they were sent, so this loses
  nothing. A replica running is still promoted over it, so a primary that
  failed can't keep a failover from ending by coming back.
- `promote` comes only after the previous primary is fenced. Its task
  is stopped, confirmed by its agent, or its node is cut off and every
  task of the Service there has `onPartition: stop` and has passed its
  stop grace period plus 5 s. Such a task's supervisor stops it on its
  own by then, even with the node's daemon gone (self-fencing,
  docs/PARTITIONS.md).
- `prepare` runs with the database stopped. `status`, `promote` and
  `configure` run with it running and ready. Calls for one member never
  overlap.
- Writes go to the primary through the Service's own address, and reads
  through `<svc>-read` (DESIGN.md 6.9). A plugin does not touch routing.

## Conformance

`legion replication check -f FILE [-n NAMESPACE] [--keep]` runs a plugin
through the contract on a cluster, in real jails, with Legion driving it
as it drives any database. FILE holds a replicated Service with
`replicas: 3` and automatic failover, and what it needs (Secrets, a
Namespace); one node is enough. The check applies it, then:

1. Calls `describe` in member 0's container, and refuses a plugin that
   does not speak SPI 1, or lacks `synchronous` the Service asks for.
2. Waits for Legion to form it: three members `prepare`d, started and
   healthy, a primary named.
3. Calls `status` twice on each member, directly, as the agent does: the
   same both times, the role the member was told, replicas no further
   than the primary.
4. With `probe`, writes a marker on the primary and reads it on both
   replicas.
5. Calls `configure` twice on every member and `promote` twice on the
   primary: the same answers, still healthy.
6. Writes a marker, then stops the primary dead (`kill -STOP -1` in its
   container). Legion must fence it, promote a replica and raise the
   epoch. With `synchronous`, the marker must be on the new primary; a
   marker written there must reach the third member, `configure`d to
   follow it.
7. Waits for the old primary to come back, `prepare`d as a replica
   (rewound or cloned), holding what was written since.

It prints each step as it passes, and removes what it applied and the
members' Volumes, unless `--keep`. A step that fails stops it and leaves
everything for a look. A plugin that passes is one Legion can drive.
Legion's lab runs it on the PostgreSQL plugin.

## Legion's PostgreSQL plugin (`postgres`)

A static Rust binary, shipped with Legion in
`/usr/local/libexec/legion/replication/postgres`. It drives the image's
own `initdb`, `postgres --single`, `pg_basebackup`, `pg_rewind` and
`psql`, so it follows the image's PostgreSQL version, 13 or later.

Options:

| Option | Default | |
|--------|---------|--|
| `pgdata` | `$PGDATA` | The data directory |
| `port` | 5432 | |
| `superuserPasswordFile` | | For `initdb`, as `examples/postgres` uses |
| `replicationUser` | `replicator` | Created at `prepare` on the primary |
| `replicationPasswordFile` | required | A Secret mounted in the pod |
| `maxSlotWalKeepSize` | `4GB` | Bounds what a stopped replica's slot holds on the primary |
| `walKeepSize` | `512MB` | WAL every member keeps, so a primary cut off and back can be rewound |
| `initdbArgs` | `[]` | Added to `initdb` |

Asked to `archive`, every member sets `archive_mode = always` and
`archive_command` to the plugin itself, `<plugin> archive-wal %p %f
<spool>`, with `archive_timeout = 60` (a quiet database still ships a
file a minute). It copies each finished WAL file, timeline history files
included, into the spool, synced before it says so, and fails once 1024
files wait there, so PostgreSQL keeps its WAL rather than fill the Volume
while Legion cannot ship. The spool is `<pgdata>/legion_wal`, and what
replaces the data directory would take it with it: `pg_rewind` removes
what the new primary lacks, and a new copy starts from an empty
directory. So before either, the plugin archives what PostgreSQL
finished but had not archived yet (a primary stopped at once leaves
some) and waits (`retry`) until Legion has shipped the spool. Only that
replica waits: Legion counts only replicas streaming as synchronous, so
the primary goes on taking writes; with the target unreachable it waits
until the target is back. Every member archives, not
only the primary: a replica promoted then has what the old primary wrote
before, and the target takes each name once. `archive_mode` takes effect
at a start, so archiving turned on for a running Service starts at each
member's next restart (`legion restart`).

- **`prepare`, primary, empty data directory:** `initdb
  --data-checksums` (pg_rewind needs checksums or `wal_log_hints`). It
  then writes `legion-replication.conf`, included from
  `postgresql.conf`, which holds `wal_level=replica`, `hot_standby=on`,
  `max_wal_senders`, `max_replication_slots` and
  `max_slot_wal_keep_size` and `wal_keep_size`. It adds `pg_hba.conf` lines for replication
  from the pod network, and creates the replication role in single-user
  mode (`postgres --single`), since nothing is running yet.
- **`prepare`, replica:**
  - When `seeded` is true (ZFS snapshot seed), it removes donor runtime
    files (`postmaster.pid`, `recovery.signal`, donor `pg_replslot/*`,
    and donor `legion_wal/*`), skips `pg_basebackup`, writes
    `standby.signal` and `primary_conninfo` so PostgreSQL recovers as a
    standby and catches up over WAL streaming, and returns
    `action: "seeded"`.
  - With an empty directory, `pg_basebackup -X stream` from the primary,
    using this member's slot.
  - With existing data, it compares system identifiers
    (`pg_controldata` with `IDENTIFY_SYSTEM`). A different one is
    `diverged`. A timeline that forked from the primary's is repaired by
    `pg_rewind`; a failed rewind is `diverged`. Data that stopped as it
    ran as primary on the primary's own timeline is a copy of the primary
    (a seed, a member's Volume restored from a backup), not an old primary,
    which always has a timeline of its own: it recovers as a standby,
    replaying the primary's log. Crash recovery of its own would end with a
    record the primary never wrote, which no rewind on one timeline undoes.
  - `pg_basebackup` and `pg_rewind` run with `--progress`, each line they
    write passed on as it comes as the plugin's progress (`progress:
    pg_rewind: 1024000/3400000 kB (30%) copied`), so the task's status says
    how far the copy has come.
  - It then writes `standby.signal`, and `primary_conninfo` with
    `application_name` set to the member's name, used for synchronous
    standbys.
- **`status`:**
  - `pg_is_in_recovery()`.
  - The term is the timeline: `pg_control_checkpoint()` on a primary,
    the receiver's `received_tli` on a replica.
  - The offset is `pg_current_wal_lsn()` on a primary, or
    `pg_last_wal_receive_lsn()` on a replica.
  - Lag comes from `pg_last_xact_replay_timestamp()`.
  - `streaming` and `synchronous` come from `pg_stat_wal_receiver`.
- **`promote`:** `pg_promote(wait => true)`, then a physical slot for
  each other member.
- **`configure`:**
  - On the primary, slots are kept for exactly the listed members, and
    `synchronous_standby_names = 'ANY n (members)'` is set with
    `ALTER SYSTEM` and a reload.
  - On a replica, `primary_conninfo` is rewritten and the configuration
    reloaded (PostgreSQL 13 and later need no restart).
  - A primary of an older epoch (`pg_is_in_recovery()` false) answers
    `restart`.

- **`prepare` told to `restore`:** it removes the backup's
  `postmaster.pid` and `standby.signal` (a replica's backup is as good as
  a primary's), writes `recovery.signal` and `legion_restore.id`, and adds
  to `legion-replication.conf` `restore_command` (a copy from `log`, else
  from the member's own spool), `recovery_target_time`,
  `recovery_target_timeline = 'latest'` (so it follows the failovers the
  log went through) and `recovery_target_action = 'promote'`. PostgreSQL
  removes `recovery.signal` once promoted, and the next `prepare` leaves
  the settings out.

## Legion's MySQL plugin (`mysql`)

A static Rust binary, shipped with Legion in
`/usr/local/libexec/legion/replication/mysql`. It drives the image's own
`mysqld`, `mysql`, `mysqladmin` and `mysqlbinlog` (resolving `mysqld` from
`PATH`, `/usr/local/libexec/mysqld`, or `/usr/sbin/mysqld`), using MySQL
8.0.26+ / 8.4 native replication: GTID auto-position, the `CLONE` plugin
(`mysql_clone.so`), lossless `AFTER_SYNC` semi-synchronous replication
(`semisync_source.so` / `semisync_replica.so`), and `mysqlbinlog`
point-in-time replay.

Options:

| Option | Default | |
|--------|---------|--|
| `datadir` | `$MYSQL_DATADIR`, else `/var/db/mysql` | The data directory |
| `port` | 3306 | |
| `socket` | `/tmp/mysql.sock` | Local Unix socket for the plugin's own queries |
| `adminUser` | `root` | Local administrative user used over the socket |
| `adminPasswordFile` | | Optional Secret for `adminUser` (also creates `'adminUser'@'%'` when `allowClients` is true) |
| `replicationUser` | `replicator` | Created on the primary with `REPLICATION SLAVE`, `REPLICATION CLIENT`, `BACKUP_ADMIN`, and read access to `_legion` |
| `replicationPasswordFile` | required | A Secret mounted in the pod |
| `binlogExpireSeconds` | `259200` | Binary log retention (3 days) so stopped replicas rejoin via GTID auto-position without re-cloning |
| `maxBinlogSize` | `64M` | Maximum binary log file size before rotation |
| `semiSyncTimeoutMs` | `10000000` | Semi-synchronous acknowledgement timeout while synchronous replicas are active |
| `initArgs` | `[]` | Added to `mysqld --initialize-insecure` |
| `allowClients` | `true` | Grant remote `'adminUser'@'%'` access when `adminPasswordFile` is set |

Asked to `archive`, the primary enables `event_scheduler` and schedules
`_legion.rotate_binlog` (`FLUSH BINARY LOGS` every 60 s) so quiet databases
still produce closed binary logs. On every `status` call, each member
hard-links newly closed binary logs from `legion-bin.index` into
`<datadir>/legion_binlog` (skipping the active file at the end of the index,
tracking progress in `.cursor`, and capping the spool at 1024 files). Each
spooled file is named `<epoch:08>-<server_uuid>-<binlog_name>` so
lexicographical order is chronological across epochs and unique per server.
Before a `reclone`, any remaining binary logs (including the last closed
file after shutdown) are spooled and the plugin answers `retry` until Legion
has shipped the spool.

- **`prepare`, primary, empty data directory:** runs `mysqld
  --initialize-insecure --init-file=...` with a private temporary SQL file
  (deleted immediately after) creating `replicationUser`, optional admin
  passwords, and the `_legion` schema (`cluster`, `epoch`, `probe`). Writes
  `legion-replication.cnf`, included from `<datadir>/my.cnf`, enabling
  `gtid-mode = ON`, `enforce-gtid-consistency = ON`, `binlog-format = ROW`,
  `log-replica-updates = ON`, `sync-binlog = 1`,
  `innodb-flush-log-at-trx-commit = 1`, `relay-log-recovery = ON`,
  `skip-replica-start = ON`, unique `server-id = ordinal + 1`, and loading
  `mysql_clone.so` and the semi-synchronous plugins. A stopped replica named
  primary keeps `legion-replica.signal` and starts `read-only` /
  `super-read-only` until Legion calls `promote`.
- **`prepare`, replica:**
  - When `seeded` is true (ZFS snapshot seed), it removes donor
    `auto.cnf` (so this replica generates its own `server_uuid`) and
    stale runtime/relay/spool files, runs an ephemeral local `mysqld`
    with `--relay-log-recovery=ON` to crash-recover InnoDB and clear any
    copied replica metadata (`STOP REPLICA; RESET REPLICA ALL`), records
    the recovered `gtid_executed`, stamps `legion-seeded-for` with the
    member name so retries are idempotent, and returns `action: "seeded"`.
  - With an empty directory, queries the primary for its cluster identity
    and GTID sets, then starts an ephemeral local `mysqld` with
    `mysql_clone.so` and runs `CLONE INSTANCE FROM ... DATA DIRECTORY = ...`,
    polling `performance_schema.clone_progress` for `progress:` lines,
    removes `auto.cnf` so the replica generates its own `server_uuid`, and
    moves the cloned data directory into place.
  - With existing data, scans the local binary logs offline (`PREVIOUS_GTIDS`
    and `GTID_LOG_EVENT` headers) and compares them against the primary's
    `gtid_executed`, `gtid_purged`, and `_legion.cluster`. If the cluster
    differs, local errant GTIDs exist (`local \ primary != ∅`), or the
    primary already purged GTIDs the replica lacks (`purged \ local != ∅`),
    it returns `diverged`. Otherwise it rejoins cleanly (`action: "none"`)
    via GTID auto-position.
  - While waiting (`retry`) with `mysqld` stopped, reports its offline
    position (`term` from `legion-epoch`, `offset` from the GTID count of
    local binary logs unioned with relay logs) so failover can compare it.
- **`status`:**
  - Role from `@@global.read_only` / `@@global.super_read_only`.
  - `term` is `MAX(epoch)` from `_legion.epoch`; `offset` is the GTID count
    of `@@global.gtid_executed` on the primary, or
    `gtid_executed ∪ RECEIVED_TRANSACTION_SET` on a replica (so received but
    unapplied relay-log transactions count and `replica <= primary`).
  - `streaming`, `synchronous` (`Rpl_semi_sync_replica_status`), `upstream`,
    lag, and worker errors come from `performance_schema`.
- **`promote`:** stops the IO receiver thread, waits for the SQL applier to
  drain `RECEIVED_TRANSACTION_SET` via `WAIT_FOR_EXECUTED_GTID_SET` (so zero
  semi-sync acknowledged transactions are lost; `retry` on timeout), runs
  `STOP REPLICA; RESET REPLICA ALL;`, disables `rpl_semi_sync_replica`,
  clears `super_read_only` and `read_only`, records the new epoch in
  `_legion.epoch`, and applies primary settings.
- **`configure`:**
  - On the primary, updates credentials only when their fingerprint changes
    (avoiding spurious DDL GTIDs), ensures `_legion.epoch`, sets
    `binlog_expire_logs_seconds`, and enables or disables `AFTER_SYNC`
    semi-synchronous replication (`rpl_semi_sync_source_wait_for_replica_count`).
  - On a replica, enables `rpl_semi_sync_replica` and points the channel at
    `topology.primary` with `CHANGE REPLICATION SOURCE TO ...
    SOURCE_AUTO_POSITION = 1, GET_SOURCE_PUBLIC_KEY = 1` and `START REPLICA`,
    without disrupting a channel already streaming from the same primary
    (bouncing `IO_THREAD` only to activate semi-sync handshaking).
  - A member still running as primary (`read_only = OFF`) when another
    member leads answers `restart`.
- **`prepare` told to `restore`:** removes `auto.cnf` (fresh `server_uuid`)
  and `legion-replica.signal`, starts an ephemeral local `mysqld` with
  `--skip-networking`, clears any copied replica metadata (`RESET REPLICA
  ALL`), streams archived binary logs from `restore.log` and the member's
  own spool through `mysqlbinlog` (`TZ=UTC`, `--stop-datetime` when `to` is
  set) into `mysql` (GTID mode skips transactions already present in the
  backup), refreshes replication credentials and `_legion.epoch`, and
  records `legion_restore.id` so it runs once.

## Legion's MariaDB plugin (`mariadb`)

A static Rust binary, shipped with Legion in
`/usr/local/libexec/legion/replication/mariadb`. It drives the image's own
`mariadbd`, `mariadb`, `mariadb-admin`, `mariadb-install-db`,
`mariadb-dump`, and `mariadb-binlog` (with legacy `mysql*` fallbacks,
resolving `mariadbd` from `PATH`, `/usr/local/libexec`, or `/usr/sbin`),
using native MariaDB 10.11 / 11.4+ replication: `domain-server-seq` GTIDs
(`gtid_strict_mode = ON`), built-in `AFTER_SYNC` semi-synchronous
replication, consistent `--single-transaction --gtid` streaming seeding,
and `mariadb-binlog` point-in-time replay.

Options:

| Option | Default | |
|--------|---------|--|
| `datadir` | `$MARIADB_DATADIR`, `$MYSQL_DATADIR`, else `/var/db/mysql/data` | The data directory |
| `port` | 3306 | |
| `socket` | `/tmp/mysql.sock` | Local Unix socket for the plugin's own queries |
| `adminUser` | `root` | Local administrative user used over the socket |
| `adminPasswordFile` | | Optional Secret for `adminUser` (also creates `'adminUser'@'%'` when `allowClients` is true) |
| `replicationUser` | `replicator` | Created with `REPLICATION SLAVE`, `REPLICATION CLIENT`, `RELOAD`, `SELECT`, `SHOW VIEW`, `TRIGGER`, `EVENT`, and `LOCK TABLES` |
| `replicationPasswordFile` | required | A Secret mounted in the pod |
| `binlogExpireSeconds` | `259200` | Binary log retention (3 days) so stopped replicas rejoin via GTID without recloning |
| `maxBinlogSize` | `64M` | Maximum binary log file size before rotation |
| `semiSyncTimeoutMs` | `10000000` | Semi-synchronous acknowledgement timeout while synchronous replicas are active |
| `initArgs` | `[]` | Added to `mariadb-install-db` |
| `allowClients` | `true` | Grant remote `'adminUser'@'%'` access when `adminPasswordFile` is set |

- **`prepare`, primary:** runs `mariadb-install-db
  --auth-root-authentication-method=normal --skip-test-db` when empty,
  bootstraps replication/admin accounts (`sql_log_bin = 0`) and `_legion`
  (`cluster`, `epoch`, `probe`) on an ephemeral local `mariadbd`, and writes
  `legion-replication.cnf` (included from `<datadir>/my.cnf`) with
  `gtid-strict-mode = ON`, `binlog-format = ROW`, `log-slave-updates = ON`,
  `sync-binlog = 1`, `innodb-flush-log-at-trx-commit = 1`,
  `relay-log-recovery = ON`, `skip-slave-start = ON`, and unique
  `server-id = ordinal + 1`.
- **`prepare`, replica:**
  - When `seeded` is true (ZFS snapshot seed), it clears stale runtime,
    relay, and spool files, runs an ephemeral local `mariadbd` to
    crash-recover InnoDB, clears any donor slave metadata
    (`RESET SLAVE ALL`), sets `gtid_slave_pos = @@global.gtid_current_pos`,
    stamps `legion-seeded-for` with the member name for idempotency, and
    returns `action: "seeded"`.
  - With an empty directory, initializes via `mariadb-install-db` and
    streams a consistent snapshot of all non-system databases (including
    `_legion`) via `mariadb-dump --single-transaction --master-data=1
    --gtid` piped directly into an ephemeral local `mariadbd` with
    `sql_log_bin = 0`, capturing `gtid_slave_pos`.
  - With existing data, scans local MariaDB binary and relay logs offline
    (`GTID_LIST_EVENT` 163 and `GTID_EVENT` 162) and compares against the
    primary's `gtid_binlog_state`, oldest binlog `Gtid_list` (purged), and
    `_legion.cluster`. Errant GTIDs, purged history, or cluster mismatch
    return `diverged`; otherwise the replica rejoins cleanly.
  - While waiting (`retry`) with `mariadbd` stopped, reports its offline
    floor position (`term` from `legion-epoch`, `offset` from scanned GTID
    sequence numbers).
- **`status`:** queries `@@global.read_only`, `@@global.gtid_current_pos`,
  `_legion.epoch`, `information_schema.GLOBAL_STATUS`
  (`Rpl_semi_sync_slave_status`), and `SHOW SLAVE STATUS`. On replicas,
  `position` unions `gtid_current_pos` with `Gtid_IO_Pos` so received but
  unapplied relay-log transactions count (`replica <= primary`).
- **`promote`:** stops the IO thread, drains `Gtid_IO_Pos` via
  `MASTER_GTID_WAIT(..., 45)` (`retry` on timeout), runs `STOP SLAVE; RESET
  SLAVE ALL;`, clears `rpl_semi_sync_slave_enabled` and `read_only`, records
  the new epoch in `_legion.epoch`, and applies primary settings.
- **`configure`:**
  - On the primary, updates `binlog_expire_logs_seconds`, ensures
    `_legion.epoch`, and enables or disables built-in `AFTER_SYNC`
    semi-synchronous replication (`rpl_semi_sync_master_enabled`; MariaDB
    native semi-sync supports `synchronous: 1`).
  - On a replica, advances `gtid_slave_pos = @@global.gtid_current_pos` if
    returning from a prior primary role, then runs `CHANGE MASTER TO ...
    MASTER_USE_GTID = slave_pos` and `START SLAVE` without disrupting an
    already-streaming channel (bouncing `IO_THREAD` only to toggle
    semi-sync). A member still running with `read_only = OFF` when another
    leads answers `restart`.
- **`archive` & `restore`:** archives closed binary logs from
  `legion-bin.index` into `<datadir>/legion_binlog`. During `restore`,
  replays archived logs up to `restore.to` (UTC, with `TZ=UTC`,
  `--no-defaults`, and `SET SESSION time_zone = '+00:00'`) via
  `mariadb-binlog` streamed through an in-process GTID filter that skips
  transactions already covered by `@@global.gtid_current_pos` (required
  under `gtid_strict_mode = ON`) before piping into an ephemeral local
  `mariadbd`.

## Legion's Redis / Valkey plugin (`redis`)

A static Rust binary, shipped with Legion in
`/usr/local/libexec/legion/replication/redis`. It speaks native RESP2
directly to Redis (6.2 / 7 / 8) or Valkey (7 / 8 / 9) over TCP or a local
Unix socket — with zero dependency on `redis-cli` / `valkey-cli` and without
exposing passwords in process arguments or environment variables. It uses
Redis/Valkey native replication (`REPLICAOF`, PSYNC2 partial and full RDB
resynchronisation, `min-replicas-to-write` / `min-replicas-max-lag`, and
`WAIT`).

Options:

| Option | Default | |
|--------|---------|--|
| `datadir` | `$REDIS_DATADIR`, `$VALKEY_DATADIR`, else `/data` | The data directory holding `redis.conf`, RDB, and AOF files |
| `port` | `6379` | TCP port Redis/Valkey listens on |
| `socket` | | Optional local Unix domain socket path for local plugin queries |
| `passwordFile` | | Optional Secret mounted in the pod; sets both `requirepass` and `masterauth` (mode `0600`) |
| `username` | | Optional ACL username for `AUTH <user> <pass>` and `masteruser` |
| `appendonly` | `true` | Enable AOF persistence |
| `appendfsync` | `everysec` | AOF fsync policy (`always`, `everysec`, or `no`) |
| `replBacklogSize` | `64mb` | PSYNC2 replication backlog size so briefly stopped replicas rejoin with partial resync |
| `minReplicasMaxLag` | `10` | Maximum replica heartbeat lag in seconds (`min-replicas-max-lag`) |
| `waitTimeoutMs` | `15000` | Timeout in milliseconds for `WAIT` on synchronous `probe` writes |
| `maxmemory` | | Optional `maxmemory` cap (e.g. `"512mb"`) |

- **`prepare`, primary:** removes `legion-replica.signal` and writes
  `legion-replication.conf` (included from `<datadir>/redis.conf`) with
  `bind * -::*`, `protected-mode no`, `repl-ping-replica-period 1`,
  `repl-diskless-sync yes`, `repl-diskless-sync-delay 0`,
  `replica-read-only yes`, optional authentication (`requirepass` /
  `masterauth` / `masteruser`), and `min-replicas-to-write`.
- **`prepare`, replica:** waits (`retry`, reporting the last persisted
  offline position from `legion-position`) until a primary is named and
  answers `PING`. Writes `legion-replica.signal` and
  `legion-replication.conf` with `replicaof <primary> <port>`. On startup,
  Redis/Valkey performs a PSYNC2 partial resync (or automatic full diskless
  RDB resync if an old primary's history diverged). When `reclone` is set,
  existing RDB/AOF files and `legion-position` are cleared first.
- **`status`:** runs `INFO replication` and `GET _legion:epoch` in one RESP2
  session. `term` is `_legion:epoch` and `offset` is `master_repl_offset` on
  the primary or `slave_repl_offset` on a replica (guaranteeing
  `replica <= primary`). `streaming` requires `master_link_status:up` and
  `master_sync_in_progress:0`; `lag` reports unread bytes and
  `master_last_io_seconds_ago`. Datasets still loading (`LOADING`) report
  `role: unknown`, `healthy: false` rather than a hard error.
- **`promote`:** runs `REPLICAOF NO ONE`, temporarily sets
  `min-replicas-to-write 0` while recording the new epoch in `_legion:epoch`
  (so promotion never blocks with `NOREPLICAS` while replicas are still
  reconnecting), then applies `min-replicas-to-write` and
  `min-replicas-max-lag` and rewrites `legion-replication.conf`. Idempotent
  when already primary in the same epoch.
- **`configure`:**
  - On the primary, ensures `_legion:epoch` and updates
    `min-replicas-to-write` / `min-replicas-max-lag` live via `CONFIG SET`.
  - On a replica, runs `REPLICAOF <primary> <port>` live only when upstream
    (or credentials) changed, leaving an already-streaming replica untouched.
  - A member still running as `role:master` when another member leads (or
    whose password changed on disk and is rejected with `WRONGPASS`) answers
    `restart`.
- **`probe`:** stores `_legion:probe:<key>` via `SET`. When `synchronous` is
  active, retries `NOREPLICAS` briefly while replicas reconnect and issues
  `SET` and `WAIT <count> <timeout_ms>` on the same connection so the marker
  is confirmed replicated before `probe` returns.

## Seeding replicas from ZFS snapshots (`seedFromSnapshot`)

When a plugin declares `capabilities.seedFromSnapshot: true` (`postgres`,
`mysql`, and `mariadb` all do; `redis` does not) and the Service's data
claim is backed by ZFS Volumes, Legion seeds newly added replicas from a
ZFS snapshot instead of streaming a full database copy over the database
protocol:

1. While a replica slot has no data Volume yet and a healthy member is
   running, the planner holds back creating an empty claim Volume and
   Task for that slot.
2. The leader chooses a donor member — preferring a healthy streaming
   replica so the primary stays untouched, falling back to the primary
   when none is available — and picks an eligible target node for the new
   replica.
3. The donor node takes a temporary crash-consistent ZFS snapshot
   (`@legion-seed-<target-volume>`) and streams it directly to the target
   node using resumable `zfs send | recv` (`SeedSend` / `SeedReceive`).
   Temporary snapshots are removed on both nodes immediately after the
   transfer (and on failure).
4. Legion registers the target Volume on the destination node, marks the
   member `seeded` in `status.seeding`, and creates its Task with
   `seeded: true`. The plugin's `prepare` fixes up per-member identity
   and crash-recovers if needed, and the replica catches up via WAL or
   binlog streaming. Once the replica reports healthy and streaming, its
   `status.seeding` entry is pruned.

By default (`replication.seedFromSnapshot` unset), snapshot seeding
engages automatically whenever the plugin advertises
`seedFromSnapshot: true` and a healthy donor already exists. Set
`replication.seedFromSnapshot: false` to always use native database
cloning, or `true` to hold replica slots even during initial cluster
formation until the primary is ready to seed them. If ZFS is unavailable
or snapshot transfer fails three times, the member automatically falls
back to native cloning (`phase: fallback`).

## Restoring to a point in time

With a Service's log archived (`replication.archive`) and its members'
Volumes backed up to a BackupTarget (the claim's `backup`), Legion
restores the database as it was at a time, as a new Service:

```
legion replication restore pg-then --from pg --to 2026-11-25T10:00:00Z [--replicas N]
```

makes Service `pg-then` from `pg`'s spec with:

```yaml
replication:
  restore:
    from: pg                      # whose backups and log; it may be gone
    to: 2026-11-25T10:00:00Z      # UTC; unset, all the log there is
    target: offsite               # the log's target; unset, from's archive.target, else this Service's
    backups: vault                # the Volume backups' target; unset, the claim's backup.target, else target
    backup: pg-pg-1@legion-bk-vault-20261125T090000Z   # unset, the newest of from's members' before `to`
    claim: pg                     # unset, the pod's only claim
    node: n2                      # unset, a ready node taking new tasks
```

Written by hand, it restores from a Service that is gone. Before any
member of the new Service runs, the leader restores the backup as its
first member's Volume (`<claim>-<service>-0`) on the node, and fetches
the files under `<prefix>/<namespace>.<from>/wal/` into its
`legion_restore` directory. The first member's `prepare` is then told to
`restore`; the other members wait (they are told no primary) until it
serves as the primary, then copy it as any replica does. The fetched
log is then removed. `status.restore` says where it stands (`restoring`,
`replaying`, `done`, or `skipped` when the first member's Volume was
there already: nothing is restored over data), as `legion replication
status` and the console's Replication tab do. A step that fails is tried
again, after a backoff, and said there.

The original goes on as it was; the restored database has a history of
its own from `to` on, and with `archive` its log goes under its own name.

Not in v1: cascading replicas; logical replication.
