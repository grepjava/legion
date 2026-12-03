# When a cluster splits

What Legion does when its nodes can't all reach each other, and what it
promises. This is the contract of [PLAN.md](../PLAN.md) phase 4. It starts
from the code as it is: each statement says whether a test shows it, and
where none does yet, it says so. The design behind it is in
[DESIGN.md](DESIGN.md) §3.2, §3.3, §3.7 and §6.7.

Legion fails open. A workload keeps running when the control plane can't
reach it, because surviving a control-plane outage is a stated goal. The
cost is that a workload can run twice for a while, once on each side of a
split. The cases are listed under [Running twice](#running-twice). A pod
that must never run twice says so, and fails closed instead: see
[Pods that must not run twice](#pods-that-must-not-run-twice).

## A worker cut off from the managers

**What the managers see.** Agents heartbeat every 2 s. Only the leader
judges them, and only from heartbeats it has heard itself or that other
managers forwarded to it:

| Silent for | Node state | What happens |
|---|---|---|
| 10 s (5 heartbeats) | `suspect` | Its tasks leave the services' endpoints, so other nodes stop sending them connections. It gets no new tasks. Nothing is replaced. |
| 40 s (20 heartbeats) | `down` | Its tasks are marked `orphaned` and told to stop, in one write, and their slots are filled elsewhere in the same controller pass. |

The leader checks once a second, so each time can be up to a second late. A
new leader marks nothing `down` until it has led for 40 s, and nothing
`suspect` before it has heard from the node. A leader that did not run for
a while (its VM paused, its host overrun: its once-a-second check more than
4 s late) counts silence from when it ran again, as for a new leader: the
nodes were not silent, it was not listening. Before, waking from a 14 s
stall, it marked a node `down` that then restarted for an upgrade, and the
node's pods were replaced instead of adopted.

Tested: `tasks_of_a_lost_node_move`, `a_global_task_stays_on_a_node_taking_no_new_ones`
and `lost_tasks_are_replaced_whatever_the_restart_policy` (the planner);
`tasks_survive_losing_a_node` and
`a_silent_node_loses_its_connections_before_its_tasks` (agents in a real
cluster, with the agent process stopped); and
`a_node_cut_off_runs_on_until_it_is_back` (an agent kept running, cut off
by a proxy that goes silent, as a split network does).

**What happens to its tasks, by kind:**

- **Replicated service:** each task is replaced on another node, with no
  delay beyond the 40 s and whatever the restart policy says.
- **Global service:** the task stays while the node is `suspect`. Once the
  node is `down`, its slot goes with it, and comes back with the node.
- **Job:** the task is retried elsewhere, and isn't counted as a failure.
- **A task bound to its volume** (a ZFS volume, an iSCSI one, or any other
  used by one node at a time): the replacement waits, `Pending` with "volume
  on another node", until the node comes back or is removed. The volume
  stays with the node, as only the node can say the device is free.
- **A task on a shared volume (NFS)** isn't bound, and is replaced elsewhere
  like any other.

**What the agent does.** Nothing, on its own account. It keeps running every
task it was last assigned, keeps its pf rules and WireGuard peers, and
retries a manager every 500 ms. No lease or timeout makes it stop: tested
by `a_node_cut_off_runs_on_until_it_is_back`, whose old pod runs on beside
its replacement. An agent
restarted while cut off starts reconciling only once it has a full set of
assignments from a manager, so its pods keep running meanwhile.

**When it's back.** The manager sends the agent its full set of assignments
on every connection, the orphaned tasks included, now with their desired
state `shutdown`. The agent stops those, and tears down any container that
no task of its own accounts for. A task is identified by its uid, and a
replacement is a new task with a new uid, so the old one is never started
again: an orphaned task is terminal, and the agent starts only tasks that
aren't. Tested: `tasks_survive_losing_a_node`.

Until it has stopped the old pod, the node reports the task as it is,
running, over `orphaned`, and the reason it was orphaned leaves its status.
The task stays told to stop, so it gets no connections, as endpoints take
only tasks told to run, and the service counts its replacement, not it.
Tested: `an_orphan_reported_running_by_its_returning_node_displaces_nothing`.

## Managers without a majority

A cluster keeps working while a majority of its managers can reach each
other. Without one, nothing can be written: no API, no scheduling, no
replacing tasks on down nodes, no autoscaling and no certificate renewals.
Writes give up after 30 s with an error saying the write may still apply.
Agents keep running their pods and retry. Tested: `minority_cannot_commit`
and `leader_loss_and_rejoin` (the store), and
`a_follower_cut_off_from_the_leader_opens_no_watch` (the API).

A leader cut off from the majority doesn't step down until it hears of a
newer term. Until then it keeps running the controller, the image resolver,
ACME, the volume migrator and the floating address. Their writes fail,
after 30 s each, and nothing is known to go wrong from that, but no test
shows it.

It does stop answering heartbeats. A leader answers one only if a majority
of managers confirmed it leads within the shortest election timeout (5 s
by default), the soonest the majority could elect another. Each period it
asks them, and asks again for a heartbeat if they haven't answered lately.
A follower forwards heartbeats to the leader, so one cut off from it
answers none either. So an agent whose only manager is cut off from the
majority knows it is cut off, as it would be from all of them. Tested:
`a_leader_cut_off_from_a_majority_answers_no_heartbeats`.

## Removing a node

`legion delete node NAME` is the operator's word that the node
has stopped. Legion has no fencing: it can't stop a node it can't reach, so
the word is taken on trust.

- Certificates the node was issued up to the removal are refused from then
  on, on calls and every 5 s on open streams. Tested:
  `a_removed_worker_stays_out_until_it_joins_again` and the two tests
  beside it.
- Its tasks are orphaned with "was removed", and replaced.
- A volume bound to it, used by one node at a time, is let go, and its
  tasks can start elsewhere. A ZFS move that had copied the volume to
  another node hands the volume to that node. Tested:
  `a_move_whose_old_node_is_removed_keeps_the_copy`.
- **The node's agent, if it is still running, keeps running its pods.** It
  takes the refusal as a lost connection and retries forever. Pods with
  `onPartition: stop` are the exception: refused, the agent hears from no
  manager, and stops them as it would cut off.

### Before removing a node that holds data

Removing a node lets its volumes used one node at a time start elsewhere
without the node having released them. If the node is in fact still
running, two pods can then write the same data: an iSCSI LUN attached on
two hosts, or a ZFS volume whose old copy keeps taking writes nobody will
read. Legion can't check this for you, so before `legion delete node` of a
node that is down, rather than drained:

1. List what it holds: `legion list volumes -A` shows each volume's
   node.
2. Make sure the node has stopped: power it off, or stop `legion` on it
   (`service legion stop`) and check that `jls` lists none of its pods.
   If you can't reach it, cut it off where you can, at its switch port or
   its storage target, before you go on.
3. Then delete the node. Its volumes go to the next tasks that need them.

A node you drained first has already released its volumes, and needs none
of this.

The removal is recorded before the Node is deleted, so the node can't come
back between the two writes. If the record's write fails without saying
whether it went through, Legion reads it back once the store is current: a
record that was written counts, so a removal that fails undoes it rather
than leave a node refused that is still in the cluster. A join's record of
a name is settled the same way. Tested:
`a_record_whose_reply_was_lost_counts_as_written`, with the reply lost on
purpose. Still open: a write that times out may commit after the read, and
nothing then undoes it.

## Running twice

Where an old copy of a workload and its replacement can run at once today:

1. **Any task of a node cut off, but still running:** a replicated or
   global service's, or a Job's, from 40 s after the split until the node
   is back. Both copies serve whoever can reach them. Tested:
   `a_node_cut_off_runs_on_until_it_is_back`.
2. **A task on a shared (NFS) volume**, the same way, with both copies
   writing the same files.
3. **A removed node that is in fact still running**, for as long as it
   runs. Removal is not fencing.
4. **A node whose agent reaches only a cut-off manager.** Assignments are
   served from each manager's own copy of the store, so that agent keeps
   what that copy says, and can't learn that its tasks were replaced. Its
   heartbeats go unanswered, so pods with `onPartition: stop` stop, as on
   any node cut off.

5. **A node whose daemon died but whose pods run on** (pods outlive the
   daemon, so that it can be restarted or upgraded under them): after
   40 s it looks like a node cut off, and its pods run on beside their
   replacements, but for `onPartition: stop` pods: their supervisors stop
   them once the agent's lease runs out (self-fencing, above), so those
   don't run twice, and a Volume with `failover: automatic` is handed over
   only once they have stopped.

A task bound to a volume used by one node at a time doesn't run twice
during a split: its replacement waits for the volume, unless the volume's
replica takes over (below).

## Pods that must not run twice

```yaml
pod:
  onPartition: stop        # the default is run
  stopGracePeriod: 10s
  containers: [...]
```

A pod with `onPartition: stop` fails closed. Its node's agent stops it once
the managers haven't answered a heartbeat for as long as the leader takes
to mark the node down: 20 heartbeat periods, 40 s by default, as the
leader says in each heartbeat's answer (a manager from before says
nothing and counted 8), counted from when the agent sent the last
heartbeat that was answered, so never later than the leader counts. It was
8 periods (16 s) until 2026-11-29, when a home LAN's Wi-Fi stalls of 20 s
and more stopped a database and failed it over twice in an afternoon. The managers replace it only once its stop grace
period and 5 s more have passed since they orphaned it. So the old pod is
gone before its replacement is placed, as long as the two clocks run at
the same rate. Cut off, such a pod doesn't run at all, which is the price:
a node cut off from the managers but serving its clients stops serving
them.

**The leader lost (since 2026-12-03).** With the leader gone (a crash, a
power cut), the other managers have none for 20 to 40 s: each waits out
the old leader's lease (20 s), then stands, sometimes more than once. No
heartbeat is answered meanwhile, so an agent counting only from its last
answer stopped its pods as a new leader was being elected: on 2026-12-03 a
database's replica, on a node that never lost the cluster, 2 s before one
was. So a leader counts a node's silence only while a majority of the
managers confirmed it within its lease (10 s), and anew from each moment
it finds itself unconfirmed; and every manager notes when it last heard
from a leader (took its log or heartbeat, or, leading, was confirmed). An
agent answered by no leader for 10 s asks every manager where leadership
stands (`Dispatcher.Standing`), every 2 s. When a majority of the voters
answers, none having heard from a leader for that lease and 5 s more, no
leader can be confirmed yet (any majority confirming one shares a manager
with them), and each has found itself unconfirmed since: none counts the
node's silence from before a tick (1 s) before they answered. The agent
takes their answer as an answered heartbeat, 2 s back, and renews its lease
(below) to match. So its pods run on while the managers elect a leader, and
the new leader counts from when it first finds itself confirmed. An agent
cut off from a majority learns nothing and stops them as before, and one
whose managers hear from a leader (it alone is cut off from it) as well. A
leader that stops cleanly hands leadership on first ([HA](HA.md)), so the
cluster is without one only when it is lost. Tested:
`a_majority_hearing_from_no_leader_puts_off_when_silence_counts` (the
agent's rule) and `a_pod_that_must_not_run_twice_outlives_its_leader_lost`
(lab: the leader's daemon killed, such a pod on another node running on
through the election).

A stop doesn't wait for the managers: a status report under way gives way
to it, and is sent again once they answer. Tested:
`a_task_that_must_not_run_twice_is_replaced_after_its_node_stopped_it`
(the planner) and `a_pod_that_must_not_run_twice_stops_before_it_is_replaced`
(agents in a real cluster, cut off by a silent link).

**Without the agent (self-fencing, since 2026-11-23).** Pods outlive the
daemon, so that it can be restarted or upgraded under them; a daemon that
dies leaves no agent to stop them. So the stop does not rest on the agent
alone. Each time the managers answer a heartbeat, the agent renews a lease
(`legion_runtime::fence`): the moment, on the system's monotonic clock,
counted as above, past which they will have marked the node down. Each
container of such a pod carries the lease's path, and its supervisor
(`legion jail-shim`, one per container, which outlives the daemon) reads
the lease every second; once it has run out, the supervisor sends the
container its stop signal, writes why to the container's log, and kills it
once its stop timeout has passed. A lease that can't be read stops nothing;
setting the time of day moves nothing, the monotonic clock being apart
from it. A daemon restarted within the 40 s renews the lease before it runs
out, so an upgrade still adopts these pods; a daemon down longer has its
node marked down anyway, and the pods replaced. Tested:
`a_fenced_container_stops_once_its_lease_runs_out_then_is_killed` (the
supervisor's rule), the lease checked in
`a_pod_that_must_not_run_twice_stops_before_it_is_replaced`, and
`a_pod_that_must_not_run_twice_stops_when_the_daemon_dies` (lab: a daemon
killed with SIGKILL, such a pod stopped by its supervisor after 12 s and
before 45 s, another pod left running and adopted).

A new leader starts the wait anew when it first sees the orphaned task,
which only makes it longer. Not covered: an agent from before v0.1.15
doesn't stop such a pod, so its replacement runs beside it, as with any
other pod.

## A volume handed to its replica

A ZFS volume can keep a replica on another node, copied every
`everySeconds` (DESIGN.md, Volume replicas). By default the replica takes
over only when the operator removes the node holding the data, the word
that it has stopped. With `failover: automatic` the leader does it on its
own, but only when nothing can still write to the old copy:

```yaml
pod:
  onPartition: stop
  stopGracePeriod: 10s
  volumes:
    - name: data
      claim: { size: 10Gi, replica: { everySeconds: 30, failover: automatic } }
```

Once the node is down and every task there using the volume is one that
must not run twice, orphaned for its stop grace period and 5 s more (the
same wait as before its replacement starts, above), the volume carries on
from the replica's last copy and its task starts there. What was written
after that copy is lost, at most `everySeconds` of it; `status.promoted`
says from what copy and that it was automatic. A claim asking for it
without `onPartition: stop` is refused. A task that runs on when cut off,
or one not yet orphaned, keeps the volume where it is, as does a replica
of data that moved since or one on a node not ready and active. The node,
once back, starts nothing again and drops its old copy. Tested:
`a_volume_fails_over_to_its_replica_once_its_node_has_stopped_writing`
and `a_volume_does_not_fail_over_while_anything_may_write_to_it` (the
planner), `a_replicated_volume_fails_over_on_its_own_when_its_node_is_cut_off`
(agents in a real cluster, cut off by a silent link).

By hand, `legion volume promote NAME` (or the console's Promote on the
Volume's Replica tab, the name typed) hands a volume whose node is down to
its replica at once, whatever its tasks' `onPartition`: the operator
answers for nothing writing there any more. It is refused while the node
may still be heard from (ready or suspect), and needs a copy of that
node's data on a node ready and active; `status.promoted` names who did
it. Until then the volume says what it is waiting for: its replica's
`state` (`pending`, `ready`, `stale` once the last copy is three intervals
old, whatever the attempts since, `failed` while attempts fail before
that; the message says why they do), the copy under way, its last ten copies, and, for
`failover: automatic`, `blocked` with each reason it would not fail over
now (a task that runs on when cut off, no copy of this node's data yet,
the replica's node not ready and active). A stale replica raises the
`replica-stale` alert.

## A volume an orphaned task used

An orphaned task's pod may still be running on its node, so a volume used
one node at a time that the task used stays held by it until the node says
the task stopped, or is removed. Until then no other task using the volume
is placed (`volume held by an orphaned task`), and a ZFS move of it doesn't
take its last step, as the pod may still be writing. Without this, a node
coming back could start the next task on the volume before it had stopped
the old pod, and a move whose task was cut off before it was seen to stop
would send its last increment without the pod's latest writes.

A node coming back says so either way. If it still has a worker for the
task, the worker stops the pod and reports `shutdown`. If it has none, for
example after its agent restarted, it removes whatever is left and reports
`shutdown` with "not running on its node once back". An agent from before
v0.1.15 doesn't do the second, so a volume it held waits until the node is
removed. Tested: `tasks_go_where_their_volume_is` and
`a_move_waits_for_a_task_orphaned_before_it_was_seen_to_stop` (the
planner), and `tasks_survive_losing_a_node` (agents in a real cluster).

## Not yet known

Nothing found in the code is unaccounted for. What isn't tested on several
managers at once is the whole path: agents attached to a cut-off manager,
and a new leader replacing their tasks. The parts are tested on their own:
a cut-off leader answers no heartbeats, an agent whose heartbeats go
unanswered stops its pods that must not run twice, and the managers wait
before replacing them.

## What comes next

PLAN.md phase 4 turns this into tests and decisions:

- Fault injection for asymmetric partitions and stale assignments, for the
  cases above that no test shows yet.
- Decision 3, taken as recommended: fail-open stays the default, and
  `onPartition: stop` is the opt-in fail-closed mode, above.
- Exclusive storage moves only on a confirmed release, or on removal, which
  the operator states means the node has stopped.
