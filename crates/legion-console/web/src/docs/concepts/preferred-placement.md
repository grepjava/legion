---
title: Preferred leader and primary
summary: Have leadership return to one manager, and a replicated database's primary return to one member, after a failover moved them away.
order: 50
related: concepts/high-availability, concepts/replication, cluster/nodes, cluster/operations
---
A failover moves the leader to another manager, or a database's primary to another member, and there it stays. After the machine meant to lead restarts (a deploy, a reboot), another one goes on leading for good. Two labels say where you want them, and Legion hands them back once that is safe:

| Label | On | Hands back |
|---|---|---|
| `legion.lead=true` | A manager's Node | Raft leadership, to that manager. |
| `legion.primary: "<ordinal>"` | A replicated Service | The primary, to that member. |

Both are labels, not fields. Managers from before ignore them, so setting them never breaks a rolling upgrade.

## A preferred leader

Label the Node of the manager that should lead:

```sh
legion node label n1 legion.lead=true
```

Or open the node's page in the console, type `legion.lead=true` under **Labels** and select **Add**.

### How it works

- Every 15 s, the leader looks for preferred managers.
- If the leader is preferred itself, nothing happens.
- Otherwise it takes the first preferred manager by name that is ready, a voter, not a witness, and caught up with the log.
- Once that manager has been so for 60 s, the leader hands leadership to it, as **Lead** does: it goes quiet until its lease runs out (about 20 s), then the preferred manager is elected. Nothing is placed or changed meanwhile; no node is marked down, and running tasks carry on.
- A handover that fails is tried again after 5 minutes.

The minute's wait means a manager back from a restart settles first, and one that comes and goes never takes over.

A witness never leads, labelled or not.

### How to stop preferring a manager

Remove the label: **×** beside it on the node's page, or `legion node label n1 legion.lead-`.

## A preferred primary

Label a replicated Service with the ordinal of the member that should be primary:

```yaml
apiVersion: legion/v1
kind: Service
metadata:
  name: pg
  namespace: data
  labels:
    legion.primary: "0"
spec:
  mode: stateful
  replicas: 2
  replication:
    plugin: postgres
    # ...
```

Or open the Service's page, type `legion.primary=0` under **Labels** and select **Add**.

### How it works

- The member must be a healthy replica, streaming from a healthy primary, and within 16 MiB of it: never while it is further behind. The switchover then waits for it to hold everything the primary wrote.
- Once it has been so for 60 s, the leader starts a planned switchover to it, as `legion replication switchover --to` would. Writes fail for the few seconds the switchover takes; nothing committed is lost.
- No switchover starts while another change of primary is under way.
- A new leader counts the 60 s anew.

A label naming an ordinal that is not a member, or the member that is already primary, does nothing.

### How it shows

On the Service's **Replication** tab, the switchover shows as a change under way, then as the **Last change**, with the reason `pg-0 is the preferred primary (legion.primary)`. The **Primary** card names the member again.

### How to stop preferring a member

Remove the label from the Service. The primary then stays wherever the next failover leaves it.

## Permissions

- Labelling a Node takes the cluster admin, as Nodes are cluster-wide.
- Labelling a Service takes `edit` in its namespace.

## When to use them

- Use `legion.lead=true` on the manager with the best link and the most room, so the leader is there whenever it is up. It also helps before an upgrade: leadership comes back by itself after the machine restarts.
- Use `legion.primary` when one member's node is better placed for writes (faster disks, closer to the clients), so the primary returns there after a failover.
