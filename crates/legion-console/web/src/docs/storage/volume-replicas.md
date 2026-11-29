---
title: Volume replicas
summary: Watch a ZFS Volume's copy on another node, see whether it can fail over, and promote it when the node holding the data is down.
pages:
order: 30
related: storage/volume-protection, storage/volumes, concepts/volume-replication, concepts/partitions, concepts/high-availability, observe/availability
---
A ZFS Volume can keep a **replica**: a copy of its data on another node. The node holding the data takes a snapshot and sends it there every so often. The first copy is whole. Later copies send only what changed. If the node holding the data is lost, the Volume carries on from the last copy, and loses only what was written since.

The **Replica** tab of a Volume's page shows that copy. You turn the replica on, and choose how it fails over, on the [Protection](/docs/storage/volume-protection) tab. For how replication works across the cluster, see [Volume replication](/docs/concepts/volume-replication).

## Opening it

1. Open the Volume's page from the [Volumes](/volumes) page.
2. Choose the **Replica** tab.

The tab appears only for a Volume whose spec asks for a replica, or whose status still has one. The **Replica** fact on the **Details** tab, and the **Replica** column of the `/k/Volume` list, give a short form: the state, the node and the time of the last copy.

## What it shows

Everything on the tab comes from the Volume's status, as the leader's replicator writes it. It updates live, and the ages count up every second.

### The heading

The first line shows:

- The replica's **state** (see the table below).
- **copying for 1m 20s**, while a copy is under way.
- **kept on n2**, or **no node keeps it yet**.
- How often a copy is taken, for example **every 5m**.
- **fails over on its own** (automatic failover) or **fails over when its node is removed** (manual).

| State | Meaning |
|---|---|
| `pending` | No copy yet. |
| `ready` | The last copy is at most three intervals old. |
| `stale` | The last copy is older than three intervals, whatever the attempts since. The `replica-stale` alert says the same. |
| `failed` | The last attempt failed, or no node can keep the copy, while the last copy is not yet stale. |

If the last attempt failed, a red box shows the reason. **Copy** puts it on the clipboard.

### The tiles

| Tile | What it shows |
|---|---|
| **Last copy** | How long ago the last copy was taken: what the Volume could lose with its node. The meter fills toward stale, at three intervals. It is green, then amber from a third of the way, and red once stale. Before the first copy: "none yet". |
| **Last sent** | The bytes the last good copy sent, and whether it was "a whole copy" or "what changed", with how long it took. |
| **Failover** | **Manual**, **Ready** or **Blocked**. See below. |

The **Failover** tile reads:

- **Manual**: the replica takes over when you remove the node holding the data (`legion delete node`), or when you promote it while that node is down.
- **Ready**: automatic failover is set and nothing stops it. If the node went down now, the Volume would carry on from this copy once the pods there have stopped.
- **Blocked**: automatic failover is set, but something stops it. The tile lists each reason, for example a task that may run on when cut off, or a replica node that is not ready.

### Promote the replica

**Promote the replica** hands the Volume to its replica now. It is enabled only when both of these hold:

- The replica holds a copy of the data from the node that holds it now.
- That node is `down`.

Otherwise the button is disabled and the text beside it says why. For example: "Its node, n1, is ready: only a Volume whose node is down is handed over", or "No copy of its node's data yet".

### Copies

The **Copies** table lists the last 10 copies, newest first.

| Column | What it shows |
|---|---|
| **When** | How long ago it began. Hover for the date and time. |
| **Took** | How long it took. |
| **Sent** | The bytes sent, or `—` for a failed copy. |
| **Kind** | **whole** or **changes**. |
| **Result** | **copied**, or the error. |

## Tasks

### How to check that a replica is current

1. Open the **Replica** tab.
2. Check that the state is `ready` and that the **Last copy** meter is green.
3. If the state is `failed` or `stale`, read the red message and the **Result** column of the **Copies** table.

### How to promote the replica

Promote only when the node holding the data is down and you know it will not come back soon.

1. Check that **Promote the replica** is enabled. The text beside it says "Its node is down: the Volume can carry on from this copy now."
2. Choose **Promote the replica**.
3. The console explains what happens: the Volume carries on from the copy taken some time ago. What was written on the old node since is lost. What still runs there writes to a copy that is dropped once the node is back.
4. Type the Volume's name and choose **Promote**.
5. A message says "pgdata carries on on n2". The Volume's tasks start on the replica's node, and a new replica is made.

The CLI does the same with `legion volume promote`.

### How to change or remove the replica

Use the [Protection](/docs/storage/volume-protection) tab. Untick **Keep a replica** to drop it, or change **Keep it on** to move it. A new node gets a whole copy, and the old copy is dropped.

## Permissions

| Action | Needs |
|---|---|
| See the tab | Any role in the Volume's namespace. |
| Promote the replica | The `edit` or `admin` role in the namespace, or cluster admin. |

The node's state comes from the node list. A user who cannot read nodes sees the node's state as "not known", and **Promote the replica** stays disabled.

## Troubleshooting

**"No copy yet: the first starts once a node can keep it."** The leader has not found a node for the copy. A replica node must be ready and active, have what Legion requires, and not be the node holding the data. Check the [Nodes](/k/Node) list.

**The state stays `failed`.** Read the message. A copy cut short (a dropped link, a restarted daemon) is resumed from where it stopped on the next attempt.

**The state is `stale`.** No copy has succeeded for three intervals. The data the Volume could lose grows with every minute. Fix the cause shown in the message.

**Failover shows Blocked.** Each reason is listed. A common one is a Service using the Volume without `onPartition: stop`. Set it from the [Protection](/docs/storage/volume-protection) tab.

**Every copy is whole.** A rollback removed the replica's base snapshot, or the data moved to another node. The next copy after a whole one sends only what changed.
