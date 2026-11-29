---
title: Volume replication
summary: How a ZFS Volume keeps a copy of its data on another node, and how that copy takes over when the node holding the data is lost.
order: 40
related: storage/volume-replicas, storage/volume-protection, concepts/partitions, concepts/replication, concepts/high-availability
---
A ZFS Volume's data lives on one node. If that node is lost, so is the data, and whatever uses it waits. A **replica** keeps a copy of the data on another node, sent every so often with ZFS, and can take over when the node holding the data is lost.

What a replica can lose is what was written since its last copy: at most the interval between copies.

> **Note:** For a database, replicating the database itself loses less, and lets replicas serve reads. See [Database replication](/docs/concepts/replication). A member's claim may not have both.

## The replica spec

On a Volume, or on a stateful Service's claim:

```yaml
apiVersion: legion/v1
kind: Volume
metadata:
  name: data
  namespace: shop
spec:
  driver: zfs
  size: 10Gi
  replica:
    everySeconds: 30          # between copies; 300 by default, at least 10
    failover: automatic       # manual (the default) or automatic
    node: n2                  # where to keep it; unset, the leader picks one
```

```yaml
pod:
  onPartition: stop           # required for failover: automatic
  stopGracePeriod: 10s
  volumes:
    - name: data
      claim: { size: 10Gi, replica: { everySeconds: 30, failover: automatic } }
```

| Field | What it does |
|---|---|
| `everySeconds` | Seconds between copies: what may be lost with the node. 300 by default, at least 10. The console's form offers 10 s to an hour. |
| `failover` | `manual`: you hand the Volume over. `automatic`: the leader does, once it is safe. |
| `node` | The node keeping the copy. It may not be the node holding the data. |

Replicas are for ZFS Volumes only. NFS and iSCSI Volumes live off the nodes, as available as what serves them.

The easiest way to set one is the Volume's **Protection** tab. See [Volume protection](/docs/storage/volume-protection).

## How copies are sent

- The first copy is whole; later ones send only what changed.
- Sends are compressed as the pool stores the blocks.
- A copy cut short (a dropped link, a restarted daemon, a change of leader) is kept where it got to, and the next attempt sends only the rest.

## Replica states

| State | Meaning |
|---|---|
| `pending` | No copy yet. The first starts once a node can keep it. |
| `ready` | The last copy is recent. |
| `stale` | The last copy is three intervals old or more, whatever the attempts since. Raises `replica-stale`. |
| `failed` | Attempts are failing, before the copy is stale. The message says why. |

## Failover

### By hand

With `failover: manual`, the Volume waits with its node. To hand it to the replica:

- Select **Promote the replica** on the Volume's **Replica** tab, and type the Volume's name, or run `legion volume promote NAME`.
- Or remove the node holding the data (`legion delete node`, or **Delete** on the node's page), your word that it has stopped.

Promoting by hand is refused while the node may still be heard from (`ready` or `suspect`), and needs a copy of that node's data on a node ready and active. You answer for nothing writing to the old copy any more.

### On its own

With `failover: automatic`, the leader hands the Volume over only when nothing can still write to the old copy:

1. The node is `down`.
2. Every task there using the Volume has `onPartition: stop`, and has been orphaned for its stop grace period plus 5 s. By then its node's agent, or its container's supervisor, has stopped it.
3. The replica's node is ready and active, and its copy is of this node's data.

Then the Volume carries on from the replica's last copy, and its task starts there. `status.promoted` says from what copy and that it was automatic. Until then, the Replica tab says `Blocked` with each reason it would not fail over now.

A claim asking for automatic failover without `onPartition: stop` is refused.

### When the old node comes back

It starts nothing again for the Volume, and drops its old copy.

## How it shows in the console

| Where | What |
|---|---|
| The Volumes list | The **Replica** column: its state, the node keeping it, and when the last copy was taken (or `no copy yet`). |
| The Volume's **Replica** tab | The state, where it is kept, every how often, how it fails over, how far the last copy is toward stale, whether it would fail over now and why not, and the last ten copies. See [Volume replicas](/docs/storage/volume-replicas). |
| [Topology](/topology) | An arrow from the Volume to the node keeping its copy, and `copy on NODE` on its card. |
| [Availability](/availability) | `no-replica` for a Volume without one, `manual-failover` for one that fails over only by hand. |
| [Alerts](/alerts) | `replica-stale`. |
