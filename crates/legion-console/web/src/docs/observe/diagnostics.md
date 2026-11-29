---
title: Diagnostics
summary: What legion doctor finds on every node, the fix for a pf setup that does not call Legion's rules shown for review, and the support bundle to send with a report of trouble.
pages: /diagnostics
order: 50
related: cluster/nodes, cluster/operations, network/network, observe/alerts
---
The Diagnostics page runs the host checks of `legion doctor` on every node at once, by asking each node's agent, and shows what each found: whether the node has what Legion requires (for example the kernel modules `pf`, `if_bridge`, `if_epair` and `if_wg`, pf's rules calling Legion's anchors, and the ZFS dataset Legion keeps its data in) and what it advises, and how to fix what is missing. Nothing on the nodes is changed from this page. Where pf is not set up to use Legion's rules, the page shows the exact change the fix would make, for you to review before you run it on the node.

The page also downloads a *support bundle*: a file with what someone helping you needs to know about the cluster, without its secrets.

## Opening it

Click **Diagnostics** in the **Observe** section of the side bar, or search for it with **Ctrl+K**. The nodes are asked as soon as the page opens.

## What it shows

### The controls

| Control | What it does |
|---|---|
| **Check again** | Asks every node again. It reads **Asking…** while the nodes answer. |
| **Download a support bundle** | Downloads the support bundle. |

The support bundle holds the cluster's objects without its Secrets, with environment values and anything else that could be secret masked, its alerts, the last hour's events and these findings. Read it before you send it to anyone.

### One section for each node

Each node has a heading with its name (a link to the node) and a tag:

| Tag | Meaning |
|---|---|
| **ready** (green) | Every required check passes. |
| **not ready** (red) | At least one required check fails. |
| **not asked** (red) | The node's agent could not be asked. The reason shows in place of the table. |

Under the heading, a table of checks:

| Column | What it is |
|---|---|
| **Finding** | The result, as `legion doctor` labels it. See below. |
| **Check** | The check's ID, for example `pf.anchors`. |
| **What was found** | What the check saw on the node. |
| **Fix** | What to do or run to meet it. |

| Finding | Colour | Meaning |
|---|---|---|
| **ok** | Green | The check is met. |
| **FAIL** | Red | A required check is not met. The node cannot work properly until it is. |
| **warn** | Amber | An advised check is not met. The node works, but something is missing or slower. |
| **unsupported** | Amber | An advised check that this host cannot meet. |
| **unknown** | Amber | The check could not tell. |

### The pf fix for review

When a node's `pf.anchors` check is not met (its `/etc/pf.conf` does not call Legion's anchors), a card **Review the fix for pf on …** shows under that node's table. It shows what `legion doctor --fix pf` would do to the node's pf configuration:

| What the card says | What it means |
|---|---|
| **Adds N lines to /etc/pf.conf, marked below; changes no line already there.** | The file as it would be, with each added line marked **+** and highlighted. A note may follow. |
| **… already calls Legion's anchors: pf has not loaded it yet.** | The file is right but pf has not loaded it. The fix loads it and has pf start at boot. |
| **… is left as it is: …** | The fix refuses to change this file, for the reason given, and shows the lines concerned. You must edit it by hand. |
| **Its pf configuration could not be read: …** | The agent could not read the file. |

For a change, the card also says what happens when you run the fix:

| Step | What happens |
|---|---|
| **First** | pf checks the new file (`pfctl -nf`). If it refuses it, nothing is written. |
| **The old file** | Kept as a copy beside it, named `/etc/pf.conf.legion-` and the time. |
| **Then** | pf is loaded, set to start at boot (`pf_enable=YES`) and given the new rules. |
| **The way back** | The command that puts the old file back and reloads pf. |

## Tasks

### How to check the nodes

1. Open **Diagnostics**. The nodes are asked at once.
2. Look for red **not ready** and **not asked** tags.
3. For each **FAIL** or **warn**, read **What was found** and do what **Fix** says on that node.
4. Click **Check again** to see the result.

### How to fix pf on a node

1. Read the **Review the fix for pf on …** card. Check the added lines.
2. Click **Copy** beside **Run on …, as root:** to copy `legion doctor --fix pf`.
3. On the node, as root, run the command. It shows the same change again and asks before it changes anything.
4. Back in the console, click **Check again**.

To undo it later, run the command shown under **The way back** on the node.

### How to send a support bundle

1. Click **Download a support bundle**.
2. Open the file and read it. Secrets are left out and likely secret values are masked, but check for anything else you do not want to share.
3. Attach it to your report.

## Permissions

Only the cluster admin can use this page. Other users see **Only the cluster admin diagnoses the nodes.** The page itself changes nothing on the nodes; fixes are run on the node, as root.

## Troubleshooting

| What you see | What it means |
|---|---|
| **not asked** and a reason | The node's agent did not answer: the node may be down, or cut off from the managers. See [Nodes](/docs/cluster/nodes). |
| An error under the buttons | The managers could not ask the nodes. Click **Check again**. |
| **No nodes.** | The cluster has no nodes to ask. |
| **unknown** findings | The agent could not tell, often because a tool it uses is missing or refused. Run `legion doctor` on the node for more detail. |
