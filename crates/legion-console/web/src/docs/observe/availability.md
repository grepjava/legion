---
title: Availability
summary: The cluster's single points of failure, what would stop or lose data if one machine were lost, and how to put each right from the page.
pages: /availability
order: 30
related: concepts/high-availability, storage/volume-protection, concepts/volume-replication, cluster/nodes, observe/alerts
---
The Availability page answers one question: if any one machine were lost, what would stop, or lose data? Each answer is a *finding*: a single point of failure, with what would happen and how to put it right. Many findings can be fixed from the page itself. The managers work the findings out from what they hold; it is the same check `legion ha` makes.

Unlike the Alerts page, this page does not change by itself. It is checked when you open it, when you choose another namespace, after you save a fix, and when you click **Check again**.

## Opening it

Click **Availability** in the **Observe** section of the side bar. The **Availability** card on the [Overview](/) shows the count of findings and links here with **What and how to fix**. An alert about a manager also links here.

## What it shows

### The scope

With a namespace chosen in the top bar, the page shows that namespace's findings and the cluster's own, and says **Namespace … and the cluster.** To see every namespace, choose **Every namespace** after it, or **All I can see** in the namespace selector; both do the same. With **All I can see**, it shows every namespace you may read.

### The cards

| Card | What it shows |
|---|---|
| **Managers** | How many managers vote, and how many of them are witnesses (or **No witness**). Green from three voting managers, red under three. |
| **Nodes running tasks** | How many nodes take Tasks. Green from two, red under two. Links to **All nodes**. |
| **Risks** | How many findings are risks: losing one machine stops something, or loses data. |
| **Warnings** | How many findings are warnings: it carries on, but slowly, by hand, or only for some clients. |

The **Managers** and **Nodes running tasks** cards show only when the report includes the managers.

### The findings

Risks come first, then warnings; the cluster's findings before those about objects.

| Column | What it is |
|---|---|
| **Severity** | **risk** (red) or **warning** (amber). |
| **About** | What the finding is about, for example `Service shop/web` or `Volume shop/data`, a link to its page; or **the cluster**. |
| **What would happen** | What losing one machine would do. |
| **How to put it right** | The change that removes the single point of failure. |
| **Fix** | Opens the fix under the row. Click **Close** to put it away. After **Save**, the fix closes, a message at the bottom of the screen says `Saved Service …`, and the page is checked again. |

If some findings are in namespaces you may not read, a line under the table says how many.

## The findings and their fixes

| Finding | Severity | What the Fix button offers |
|---|---|---|
| One manager | risk | The commands to join more managers or a witness. See [How to add a manager or a witness](#how-to-add-a-manager-or-a-witness). |
| Two managers: losing either leaves no quorum | risk | The same commands: add a third, a manager or a witness. |
| An even number of managers (four or more) | warning | The same commands. An odd number survives as many losses as one more would. |
| Only one manager may lead, the others being witnesses | risk | The same commands: join another full manager, without `--witness`. |
| Only one node runs tasks, or none is ready | risk | The commands to join another worker, and a **Nodes** button to make a drained or paused node active. |
| A Service with one replica | risk | A **Replicas** field, then **Review the change**. If its data is on a Volume it mounts, no field: see below. |
| All of a Service's tasks run on one node | warning | **Never two on one node (otherwise only preferred)**, then **Review the change**. |
| A Service published on every node's port, with no load balancer address | warning | **Load balancer address** and **CARP vhid (1 to 255)** fields, then **Review the change**. |
| A ZFS Volume whose data is on one node, with no replica | risk (warning if it is backed up) | **Add a replica**, which opens the Volume's **Protection** tab with a replica filled in. |
| A Volume whose replica takes over only by hand | warning | **Fail over on its own**, which opens the Volume's **Protection** tab with automatic failover filled in. |

Services that are stopped, paused, want no replicas, or run in global mode are not checked for replicas.

## Tasks

### How to fix a finding

1. Click **Fix** on the finding's row.
2. Fill in what the fix asks, if anything.
3. Click **Review the change**. The console asks the API what it would store, without storing it, and shows **What would change** as a diff, with notes on what the change does.
4. Click **Save** to make the change, or **Change it** to go back to the fields.
5. The page checks again. The finding goes once it is put right.

If the Service changed since the form read it, saving fails with **It changed meanwhile: review the change again.** Review it again and save.

### How to give a Service more replicas

For the finding "One replica: if its node is lost, it is down until it starts on another":

1. Click **Fix**.
2. In **Replicas**, enter 2 or more.
3. Click **Review the change**, check the diff, and click **Save**.

More Tasks start beside the one there is. Each needs its requests met on some node. If the Service scales on its own, the fix raises its least number of replicas instead.

A stateful Service (a database, for example) gives each replica its own data. A second replica helps only if the application replicates between them. See [Database replication](/docs/concepts/replication).

### When a Service's data is on a Volume

If a Service with one replica mounts a Volume, the fix offers no **Replicas** field. A second replica would share the Volume's data, and a database cannot survive two copies over one data directory. Keep it at 1. Instead:

1. Click **Protect Volume …** for each Volume it mounts. The Volume's **Protection** tab opens with a replica filled in.
2. Save the replica there. See [Volume protection](/docs/storage/volume-protection).
3. For no loss at all, run the application's own replication: a second Service with a Volume of its own.

### How to spread a Service's tasks over nodes

For "All its tasks run on node …":

1. Click **Fix**.
2. Leave **Never two on one node (otherwise only preferred)** clear to prefer other nodes: new Tasks go to other nodes where they can, and running ones stay. Tick it to require it: at most one Task per node, and Tasks beyond the number of nodes wait.
3. Click **Review the change**, then **Save**.

The fix adds the Service to its own `placement.antiAffinity`. See [Preferred placement](/docs/concepts/preferred-placement).

### How to give a published Service a load balancer address

For "Published on port … of every node":

1. Click **Fix**.
2. In **Load balancer address**, enter a free IPv4 address on the nodes' network, for example `192.168.1.250`.
3. In **CARP vhid (1 to 255)**, enter a CARP virtual host ID not used on that network.
4. Click **Review the change**, then **Save**.

The address is held by one ready node at a time and moved by CARP to another if that node is lost. **Review the change** stays disabled until the address is a valid IPv4 address.

### How to add a manager or a witness

The managers' fix shows commands to run on the machines. To add a manager or a witness:

1. On a manager, make a token: `legion join-token manager`.
2. On the new machine, join it. For a witness, on any small FreeBSD machine both managers reach: `legion join --witness --manager MANAGER:7470 TOKEN`, then `service legion start`. For a full manager, leave out `--witness`.

Or make a worker a full manager in place, its Tasks running on: `legion node promote NODE`.

For more workers, make a token with `legion join-token worker` and run `legion join --manager MANAGER:7470 TOKEN` on the new node. See [High availability](/docs/concepts/high-availability).

## Permissions

Anyone signed in can read the page; it shows the namespaces you may read. Fixing a Service needs the `edit` or `admin` role in its namespace; without it the fix shows why you may not, for example **your role in shop is view**. A Volume's fix opens its **Protection** tab, which has the same rule. The managers' and nodes' fixes are commands, run by the cluster admin on the machines.

## Troubleshooting

| What you see | What it means |
|---|---|
| **No single point of failure found.** | Losing any one machine stops nothing in what you see. |
| **Checking…** | The managers are working the report out. |
| An error under the header | The report could not be read. Click **Check again**. |
| **Reading it…** in a fix | The fix is reading the Service as it is now. |
| **Nothing would change.** | The Service already has what the fix would set. Click **Check again**. |
| A finding stays after **Save** | The change is saved but not yet in effect, for example new Tasks are still starting. Click **Check again** after a moment. |
