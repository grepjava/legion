---
title: Disk usage
summary: See what takes the space on each node's ZFS root, and reclaim space taken by unused images and build caches.
pages: /disk
order: 40
related: storage/volumes, storage/images, cluster/nodes
---
The **Disk usage** page shows, for each node, what holds the space under Legion's ZFS root: images, the tasks' root file systems, Volumes and the rest. It also shows the build store beside it. From here you can prune what no image uses.

## Opening it

- In the side bar, choose **Storage and images**, then **Disk usage**.
- Open the command palette and type `Disk usage`.

## What it shows

Each node's agent reports its disk every few seconds. The page updates as the reports arrive. It shows one card per node that keeps its data in ZFS.

Each card has:

- The node's name, linked to its page.
- A line such as "40 GiB of 100 GiB used (40%), 60 GiB free", and a meter. The meter changes colour above 80%.
- A table of what holds the space.
- **Volumes on n1 (n)**, a list you can open. It lists every Volume on the node, largest first, linked to its page, with its size.

The table has these rows:

| Held by | What it counts |
|---|---|
| **Images** | The OCI images in the node's store. Links to [Images](/images). Has **Prune unused images**. |
| **Tasks’ roots** | The root file systems of the node's tasks. |
| **Volumes** | The ZFS Volumes on the node. Links to [Volumes](/volumes). |
| **Other** | Everything else under the ZFS root: what the used space holds beyond the rows above. |
| **Build store (jailer, beside Legion’s)** | The store of the image builder on the node, if it has one. Has **Prune the build cache**. |

The **Used** column gives the bytes. The **Share** column gives each row's part of the node's used space.

## Tasks

### How to prune unused images on a node

1. Find the node's card.
2. On the **Images** row, choose **Prune unused images**.
3. Confirm "Remove the layers no image on n1 uses?".
4. The page says "Prune unused images on n1: done; the figures change with its next report."

This removes layers that no image uses. Images themselves stay. To remove an image, use the [Images](/docs/storage/images) page.

### How to prune the build cache on a node

1. On the **Build store** row, choose **Prune the build cache**.
2. Confirm "Remove the layers and cache no image in jailer’s store on n1 uses?".

### How to find the largest Volumes on a node

1. Open **Volumes on n1** under the node's table.
2. The list is sorted by size, largest first. Choose a Volume to open its page.

## Permissions

Only the cluster admin sees this page's figures. Other users see "Only the cluster admin sees the nodes’ disks."

## Troubleshooting

**"No node has reported its disk yet, or none keeps its data in ZFS."** No node has sent a report with ZFS space. Nodes without ZFS keep no figures here.

**The figures do not change after a prune.** They change with the node's next report, a few seconds later.

**Prune the build cache fails with "op must be pull, push, remove or prune".** The console's API gateway does not pass this operation on yet. Run `legion image prune --node n1 --builds` from the CLI instead.

**Other is large.** Other is the node's used space minus images, task roots and the Volumes it reports. Anything else under the ZFS root counts there. Look at the node's datasets with `zfs list` on the node to see what it is.
