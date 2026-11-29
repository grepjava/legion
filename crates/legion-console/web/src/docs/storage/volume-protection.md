---
title: Protecting a Volume
summary: Set a ZFS Volume's replica, snapshot schedules, scheduled backups and size in a form, and review the change before it is saved.
pages:
order: 20
related: storage/volumes, storage/volume-replicas, storage/backup-targets, concepts/volume-replication, concepts/partitions, observe/availability
---
The **Protection** tab of a Volume's page sets what keeps its data safe, without editing YAML. It covers four things:

- A **replica**: a copy on another node, sent as often as you ask.
- **Snapshot schedules**: snapshots taken every so often, the oldest pruned.
- **Backups**: copies sent to a [backup target](/docs/storage/backup-targets) on a schedule.
- The Volume's **size**: its ZFS quota.

Each change is shown as a diff before it is saved. The tab only applies to ZFS Volumes. For an NFS, iSCSI or plugin Volume it says: "Its data is on nfs storage, as available as what serves it: nothing to set here." Its **Data** tab likewise offers no snapshots, backups or restores: see [Volumes](/docs/storage/volumes#the-data-tab).

## Opening it

1. Open the Volume's page from the [Volumes](/volumes) page.
2. Choose the **Protection** tab.

The [Availability](/availability) page links here when a Volume needs protection. Such a link fills in the form for you:

- A fix for a Volume without a replica ticks **Keep a replica**, with copies every 30 seconds and **Fail over on its own**.
- A fix for a replica that fails over by hand sets **Fail over on its own**.

Nothing is saved until you review and save the change.

## What it shows

The form is filled from the Volume as stored. If the Volume changes while the tab is open, the form is filled again, unless you have changed it meanwhile.

### Replica

| Field | What it does |
|---|---|
| **Keep a replica** | Keeps a copy on another node. The interval is the most data you can lose if the node holding the data is lost. |
| **Copy every (seconds, at least 10)** | Seconds between copies. Suggestions: 10, 30, 60, 300, 900 and 3600. The default is 300. |
| **If node n1 is lost** | **Fail over by hand (legion volume promote)** or **Fail over on its own**. |
| **Keep it on** | The node that keeps the copy. **A node the leader picks** lets the leader choose a ready, active node. Cluster admins see the other nodes in the list. |

When you choose **Fail over on its own**, every task using the Volume must stop when its node is cut off from the cluster (`onPartition: stop`). Otherwise the old copy could take writes after the replica took over. If a Service using the Volume does not stop that way, a box explains this. It shows, for each such Service, a button **Set onPartition: stop on web**, with its own review. Saving it rolls the Service out again, one task at a time.

### Snapshots

Each schedule has an **Every** field (a duration such as `1h` or `1d`) and a **Keep** field (1 to 1000). **Remove** deletes a schedule.

- **Add a schedule** adds `every 1h, keep 24`. It is disabled at 8 schedules.
- **Hourly for a day, daily for a month** replaces the list with `1h` kept 24 and `1d` kept 30.

"None scheduled." means there are none. Each schedule must be at least one minute apart, and no two may have the same **Every**.

### Backups

| Field | What it does |
|---|---|
| **Back it up to a target** | Turns scheduled backups on. |
| **Target** | A [backup target](/docs/storage/backup-targets). Without one, the tab says "No backup target yet." and links to **Add one**. |
| **Every** | How often, for example `1d`. |
| **Keep** | How many backups the target keeps. |

### Size

**Size** is the Volume's ZFS quota, for example `20Gi`. Snapshots count against it.

## Tasks

### How to add a replica

1. Tick **Keep a replica**.
2. Set **Copy every**. Lower values lose less data but send more often.
3. Choose how to fail over, and optionally the node in **Keep it on**.
4. Choose **Review the change**.
5. Read the diff under **What would change** and the notes under it. For example: "The first copy to a node the leader picks is whole: all of its data." and "Up to 300 s of writes may be lost with node n1."
6. Choose **Save**. A message says the change was saved, and the form closes.

The [Replica](/docs/storage/volume-replicas) tab then appears on the Volume's page.

### How to make a Volume fail over on its own

1. With **Keep a replica** ticked, choose **Fail over on its own**.
2. If a box lists Services, choose **Set onPartition: stop on …** for each, review and save.
3. Choose **Review the change**, then **Save**.

If a Service still runs on when cut off, the notes say "Refused while web may run on cut off: set onPartition: stop on them first (below)." Saving then fails.

### How to schedule snapshots

1. Under **Snapshots**, choose **Add a schedule** or **Hourly for a day, daily for a month**.
2. Change **Every** and **Keep** as needed.
3. Choose **Review the change**, then **Save**.

Scheduled snapshots are named `legion-auto-<every>-<time>`, for example `legion-auto-1h-20261122T143005Z`. They appear on the **Data** tab.

### How to schedule backups

1. Make sure a backup target exists. If not, [add one](/backup-targets) first.
2. Tick **Back it up to a target**, pick the **Target**, and set **Every** and **Keep**.
3. Choose **Review the change**, then **Save**.

The **Data** tab then shows when the last backup ran and what the target holds.

### How to change the size

1. Type the new **Size**, for example `50Gi`.
2. Choose **Review the change**, then **Save**.

### How to remove protection

Untick **Keep a replica** or **Back it up to a target**, or remove the schedules, then review and save. The notes say what follows. For example: "Its replica is dropped: if node n1 is lost, so is the data." and "No more backups are taken; those on offsite stay."

The same settings in YAML:

```yaml
apiVersion: legion/v1
kind: Volume
metadata:
  name: pgdata
  namespace: shop
spec:
  driver: zfs
  size: 20Gi
  replica:
    everySeconds: 30
    failover: automatic
  snapshots:
    - { every: 1h, keep: 24 }
    - { every: 1d, keep: 30 }
  backup: { target: offsite, every: 1d, keep: 7 }
```

A stateful Service's claim takes the same `replica`, `snapshots` and `backup` fields, for each task's Volume.

## Permissions

You need the `edit` or `admin` role in the Volume's namespace, or cluster admin. Otherwise the fields are disabled and the reason shows where **Review the change** would be. Only cluster admins see the list of nodes in **Keep it on**.

## Troubleshooting

**"At least 10 seconds."** **Copy every** is below 10 or not a whole number. **Review the change** stays disabled.

**Review the change is disabled.** A field is not valid: a schedule without **Every**, a **Keep** outside 1 to 1000, or backups on without a target, an interval or a count.

**"Nothing would change."** The form matches what is stored.

**"It changed meanwhile: review the change again."** Someone changed the Volume after you reviewed. Review again, then save.

**"A smaller size than its data is refused by its node."** This note warns that the node refuses a size below what the data already uses.

**The save fails with an error from the API.** The API checks the change as `legion apply` does. Its message names the field, for example a schedule under one minute.
