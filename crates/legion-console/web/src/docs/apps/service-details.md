---
title: Service detail parts
summary: The parts of a Service's page: its tasks, the links to its ports, its database replication, log search, terminal, files and usage charts.
pages: /k/Service/*
order: 30
related: apps/services, apps/tasks, concepts/replication, concepts/high-availability, config/quotas, observe/topology
---
A Service's page is built from parts that each show one thing live: the tasks it runs, the ways its ports are reached, its database members when it replicates one, a search through its logs, and charts of what it uses. Some of the same parts show on a task's page, where they act on one task: its logs, its files and a terminal. This topic describes each part.

## Opening it

Open a Service from **Applications** > **Services** and choose its name. The parts are on these tabs:

| Part | Where |
|---|---|
| **Tasks** | Service and Job pages, **Details** tab |
| **Open** (ports) | Service page, **Details** tab |
| Replication | Service page, **Replication** tab, for a Service that replicates a database |
| Log search | Service and Job pages, **Logs** tab |
| Usage charts | Service, Task and Node pages, **Telemetry** tab |
| Task logs, files, terminal | Task page, **Logs**, **Files** and **Console** tabs. See [Tasks](/docs/apps/tasks). |
| Quota | Namespace page, **Quota** tab |

## Tasks

The **Tasks** table on a Service's or a Job's **Details** tab lists its tasks, followed live. The tasks meant to run come first, then the ended ones the owner keeps, shown greyed; each group is sorted by name.

| Column | What it is |
|---|---|
| **Task** | The task's name, a link to its page. |
| **State** | The task's state, in colour. See [Tasks](/docs/apps/tasks#task-states). |
| **Node** | The node it runs on, a link to the node's page. |
| **IP** | The pod's address. |
| **Restarts** | How many times the agent restarted its containers under the restart policy. |

Choose a column header to sort on it. The search box over the table narrows the rows to those whose name, state, node or IP hold every word typed. Over 50 tasks, a pager shows under the table.

## Open: the links to its ports

Under the tasks, **Open** lists every way a browser can reach the Service's ports from outside the cluster, with a link for each. A link opens in a new browser tab. Ports 443 and 8443, and ports whose name holds `https`, `tls` or `ssl`, get `https://` links; others get `http://`.

| Shown as | Where the link goes |
|---|---|
| `80/tcp` **any node** | A port published with `publish: ingress`: the node the console was opened on, at the published port. The routing mesh answers it on every node. |
| `80/tcp` **nodes running it** | A port published with `publish: host`: each node that runs a task of the Service, at that port. |
| `80/tcp` **load balancer** | The Service's `loadBalancer` address, at the Service port. |
| *route name* **Route** | A [Route](/docs/network/routes) to the Service, at its host and path, `https://` when it has TLS. |

Some rows have no link, only a note: `not published yet` (Legion has not given the ingress port yet), `port {port} on every node` (a UDP port, which a browser cannot open), `no task running`, or `port {port} on {nodes}` (nodes whose address you may not see, as a user of one namespace sees no Nodes). The part is not shown when the Service publishes nothing.

## Replication

A stateful Service with `spec.replication` runs a database whose members replicate among themselves; Legion names the primary. The **Replication** tab shows where the database stands and lets you change the primary. The tab shows only for a Service that replicates a database, or did. See [Database replication](/docs/concepts/replication) for how it works.

### What it shows

Three cards:

| Card | What it shows |
|---|---|
| **Primary** | The member Legion names primary, and its epoch. The epoch goes up each time the primary changes. |
| **Phase** | `forming` (the first primary is not up yet), `healthy`, `degraded` (a replica is missing, unhealthy or behind), `failing-over`, or `split` (a member Legion calls a replica says it is primary). The message under it says why. |
| **Synchronous** | With `synchronous` above 0: how many replicas must confirm each commit, and which do now; `none waited for: no replica healthy and streaming` when none can. Else `async`, with the failover mode (`automatic` or `manual`). |

A banner shows a change of primary under way: its kind, how long it has run, from which member to which, and why.

The members table has one row per member, `<service>-0` to `<service>-<replicas-1>`:

| Column | What it is |
|---|---|
| **Member** | The member's name. Tags mark the **named primary** and each **synchronous** member. |
| **Role** | `primary`, `replica` or `unknown`, as the member last said; `· streaming` for a replica that streams from the primary. |
| **Healthy** | `yes` or `no`. |
| **Position** | Where the member is in the database's log, as `term/offset`. |
| **Lag** | For a replica: how far behind the primary it is, in bytes and seconds. |
| **Heard** | How long ago the member last reported. |
| **Task** | The member's task, a link. `diverged` marks a member whose data no longer follows the primary; an error it reported shows under it. |

A member Legion has not heard from shows `not heard from` across the row.

Under the table:

- With `archive` set: `Log archived to {target}`, with the last file shipped, when it was shipped and pruned, how many wait, and failed runs.
- `Last change`: the latest change of primary, from which member to which, how long ago and why.
- For a Service made by a restore to a point in time: where the restore stands (`restoring`, `replaying`, `done` or `skipped`), the backup it came from, and the files of log fetched.

### How to change the primary

You ask for a switchover or a failover. The console writes your request into the Service's `replication.request`, shows you the change first, and the leader acts on it once. This is what `legion replication switchover` and `legion replication failover` do.

| Kind | What it does |
|---|---|
| **Switchover (planned, loses nothing)** | Stops the primary cleanly and promotes a replica once it holds all the primary wrote. Writes fail for the few seconds this takes. |
| **Failover (the primary is lost)** | Stops the primary, or waits for it to stop, then promotes the replica chosen. |

1. Under **Change the primary**, choose a **Kind**.
2. Choose **To**: the member to promote. For a switchover you may leave **the replica furthest ahead**. A failover needs a member.
3. For a failover, tick **Force (pass over lag and synchronous checks)** only if you accept losing commits: the replica is promoted however far behind it is. Unforced, a failover is refused while the replica is further behind than `maximumLag`, or is not one the primary waited for.
4. Choose **Review the change**. The console asks the API what it would store and shows the diff under **What would change**, with what the change would do.
5. Choose **Ask for the switchover** (or **Ask for the failover**) to save it, or **Change it** to go back to the form.

After it is saved, the line under the form says `Asked for; not yet taken up.`, then `Taken up.` or `Refused: {why}` once the leader has acted. While a change is under way you cannot ask for another: `A change is under way; ask once it is done.`

> **Important:** A forced failover can lose commits the promoted replica lacks. Use a switchover whenever the primary is still up.

## Log search

The **Logs** tab of a Service or a Job searches the logs of all its tasks at once, as `legion logs-search` does.

1. Type the text to look for in **text (every line when empty)**. Leave it empty for every line.
2. Choose the time window: **last 15 min**, **last hour**, **last 6 hours** or **last day**.
3. Choose **Search**. While it runs the page says `searching every task…`.

The lines found are listed oldest first, 200 to a page:

| Column | What it is |
|---|---|
| **Time** | When the line was written. |
| **Task** | The task that wrote it, a link. |
| **Line** | The line. Lines written to standard error are marked in another colour. |

The box over the results (**Narrow these lines…**) narrows what was found without asking the tasks again. Notes over the table say what was not searched (`Not searched: {reason}`), and when more lines matched than are shown (`More lines matched than shown: the oldest were left out.`).

## Usage charts

The **Telemetry** tab shows what a task, a Service's tasks or a node's tasks used.

1. Choose how far back: **1 h**, **6 h**, **24 h**, **7 days** or **30 days**. The last hour comes from the leader's samples; longer ranges from what the managers keep, up to 30 days.
2. To look closer, drag or click the window on the strip under the summary, or use the arrow keys on it (Shift and the arrows make it wider or narrower). **Whole range** shows all of it again.

| Chart | What it shows |
|---|---|
| **CPU** | CPU use, in percent of one CPU, summed over the tasks. Lines mark what the tasks **requested** and their **limit**, when every task has one. |
| **Memory** | Memory use, summed over the tasks, with the same marks. |
| **ZFS pool used** | Node pages only: the node's pool space. |
| **Network throughput** | Node pages only: **received** and **sent**. |
| **Pool I/O** | Node pages only: **read** and **written**. |

The line over the charts says the range, how often a sample is taken, and over how many tasks the figures are summed. The charts follow new samples as they come. **Prometheus telemetry & PromQL** at the bottom opens the metrics each node daemon exposes on `--metrics-listen` (`/metrics`), with example PromQL queries.

## Quota

The **Quota** tab of a Namespace shows, for each resource its quota limits (`cpu`, `memory`, `tasks`, `volumes`, `storage`), a row with a bar of what is used of the limit, for example `2.5 cores of 4 cores (63%)`. The bar turns amber at 75% and red at 90%. Tasks beyond a quota wait as `pending`. See [Quotas](/docs/config/quotas).

## Permissions

| What | Role needed |
|---|---|
| Tasks, Open, Replication status, Log search, Telemetry, Quota | Any role in the namespace |
| Ask for a switchover or failover | `edit` or `admin` in the namespace, or the cluster admin |
| A task's files and terminal | `edit` or `admin` in the namespace, or the cluster admin |

Without the role, the change form is disabled with the reason.

## Troubleshooting

| What you see | What it means |
|---|---|
| `No tasks yet.` | The Service has made no task yet, or it is stopped. |
| `The leader has not recorded this database yet.` | The replication status has not been written yet; wait for the first member to start. |
| Phase `split` | A member Legion calls a replica says it is primary. Look at the members' **Role** and errors. |
| `Refused: {why}` | The leader refused the request, for example a replica too far behind for an unforced failover. |
| `No line matched.` | Nothing in the window holds the text. Try a longer window or less text. |
| `No usage heard in the last hour: nothing ran, or the leader started since.` | No samples yet. A new leader starts with none for the last hour. |
| `{namespace} has no quota.` | The cluster admin has set no quota on the namespace. |
