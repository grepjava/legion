---
title: High availability
summary: How managers keep the cluster's state with Raft, how a leader is elected and handed on, what a witness is, and how lost nodes are found and replaced.
order: 10
related: concepts/partitions, concepts/preferred-placement, concepts/replication, concepts/volume-replication, cluster/nodes, observe/availability
---
A highly available cluster loses any one machine, a manager or a worker, and carries on: every workload still serving, no data lost. Legion does most of it on its own. The rest is how the cluster is laid out, which the [Availability](/availability) page and `legion ha` check.

## Managers and Raft

Managers keep the cluster's state (every object) with Raft. A change is made once a majority of the voting managers has it. So a cluster survives losing a minority of its managers.

| Voting managers | May lose |
|---|---|
| 1 | none: while it is gone nothing is placed, moved or changed; running tasks carry on |
| 2 | none: one of two is not a majority |
| 3 | 1 |
| 5 | 2 |

An even number survives no more than the odd number below it.

One manager is the **leader**. It alone decides: it places tasks, judges nodes' heartbeats, runs failovers and writes every change. Other managers pass requests on to it.

Without a majority, nothing can be written: no changes through the API, no scheduling, no replacing tasks of lost nodes. Writes give up after 30 s, saying the write may still apply. Running tasks carry on, and agents keep trying.

### Learners

A manager joins as a **learner**: it receives the state but does not vote. It is made a voter once it has caught up. The Overview marks it `learner` until then.

### Witnesses

A **witness** is a manager that votes, so the quorum counts it, but runs no tasks and never stands for leader. It needs no ZFS, no pf and little memory: any small FreeBSD machine both managers reach. Two managers and a witness survive losing either manager.

```sh
legion join-token manager                                     # on a manager
legion join --witness --manager n1.example.org:7470 LGN-1-...  # on the witness
service legion start
```

- A witness has no Node, so it is not on the Nodes page. The Overview's **Managers** tile marks it `witness`.
- The managers open the connections to a witness; it opens none. So it may sit where it reaches no manager, such as a small server on the internet, as long as the managers reach it. Such a witness cannot serve clients: point the CLI, the console and agents at the full managers.
- A cluster needs two managers that may lead. Three voters of which only one is a full manager survive losing the witness, but not that manager.
- A witness whose machine is gone for good is removed by name: **Remove** beside it on the Overview's **Managers** card, or `legion delete node NAME`. Join its replacement first, so the cluster never drops to two voters.

## Elections

When the leader is lost, the others elect another once they stop hearing it:

- A follower waits a random 10 to 20 s.
- It refuses to vote while it still trusts the old leader's lease (20 s).
- So an election comes about 20 to 40 s after the leader went, as a vote can be split and stood again. Nothing is decided meanwhile; running tasks carry on. A node's agent answered by no leader asks the managers where leadership stands: while most of them have heard from no leader, no node is counted silent, so pods with `onPartition: stop` run on. Only a node cut off from most managers stops them, after 40 s.

A leader that stops cleanly (`service legion stop`, a reboot) does not leave the cluster to elect: it hands leadership on first, as below, to the manager furthest along, and stops about 21 s later. A restart (`service legion restart`) keeps leadership: the leader is back within its lease. Only a leader that crashes or loses power leaves an election to be held.

### A manager out of reach does not stand

A manager that cannot reach a majority of the voters, itself counted, does not stand for election. It tries to connect to each voter every 2 s, and stands again as soon as it reaches a majority. Without this, a manager cut off for hours stood every few seconds, a term higher each time, and on coming back made the healthy leader step down.

So a manager coming back after a long time away rejoins as a follower and does not unseat the leader.

### Handing leadership on

A leader stopping does this by itself. To choose the manager, or to have it done before the machine goes down, hand leadership to another manager: **Lead** on that manager's [Node](/docs/cluster/nodes) page, or `legion node lead NAME`. The leader goes quiet until every lease on it has run out (about 20 s), then asks the manager named to stand, which is elected. Nothing is placed or changed meanwhile; no node is marked down, and running tasks carry on. A witness cannot be named.

Leadership otherwise stays where the last election left it. To have one manager lead whenever it can, label its Node `legion.lead=true`. See [Preferred leader and primary](/docs/concepts/preferred-placement).

### Demoting or removing a manager

**Demote** and **Delete** on a manager's page are checked first. The confirmation says what the change leaves: an election if it leads (20 to 30 s with no leader), fewer than three voters, only one manager left that may lead. Leaving only witnesses is refused.

### A silent manager

A manager the leader has not heard from for 30 s raises the `manager-silent` alert: critical when the cluster can then lose no other manager, a warning while it can.

## Nodes that run tasks

Agents send a heartbeat every 2 s. The leader judges them:

| Silent for | Node state | What happens |
|---|---|---|
| 10 s (5 heartbeats) | `suspect` | Its tasks leave the services' endpoints, so no new connections reach them. It gets no new tasks. Nothing is replaced. |
| 40 s (20 heartbeats) | `down` | Its tasks are orphaned and replaced on other nodes. |

These times tolerate a stalling link, such as Wi-Fi, without failing workloads over.

A new leader counts nodes' silence only from when it took over. So it replaces the old leader's node's tasks no sooner than 40 s after the election: about a minute after the leader's machine was lost.

### Agents return to their own manager

A node's agent talks to one manager. When that manager restarts, the agent moves to another. Afterwards, on every heartbeat 30 s apart, it tries its own manager first (for 3 s at most), and stays once it answers. So a manager node's own agent does not keep reaching the cluster through another host.

## What makes workloads available

- **Stateless services** with two replicas or more, on different nodes, lose only open connections when a node goes. One replica is down until it starts elsewhere: 40 s at least. Keep replicas apart with `placement.antiAffinity`.
- **Global services** run on every node.
- **Clients** should use a load balancer address (`endpoint.loadBalancer`), which CARP moves to a ready node, not one node's published port.
- **Data** on a ZFS Volume is on one node. Keep a [replica](/docs/concepts/volume-replication) on another node, or [replicate the database](/docs/concepts/replication) itself.

## How it shows in the console

| Where | What |
|---|---|
| Top bar | `quorum` while there is a leader, `no leader` while there is none. Its tooltip: voting managers, term, store version. |
| [Overview](/) | The **Managers** tile: `Leader elected` or `No leader`, each manager tagged `leader`, `learner` or `witness`; the **Nodes** tile: how many are ready. |
| [Availability](/availability) | Every single point of failure, each with a **Fix**. |
| [Nodes](/k/Node) | Each node's state: `ready`, `suspect` or `down`. |
| [Alerts](/alerts) | `manager-silent`, `node-down` and the others. |
