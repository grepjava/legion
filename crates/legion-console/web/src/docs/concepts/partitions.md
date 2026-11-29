---
title: When a cluster splits
summary: What Legion does when nodes cannot reach the managers, when managers lose their majority, and how pods that must not run twice are stopped.
order: 20
related: concepts/high-availability, concepts/volume-replication, concepts/replication, cluster/nodes
---
A network can split: a node cut off from the managers, managers cut off from each other. Legion **fails open**: a workload keeps running when the control plane cannot reach it. The cost is that a workload can run twice for a while, once on each side of a split.

A pod that must never run twice says so with `onPartition: stop`, and **fails closed** instead: it stops on its own when its node is cut off.

## A node cut off from the managers

### What the managers see

| Silent for | Node state | What happens |
|---|---|---|
| 10 s | `suspect` | Its tasks leave the services' endpoints. It gets no new tasks. Nothing is replaced. |
| 40 s | `down` | Its tasks are marked `orphaned` and told to stop, and their slots are filled elsewhere. |

The leader checks once a second. A new leader marks nothing `down` until it has led for 40 s. A leader that did not run for a while (its machine paused or overloaded) counts silence from when it ran again: the nodes were not silent, it was not listening.

### What happens to its tasks

| Kind of task | What happens once the node is down |
|---|---|
| Replicated service | Each task is replaced on another node. |
| Global service | It stays while the node is `suspect`. Once the node is `down` its slot goes with it, and comes back with the node. |
| Job | It is retried elsewhere, not counted as a failure. |
| Task bound to its Volume (ZFS, iSCSI) | Its replacement waits, `Pending` with "volume on another node", until the node is back or removed, unless the Volume's replica takes over. |
| Task on a shared Volume (NFS) | It is replaced like any other. |

### What the agent does

On its own account, nothing. It keeps running every task it was last given, keeps its pf rules and mesh peers, and tries a manager every 500 ms.

### When it is back

The manager sends it its full set of tasks, the orphaned ones now told to stop. The agent stops those. A replacement is a new task with a new identity, so an orphaned task is never started again.

## Managers without a majority

A cluster keeps working while a majority of its managers reach each other. Without one, nothing can be written: no API changes, no scheduling, no replacing tasks on down nodes, no certificate renewals. Writes give up after 30 s, saying the write may still apply. Agents keep running their pods.

A leader cut off from the majority stops answering heartbeats, so its agents know they are cut off, as from all managers.

## Pods that must not run twice

```yaml
pod:
  onPartition: stop        # the default is run
  stopGracePeriod: 10s
  containers: [...]
```

A pod with `onPartition: stop` fails closed:

1. Its node's agent stops it once the managers have not answered a heartbeat for as long as the leader takes to mark the node down: 40 s.
2. The managers replace it only once its stop grace period and 5 s more have passed since they orphaned it.
3. So the old pod is gone before its replacement is placed.

The price: cut off, such a pod does not run at all, even if it could still serve the clients on its side.

### Self-fencing

Pods outlive the daemon, so it can be restarted or upgraded under them. A daemon that dies leaves no agent to stop them, so the stop does not rest on the agent alone. Each time the managers answer a heartbeat, the agent renews a lease. Each container of an `onPartition: stop` pod has a supervisor, which outlives the daemon and reads the lease every second. Once the lease has run out, the supervisor stops the container, writes why to its log, and kills it once its stop timeout has passed.

A daemon restarted within the 40 s renews the lease in time, so an upgrade still adopts these pods.

## Removing a node

`legion delete node NAME`, or **Delete** on the node's page, is your word that the node has stopped. Legion has no power switch over it, so the word is taken on trust:

- The node's certificates are refused from then on.
- Its tasks are orphaned with "was removed", and replaced.
- A Volume bound to it is let go, and its tasks can start elsewhere.
- If the node is in fact still running, its agent keeps running its pods, except those with `onPartition: stop`.

> **Important:** Before removing a node that is down rather than drained, make sure it has stopped: power it off, or stop `legion` on it and check that `jls` lists none of its pods. Otherwise two pods may write the same data. A drained node has already released its Volumes and needs none of this.

## Where a workload can run twice

1. Any task of a node cut off but still running, from 40 s after the split until the node is back.
2. A task on a shared (NFS) Volume, the same way, both copies writing the same files.
3. A removed node that is in fact still running.
4. A node whose agent reaches only a cut-off manager.
5. A node whose daemon died but whose pods run on, except `onPartition: stop` pods, which their supervisors stop.

A task bound to a Volume used by one node at a time does not run twice: its replacement waits for the Volume.

## A Volume handed to its replica

A ZFS Volume can keep a replica on another node. With `failover: automatic`, the leader hands the Volume to its replica only when nothing can still write to the old copy: once the node is down and every task there using the Volume has `onPartition: stop` and has been orphaned for its stop grace period plus 5 s. See [Volume replication](/docs/concepts/volume-replication).

## How it shows in the console

- **Nodes**: the node's state, `suspect` or `down`.
- **Tasks**: an orphaned task's state, and its replacement on another node.
- **A Service's details**: its tasks, old and new.
- **Alerts**: `node-down`.
