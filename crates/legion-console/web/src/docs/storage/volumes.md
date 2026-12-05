---
title: Volumes
summary: Create, inspect, snapshot, move, back up, restore and delete the Volumes that keep your services' data.
pages: /volumes, /k/Volume, /k/Volume/*
order: 10
related: storage/volume-protection, storage/volume-replicas, storage/backup-targets, storage/disk, concepts/volume-replication, apps/services
---
A Volume keeps a service's data across restarts and moves. It is one of three kinds of storage:

- A **ZFS dataset or block zvol** on one node (driver `zfs`, the default). `volumeMode: filesystem` (default) creates a ZFS filesystem mounted into jail pods; `volumeMode: block` creates a ZFS `zvol` (with required `size`, optional `sparse: true` thin provisioning and `volblocksize` in `512B–128Ki`) attached to bhyve VM pods via `vm.disks` (`virtio-blk` or `nvme`). Both support snapshots, moves to other nodes, replicas, scheduled snapshots and backups.
- An **NFS export** (driver `nfs`), mounted on every node whose tasks use it. Tasks on any number of nodes can use it at once.
- An **iSCSI LUN** with a UFS file system (driver `iscsi`). One node at a time logs in to it while its tasks use it.

A fourth driver, `plugin`, hands the Volume to an executable in the node's plugin directory. You can only create it in YAML.

A Service uses a Volume in two ways. A pod volume with `volume: { name: pgdata }` mounts a Volume you made. In a stateful Service (`mode: stateful`), a pod volume with `claim: { size: 10Gi }` makes one Volume for each task. Legion names that Volume `<claim>-<service>-<ordinal>`: a claim `data` in Service `db` gives `data-db-0`, `data-db-1`, and so on. Legion keeps claimed Volumes when the Service shrinks or is deleted.

## Opening it

- In the side bar, choose **Storage and images**, then **Volumes**.
- Press `g` then `v`.
- Open the command palette and type `Volumes`.

The **Volumes** page (`/volumes`) is the main view. Each Volume also has its own page at `/k/Volume/<namespace>/<name>`. Open it from a Volume's name in any table. The generic list at `/k/Volume` shows the same Volumes in the layout every kind uses. To open it, choose **Volumes** in the breadcrumb of a Volume's page.

The pages show the namespace chosen in the side bar, or every namespace you may read.

## What it shows

### The Volumes page

The page begins with status tiles. A tile appears only when the console has data for it.

| Tile | What it says |
|---|---|
| **Storage health** | How many of the nodes' ZFS pools are `ONLINE`, and how many read, write or checksum errors they report. Only for users who can see nodes. |
| **Capacity** | The share of pool space in use across all nodes, with the used, total and free bytes. |
| **Pool verification** | Whether a scrub is running, whether any pool was never scrubbed, and whether the last scrub found errors. The note gives the age of the oldest scrub. You schedule scrubs on the node's page. |
| **Live I/O** | The bytes read and written per second, and the read and write IOPS, summed over every node's pool. |
| **Volumes** | How many Volumes there are, how many are in use, detached, have a replica, or are lost. |

**Pools by node** shows one card per node that reports its ZFS pool. Each card gives the used and free space and a meter. The meter turns amber at 75% and red at 90%. The cards update with every node heartbeat.

**Volumes (n)** is the inventory table. Filter it with the box above it. The filter matches the namespace and name, the node, the driver and the Services that mount the Volume. Click a column heading to sort by it.

| Column | What it shows |
|---|---|
| **Volume** | `namespace/name`, linked to the Volume's page. A red **lost** tag means the node holding the data was removed from the cluster. An amber **moving to n2, copying** tag means its data is moving to another node. It turns red when the last attempt failed; hover it for the reason. |
| **Driver** | `zfs`, `nfs`, `iscsi` or `plugin`. |
| **Node** | The node holding the data, or the node the spec asks for. `—` until a task first uses it. |
| **ZFS space / Quota** | For a ZFS Volume the node reports: used of total space, the percentage and a meter. Otherwise the `size` from the spec, or `—`. |
| **Mounted by** | Each Service whose pod mounts this Volume, linked to the Service: one naming it under `volume:`, or a stateful Service whose claim made it (`<claim>-<service>-<ordinal>`). **detached** when none does. |
| **Actions** | **Snapshots & Migrate** and **Backup** (ZFS only), and **Delete**. **Backup** is disabled until a task has used the Volume, and for a lost Volume: there is no data to back up. Its tooltip says why. |

Under the table is **Restore Volume from ZFS backup stream**, a form that uploads a backup file. See [How to restore a backup file](#how-to-restore-a-backup-file).

### The Volume's page

The top of the page shows the Volume's name, its namespace and these buttons:

- **Keep events open** opens the Volume's events in the workbench at the bottom of the screen.
- **Edit YAML** opens the Volume in [Apply YAML](/docs/create/apply).
- **Move**, with a node name field, moves the data to another node. It is disabled for an NFS, iSCSI or plugin Volume, whose data is not on a node.
- **Delete** deletes the Volume.

The tabs are:

| Tab | What it holds |
|---|---|
| **Details** | Notes on the Volume, a move of its data while one runs or has just ended (see [Following a move](#following-a-move)), then its facts: **Driver**, **Node** (linked to the node), **Size**, **Lost** (the node it was lost with), **Replica** (the replica's state, node and the time of the last copy), **Version**, **UID** and **Labels**. Empty facts are left out. |
| **Data** | For a ZFS Volume: snapshot schedules, ZFS snapshots, scheduled backups, a backup download and a restore form. See [The Data tab](#the-data-tab). |
| **Protection** | A form for the replica, snapshot schedules, backups and size. See [Protecting a Volume](/docs/storage/volume-protection). |
| **Replica** | Only for a Volume that keeps a replica, or kept one. See [Volume replicas](/docs/storage/volume-replicas). |
| **Events** | What happened to the Volume lately, newest first, followed live. |
| **YAML** | The whole object, including its status. A move in progress is under `status.migration`. |

The page follows the Volume live. If someone deletes it while you look, a red **deleted** tag replaces the buttons.

### Following a move

While a Volume's data moves, the **Details** tab begins with a card for the move:

- **Moving to n2**, from the node the data is on, with the phase as the Volume's status gives it. `copying` sends a full copy while the tasks run. `copied` means the copy is on the new node and the tasks stop next. `finishing` sends what changed since the copy, with the tasks stopped.
- If the last attempt failed, the reason, in red. Legion tries again, waiting longer after each failure.
- The stages as the leader follows them (`preparing`, `full-copy`, `stopping`, `switch-over`, `cleanup`), the current one outlined, how long the move has run and the bytes sent.

When the move ends, the card says **Moved to n2**, **Move to n2 called off** or **Move to n2 failed**, with when it ended, how long it took and why. It stays as long as the leader keeps the operation, an hour. While the old node still holds a copy of the data, the page says so: the leader drops it.

The same move is in the workbench's **Activity** tab.

### The Data tab

Only a ZFS Volume has snapshots, backups and restores from a backup file. For an NFS, iSCSI or plugin Volume the tab says that its data is kept where it is served, and that you snapshot, back up and restore it there. The managers refuse a backup of such a Volume, and a backup file is always of a ZFS Volume.

For a ZFS Volume the tab begins with two sections.

**Snapshot schedules** lists each schedule as "Every 1h, the last 24 kept". Beside each one is the last snapshot it took, how long ago, and how many it keeps. If the last attempt failed, the reason shows in red. "none taken yet" means the schedule has not run yet. Without schedules, the tab shows an example to put in the YAML. Change schedules on the **Protection** tab.

**ZFS snapshots** lists the Volume's snapshots, oldest first, with a search box. Each row has **Roll back**, **Copy to a new Volume** and **Delete**. Above the table, a field and **Take snapshot** make a new one, and **Refresh** reads the list again. Legion's own snapshots start with `legion-`. Of those, only the scheduled ones (`legion-auto-<every>-<time>`) are listed.

The tab then shows:

- **Scheduled backups**: the target, how often and how many are kept, when the last backup ran, and a table of the backups the target holds, newest first. Each backup has **Restore…**.
- **Backup**: **Download a backup** streams a backup file of the Volume to your browser. Until a task has used the Volume, or once it is lost, the tab says instead that there is no data to back up.
- **Restore**: a file field, a node field and **Restore**, which uploads a backup file.

### The generic list

The `/k/Volume` list shows **Name**, **Namespace**, **Driver**, **Node**, **Size**, **Lost**, **Moving** (the node its data moves to and the phase, while it moves) and **Replica**. The filter takes words, which match names, and labels as `key=value`, `key!=value` or `!key`. The count beside it reads "n of total, live".

Click the arrow before a name to open the row. It shows the Volume's **Snapshots** and what happened to it **Lately**. For a Volume that is not ZFS, not placed yet or lost, **Snapshots** says why it has none. Tick rows to act on them: the toolbar then offers **Delete** and **Clear**.

## Tasks

### How to create a Volume

1. On the Volumes page, choose **New Volume**.
2. Choose the **Namespace** and type a **Volume name**, for example `pgdata`.
3. Choose a **Storage driver**: **ZFS dataset (copy-on-write, snapshots, live migration)**, **NFSv4 shared export** or **iSCSI block LUN**.
4. For ZFS, choose **Volume mode**: **Filesystem dataset (jail pods)** (optional **Quota size** such as `10Gi`) or **Block zvol (bhyve VM disk)** (required **Volume size** such as `20Gi`, optional **Thin provisioned (sparse)** and **Block size** `512B–128Ki`), and optionally a node in **Pin to node**. With no node, the Volume is placed with the first task that uses it.
5. For NFS, type the **NFS server** and the **Export path**.
6. For iSCSI, type the **iSCSI portal** (`host:port`), the **Target IQN** and the **LUN** number.
7. Choose **Create Volume**. The page says "Created Volume namespace/name".

The same Volume in YAML, for [Apply YAML](/docs/create/apply):

```yaml
apiVersion: legion/v1
kind: Volume
metadata:
  name: pgdata
  namespace: shop
spec:
  driver: zfs
  size: 20Gi
```

An NFS Volume:

```yaml
apiVersion: legion/v1
kind: Volume
metadata:
  name: shared
  namespace: shop
spec:
  driver: nfs
  nfs:
    server: nas.internal
    path: /exports/shared
```

> **Tip:** A stateful Service makes its own Volumes from its claims. You do not create those here.

### How to take a snapshot

1. Open the Volume's page and choose the **Data** tab. You can also choose **Snapshots & Migrate** on the Volumes page.
2. Type a name in the snapshot name field, for example `pre-upgrade`. A name may not start with `legion-`.
3. Choose **Take snapshot**.

ZFS takes the snapshot at once, while the tasks run. Snapshots hold what changed since, so they count against the Volume's size.

### How to roll back to a snapshot

1. In the snapshot table, choose **Roll back** on the snapshot.
2. The console asks: "Roll pgdata back to @pre-upgrade? Newer data and newer snapshots on this dataset will be discarded." Confirm.

> **Important:** A rollback destroys every later snapshot, including scheduled ones and the base of the replica and of backups. The next replica copy and the next backup are then whole copies.

### How to copy a snapshot into a new Volume

1. On the **Data** tab, choose **Copy to a new Volume** on the snapshot.
2. A field appears with the name `<volume>-copy`. Change it if you like.
3. Choose **Copy**. The page says "Made Volume name from @snapshot".

The new Volume is on the same node. The original Volume does not change.

### How to delete a snapshot

1. Choose **Delete** on the snapshot.
2. Confirm "Delete snapshot @name from volume?".

### How to move a Volume to another node

A ZFS Volume's data can move to another node. Legion copies the data while the tasks run, stops the tasks, sends what changed, and starts the tasks on the new node.

1. On the Volume's page, type the node name in the field beside **Move**, and choose **Move**. You can also choose **Snapshots & Migrate** on the Volumes page, pick the node under **Cross-node live ZFS migration** and choose **Migrate dataset**.
2. The console asks "Move pgdata to n2? Its tasks stop while its data moves." Under the question it checks what the move would do: tasks that stop, the data that moves and its size, and anything that blocks the move. **Move** stays disabled while the check runs or something blocks it.
3. Confirm. The page says "pgdata moves to n2".

Follow the move on the Volume's **Details** tab (see [Following a move](#following-a-move)), or in the workbench's **Activity** tab. Both show each stage (`preparing`, `full-copy`, `stopping`, `switch-over`, `cleanup`) and the bytes sent. On the Volumes page, the row's **moving** tag says where it goes and the phase.

### How to download a backup

- On the Volumes page, choose **Backup** on a ZFS Volume.
- Or on the **Data** tab, choose **Download a backup**.

Only a ZFS Volume a task has used can be backed up. Back up an NFS, iSCSI or plugin Volume's data where it is kept.

The file is named `<namespace>-<name>-<time>.volume`. The backup is a snapshot taken while the tasks run. It is crash-consistent: an application whose files must agree, such as a database, recovers from it as from a power cut.

### How to restore a backup file

A backup file names the namespace and Volume it came from.

1. On the Volumes page, under **Restore Volume from ZFS backup stream**, choose the file, or drop it on the field.
2. Choose the target node. Cluster admins pick it from a list; other users type it.
3. Choose **Upload & Restore**. When the upload ends, the page says "restored namespace/name on node (n bytes)".

The Volume the backup names must not exist yet. On a Volume's **Data** tab, the **Restore** form does the same and asks first.

### How to restore a lost Volume

A Volume is **lost** when its node was removed from the cluster with the data on it. No task uses it until you restore it or delete it.

1. Open the Volume's **Data** tab. It says "Lost with its node: restore a backup into it on another node."
2. Choose a backup file and type the node to restore onto.
3. Choose **Restore into it** and confirm.

### How to restore from a backup target

1. On the **Data** tab, under **Scheduled backups**, choose **Restore…** on a backup.
2. Type the node to restore onto, and the name of the new Volume. It defaults to `<volume>-restored`.
3. Choose **Restore**.

The backup becomes a new Volume. The original stays as it is.

### How to delete a Volume

1. On the Volumes page, choose **Delete** on the row. On the Volume's page, choose **Delete** at the top.
2. The console asks you to type the Volume's name. Its data is destroyed.

On the Volumes page, **Delete** is disabled while a Service names the Volume. The API refuses the deletion while a task uses it. On the `/k/Volume` list, you can delete several chosen Volumes at once. The console then asks you to type how many you chose.

> **Note:** Deleting a Volume leaves its replica's dataset on the replica's node.

## Permissions

| Action | Needs |
|---|---|
| See Volumes, snapshots, events | Any role in the namespace. |
| Create, snapshot, roll back, copy, delete, move, restore | The `edit` or `admin` role in the Volume's namespace, or cluster admin. |
| See pool health, verification and the node list for moves | Cluster admin. |

When you may only look, buttons stay visible but disabled. Their tooltip says why, for example "your role in shop is view". **New Volume** and **Upload & Restore** need a write role in at least one namespace.

## Troubleshooting

**"No Volumes found in this scope."** No Volume is in the namespace chosen in the side bar. Choose another namespace, or create one.

**"Volume is not placed on a node yet."** or **"Snapshots become available once the Volume is placed on a node."** A ZFS Volume is placed when its first task starts, or when you set its node. Snapshots are possible only after that.

**"Volume node is lost; restore a backup first."** The node with the data was removed. See [How to restore a lost Volume](#how-to-restore-a-lost-volume).

**A stateful Service's Volume shows detached.** Its claim is for an ordinal the Service no longer has (it was scaled down): the Volume is kept, with its data, for when it is scaled up again. Delete it once you no longer need that data.

**Delete is disabled with "In use by a Service".** A Service's pod names the Volume, or a stateful Service's member uses it as its claim. Remove it from the Service, or scale the Service down, first.

**A move does not start.** The confirmation lists what blocks it, after "Blocks:". Fix that first. If the check could not run, it says "Not checked first:" and the reason.

**Space shows `—`.** The node has not reported the Volume's space yet, or the driver is not ZFS.

**A move says "The last attempt failed".** The reason follows, for example a node out of space. Legion tries again by itself, waiting longer each time. Fix the cause, or move the Volume elsewhere.

**"No data yet: no task has used it."** A ZFS Volume has no dataset until its first task starts: there is nothing to back up yet.
