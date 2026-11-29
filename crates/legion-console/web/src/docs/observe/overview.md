---
title: Overview
summary: The cluster's health in one word, a card for each thing it has, usage history, each node's share used, CARP addresses, Tasks that need attention, running Tasks and quotas.
pages: /
order: 10
related: observe/alerts, observe/availability, cluster/nodes, apps/tasks, config/quotas
---
The Overview is the console's home page. It answers "is anything wrong?" first, then shows what the cluster has and how much of it is used, then lists the Tasks that need a look. Everything on it updates by itself as the cluster changes.

## Opening it

Click **Overview** in the **Observe** section of the side bar, click **Legion** in the top bar, or press **g** then **o**.

## What it shows

The page has, from the top: a header, the health card, the status cards, **History**, and, where there is something to show, **Nodes**, **CARP virtual IPs**, **Needs attention**, **Running jail tasks** and **Quotas**.

### The header

| Element | What it is |
|---|---|
| **sampled** and a time | When the nodes' usage reports were last read. Hover over it for this explanation. |
| **Deploy** | Opens [Deploy](/docs/create/deploy). |

### The health card

The health card says in one word how the cluster is:

| Word | Colour | When |
|---|---|---|
| **Healthy** | Green | Every node is ready, a leader is elected and there are no alerts. The line under it reads **Every node ready, a leader elected, nothing to act on.** |
| **Degraded** | Amber | There is a warning alert, or a node is not ready. The line under it gives the count of alerts, or of nodes not ready. |
| **Unhealthy** | Red | No manager leads, or there is a critical alert. With no leader the line reads **No manager leads: the cluster takes no changes until a majority of managers reach each other.** |

Beside the word:

- **Quorum** says how many managers vote, how many make a quorum, and how many the cluster can lose, for example "3 managers, quorum 2, can lose 1". If managers are not ready, it adds how many.
- **Alerts** says how many are open, with a link to [Alerts](/alerts), or **none**.

When there are alerts, the card lists the first five, each with its severity and a link to what it is about. **All** and a count links to the rest.

### The status cards

Each card has a figure, a line saying what it means, and a link to where more is shown. Some cards have a meter: green under 75%, amber from 75%, red from 90%.

| Card | What it shows | Who sees it |
|---|---|---|
| **Nodes** | How many nodes are ready out of all of them, and the names of those not ready. Links to **All nodes**. | The cluster admin. |
| **Managers** | **Leader elected** or **No leader**, how many managers there are, the Raft term and the store version, and each manager's address with tags: **leader**, **learner** (not yet voting), **witness** (votes, runs no Tasks, never leads). For the cluster admin it links to **Operations**, and a witness has a **Remove** button: it asks for the witness's name typed, then takes it out of the managers, as `legion delete node NAME` does. | Everyone. |
| **Availability** | How many single points of failure were found: risks, warnings, or **No single point of failure**, with the first finding. Links to **What and how to fix** on [Availability](/docs/observe/availability). | Everyone, once the check has answered. |
| **Workloads** | How many Services there are, how many Tasks run, how many are in each other state, and how many Volumes. Red when a Task failed. Links to **Services**. | Everyone. |
| **CPU** | For the cluster admin: the share of the nodes' CPU for Tasks that Tasks use now, in cores. For others: the CPU the Tasks you can see use, in percent of one CPU. | Everyone. |
| **Memory** | For the cluster admin: the share of the nodes' memory for Tasks that Tasks use now. For others: the memory the Tasks you can see use. | Everyone. |
| **Storage** | How full the nodes' ZFS pools are. Links to **Volumes**. | Everyone, when the pools report space. |
| **Pool I/O** | Bytes read and written per second over every node's pool, and the operations per second. Links to **Disk usage**. | When there is I/O. |
| **Network** | Bytes received and sent per second over every node. Links to **Network**. | When there is traffic. |

### History

Charts of CPU, memory, ZFS pool use, network throughput and pool I/O over time, for the namespace chosen (or all you can see). The buttons beside the **History** heading choose how far back: 1 hour, 6 hours, 1 day, 7 days or 30 days. CPU is in percent of one CPU.

### Nodes

For the cluster admin, a card for each node: its name (a link to the node), its state, its role, its address, and its availability when it is not active (for example **drain** or **pause**). Meters show the CPU and memory its Tasks use and its ZFS space. Under them: how many Tasks run there, its load over 1, 5 and 15 minutes, and its network traffic (↓ received, ↑ sent).

### CARP virtual IPs

Shown when a namespace is chosen and its Services have load balancer addresses. One row for each address.

| Column | What it is |
|---|---|
| **Service** | The Service the address belongs to. |
| **Address** | The virtual IP. |
| **VHID** | The CARP virtual host ID. |
| **Nodes** | Each node taking part, with its CARP state (green for the one holding the address, **master**; amber for the others) and its skew. |

### Needs attention

The running Tasks that are **pending** or **failed**, failed first.

| Column | What it is |
|---|---|
| **Task** | The Task's namespace and name, a link to it. |
| **State** | **pending** or **failed**. |
| **Why** | The Task's message: why it waits or failed. |
| **Workbench** | **Logs** opens its logs in the workbench. |

### Running jail tasks

Every running Task, twelve to a page.

| Column | What it is |
|---|---|
| **Task** | The Task's namespace and name, a link to it. |
| **Service** | The Service it belongs to, or a dash. |
| **On node** | The node it runs on. |
| **Address** | Its IP address. |
| **Workbench** | **Logs** opens its logs in the workbench; **Shell** opens a shell in its jail. |

Each table has a search box with a count above it, column headings that sort when clicked, and page buttons under it when it is longer than a page.

### Quotas

Each quota of the namespace chosen, or of every namespace you see, with a bar of how much is used: amber from 75%, red from 90%. See [Quotas](/docs/config/quotas).

## Tasks

### How to find out why the cluster is not healthy

1. Read the line under the health word.
2. If it lists alerts, click one to go to what it is about, or click **Alerts** for all of them.
3. If it says nodes are not ready, look at the **Nodes** card or the node cards to see which.
4. If it says no manager leads, see [High availability](/docs/concepts/high-availability).

### How to look at a failing Task's logs

1. In **Needs attention**, find the Task. Type part of its name in the search box if the table is long.
2. Read **Why**.
3. Click **Logs**. The logs open in the workbench and stay open as you move to other pages.

### How to open a shell in a running Task

1. In **Running jail tasks**, find the Task.
2. Click **Shell**. A terminal opens in the workbench.

## Permissions

Anyone signed in can read the Overview. It shows the namespaces you may read. The **Nodes** card, the node cards and the cluster's share of CPU, memory and pool space need the cluster admin. **Shell** needs the `edit` or `admin` role in the Task's namespace; otherwise it is disabled, and hovering over it says why.

## Troubleshooting

| What you see | What it means |
|---|---|
| **Unhealthy** with **No manager leads** | A majority of the managers cannot reach each other. Running Tasks carry on, but nothing is placed, moved or changed. |
| The **Managers** card shows **…** or an error | The console has not yet heard the managers' status, or cannot. The error says why. |
| **No usage heard in the last hour: nothing ran, or the leader started since.** | The charts have no samples. Usage is kept by the leading manager; a new leader starts afresh. |
| **No tasks ran in … in the last …, so there is no CPU or memory to show.** | There were no Tasks in that time. Choose a longer range or another namespace. |
| **… has no quota.** or **No namespace you can see has a quota.** | No quota is set. |
| The node cards are missing | You are not the cluster admin, or no nodes are listed. |
| A **Not current** banner above the page | The live streams stopped; what you see may be out of date until they reconnect. |
