---
title: Deploy from an image
summary: Make a jail or bhyve VM Service from an image with a form that writes its YAML as you fill it in.
pages: /deploy
order: 10
related: apps/services, create/apply, create/import, storage/images, storage/volumes, storage/volume-replicas
---
The Deploy page makes a Service from an image without writing YAML. You can deploy either a **FreeBSD/Linux jail container** or a **bhyve virtual machine** (`container.vm`). The YAML it becomes is shown beside the form as you type, and is what the console applies, as `legion apply` would. The form can also make a new Volume (`volumeMode: filesystem` for jails, or a ZFS `zvol` with `volumeMode: block` for bhyve VMs) and keep a replica of it on another node.

The form covers the common case: one container or VM, at most one port, one Volume. For anything else, start here and change the YAML further in [Apply YAML](/docs/create/apply).

## Opening it

- In the side bar, choose **Create** > **Deploy**. The address is `/deploy`.
- On the [Images](/docs/storage/images) page, deploy an image. The form opens with the image filled in, and a name made from the image's name.
- On an empty Services list, choose **Deploy one**.

## What it shows

The page has the form on one side and **What will be applied** on the other.

### The form

The form is in tabs (**Basic**, **Network**, **Environment** or **Cloud-init**, **Storage** or **VM disk**, plus **Resources** for jails). **Next** and **Back** buttons at the bottom move between them, named for the next and previous part. A dot on a tab marks that something on it is filled in.

| Tab | Field | What it does |
|---|---|---|
| **Basic** | **Workload** | Choose **Jail container** (default) or **bhyve VM**. A VM requires the namespace to allow `vm` (`security.allow: [vm]`). |
| | **Name** | The Service's name. Required. |
| | **Namespace** | The namespace to deploy in. Lists the namespaces you have a role in (for the cluster admin, every namespace). |
| | **Image** | The OCI image (for a VM, a disk image such as a FreeBSD or Linux cloud image). Required. |
| | **Replicas** | How many tasks to run. Default 1. |
| | **Command** | *(Jail)* Arguments replacing the image's command, one a line. Empty keeps the image's. |
| | **vCPUs / Guest memory / Boot** | *(bhyve VM)* Number of virtual CPUs, guest memory (e.g. `512Mi`, `2Gi`), and boot mode (**UEFI** or **FreeBSD**). |
| **Network** | **Container port** | The port the container or guest listens on. Empty: it listens on none. |
| | **Published on every node at** | A port on every node, through the routing mesh (`publish: ingress`). Empty: inside the cluster only. |
| | **Readiness probe** | **none**, **HTTP GET** or **TCP connect**, on the port. |
| | **Probe path** | For **HTTP GET**: the path to ask. Default `/`. |
| **Environment** | **Environment** | *(Jail)* Variables, `NAME=value` one a line. Lines starting with `#` are skipped. Drop a `.env` file on the field to fill it. |
| **Cloud-init** | **SSH authorized keys** | *(bhyve VM)* Public keys (one a line) written into a private tmpfs NoCloud `cidata` seed ISO attached at boot. |
| | **User-data Secret** | *(bhyve VM)* Optional Secret in the namespace holding cloud-init `user-data` (never written to ZFS). |
| | **Inline user-data** | *(bhyve VM)* Optional inline `#cloud-config` or script when no Secret is named. |
| **Storage** | **Mount a Volume at** | *(Jail)* The path to mount a Volume at, for example `/data`. Empty: no Volume. |
| | **Volume** | The Volume's name. Default the Service's name. |
| | **New Volume's size** | A size such as `1Gi` makes a new Volume. Empty uses a Volume that is there. |
| | **Copy to another node every** | For a new Volume: **never (no replica)**, **10 seconds**, **minute**, **5 minutes** or **hour**. |
| | **Failover** | With a replica: **manual: when its node is removed**, or **automatic: once its node is down and its tasks there stopped**. |
| **VM disk** | **Volume / New block Volume size** | *(bhyve VM)* Attaches a ZFS block Volume (`volumeMode: block`, `zvol`) via `vm.disks`. Give a size such as `10Gi` to create a new zvol, or name an existing block Volume. |
| | **Disk driver / Thin-provision** | *(bhyve VM)* Choose **virtio-blk** or **nvme**, and optionally thin-provision (`sparse: true`). Supports the same **Copy to another node** and **Failover** options as jail Volumes. |
| **Resources** | **Memory** | *(Jail)* Such as `256Mi`: the container's memory request and limit. Empty: no limit. |
| | **CPU** | *(Jail)* Such as `500m`: the container's CPU request. Empty: none asked for. |

### What will be applied

| Element | What it is |
|---|---|
| YAML | The objects the form describes, in the order they are applied: the new Volume first, if any, then the Service. While the form cannot describe them yet, the reason shows instead, for example `give the service a name.` |
| **Show changes** | Asks the server what applying would do (a dry run), and shows each object with `would be created` or `would be updated` and its diff. |
| **Deploy** | Applies the YAML. Each object is shown with its result and version, for example `created, version 1`. |
| **See {name} roll out** | After a deploy, opens the Service's page. |

### What the form writes

The form writes a `replicated` Service with one container named as the Service. A container port becomes a port named `main` on the container and on the Service's endpoint (`vip` mode). A published port adds `publish: ingress` with that `publishedPort`. A jail Volume is mounted as `data`; a VM block Volume (`driver: zfs`, `volumeMode: block`) is attached under `vm.disks`. An automatic failover also sets the pod's `onPartition: stop`.

```yaml
apiVersion: legion/v1
kind: Service
metadata:
  name: web
  namespace: shop
spec:
  mode: replicated
  replicas: 2
  pod:
    containers:
      - name: web
        image: registry.example/web:1
        ports:
          - name: main
            containerPort: 8080
        probes:
          readiness:
            http:
              path: /
              port: main
  endpoint:
    mode: vip
    ports:
      - name: main
        port: 8080
        targetPort: main
        publish: ingress
        publishedPort: 30080
```

## Tasks

### How to deploy a Service from an image

1. Open **Create** > **Deploy**.
2. On **Basic**, choose **Jail container** or **bhyve VM**, type the **Name** and **Image**, choose the **Namespace**, and set **Replicas** (plus **vCPUs**, **Guest memory**, and **Boot** for a VM).
3. Choose **Network** and give the **Container port** if the workload listens on one. To reach it from outside the cluster, give **Published on every node at**.
4. Fill in **Environment** / **Cloud-init**, **Storage** / **VM disk**, and **Resources** if you need them.
5. Read the YAML under **What will be applied**.
6. Choose **Show changes** to check it with the server.
7. Choose **Deploy**.
8. Choose **See {name} roll out** to follow the Service's tasks.

### How to give the Service a Volume

1. Choose the **Storage** tab (or **VM disk** for a bhyve VM).
2. For a jail, type the path in **Mount a Volume at**.
3. To use a Volume that is there, type its name in **Volume** and leave **New Volume's size** empty.
4. To make a new Volume, type a size in **New Volume's size**, such as `10Gi`. Its name is **Volume**, or the Service's name.

> **Important:** A Volume mounted by a Service of more than one replica is shared by its tasks. That is fine for files only read, and fatal for a database or VM disk, which cannot run twice over one data directory or block device. Keep **Replicas** at 1, or use a stateful Service with a claim per task in [Apply YAML](/apply).

### How to keep a copy of the Volume on another node

1. Make a new Volume, as above.
2. In **Copy to another node every**, choose how often it is copied.
3. Choose **Failover**, as the table below says.

| Failover | What happens when the Volume's node is lost |
|---|---|
| **manual** | A copy is kept on another node. Removing the lost node (`legion delete node`) carries the Volume on from the copy. |
| **automatic** | Its tasks stop where they are cut off from the cluster (`onPartition: stop`), so only one copy is ever written to. Once the node is down and its tasks there stopped, the Volume carries on from the copy on its own. |

Either way, what was written since the last copy is lost with the node. See [Volume replicas](/docs/storage/volume-replicas).

### How to fill in the environment from a file

1. Choose the **Environment** tab.
2. Drop a `.env` file on the **Environment** field. Its lines fill the field.

### How to start again

Choose **Start over** at the top. The form is emptied and its draft forgotten.

## Drafts

What you type is kept as a draft for this browser tab's session, so going to look at something else loses nothing. A dot beside **Deploy** in the side bar (**A draft is kept here**) marks that a draft is kept. The draft is kept in the browser's session storage: it is gone when the tab closes, and never sent anywhere.

The draft is forgotten when you deploy, when you choose **Start over**, or when the form is as blank. Opening the page with an image from the Images page starts a new form instead of the draft.

## Permissions

To deploy, you need the `edit` or `admin` role in the namespace chosen, or to be the cluster admin. Without it, **Show changes** and **Deploy** are disabled and the reason shows under them, for example `your role in shop is view.`

## Troubleshooting

| What you see | What it means |
|---|---|
| `give the service a name.` | **Name** is empty. |
| `choose a namespace.` | **Namespace** is empty. |
| `give an image.` | **Image** is empty. |
| `a VM needs at least 1 vCPU.` / `give the VM guest memory.` | Required VM sizing fields on **Basic** are empty. |
| `environment line {line}: write NAME=value.` | A line in **Environment** has no `=`, or starts with it. |
| `a probe needs the port the container listens on.` | A readiness probe is chosen but **Container port** is empty. |
| `publishing needs the port the container listens on.` | **Published on every node at** is set but **Container port** is empty. |
| `a replica is kept of a Volume made here: give its size.` | A replica is chosen for a Volume that is not new. |
| An error after **Deploy** | The server refused the YAML, for example a published port another Service holds, a namespace missing `security.allow: [vm]`, or a Volume that is not there. The message names the field. |
