---
title: Namespaces
summary: Divide the cluster into namespaces, each with its own objects, access, network isolation, quota and allowed jail loosenings.
pages: /k/Namespace, /k/Namespace/*
order: 30
related: config/quotas, config/access, network/network-policies
---
A namespace groups a team's or an application's objects: its Services, Jobs, Volumes, Secrets, Configs, Routes, NetworkPolicies and RoleBindings. Names are unique within a namespace, rights are given per namespace, and a namespace's tasks are by default reachable only from its own tasks.

A `Namespace` object holds what applies to the whole namespace:

- **Isolation**: which tasks may reach its tasks without a NetworkPolicy.
- **Quota**: how much its tasks and Volumes may take. See [Quotas](/docs/config/quotas).
- **Security**: which loosenings of the jail its containers may use.

Namespaces are cluster-scoped, so only the cluster admin creates, changes or deletes them. The namespace `legion-system` is reserved for Legion and never listed.

## Opening it

- In the side bar, open **Cluster** and choose **Namespaces**. The **Cluster** section is shown only to the cluster admin.
- Or press Ctrl+K and type `Namespaces`.
- To open one, select its name. Its page is `/k/Namespace/_/<name>`.

The namespace picker at the top of every page is not this list: it chooses which namespace the console shows. For the admin it lists the Namespace objects; for a user it lists the namespaces where they have a role. **All I can see** shows every one of them at once.

> **Tip:** The side bar's **Namespaces** switch shows the cluster as a tree, by namespace.

## What it shows

### The list

| Column | What it is |
|---|---|
| **Name** | The namespace. Select it to open its page. |

There is no namespace column: Namespaces are cluster-scoped.

### A Namespace's page

| View | What it shows |
|---|---|
| **Details** | Version and generation, UID, labels, and notes written on it. |
| **Quota** | Each resource its quota limits, with a bar and `used of limit (percent)`. See [Quotas](/docs/config/quotas). |
| **YAML** | The whole object, with its spec. |

## The spec

```yaml
apiVersion: legion/v1
kind: Namespace
metadata:
  name: shop
spec:
  isolation: namespace        # namespace (the default), open or locked
  quota:
    cpu: "4"
    memory: 8Gi
    tasks: 20
    volumes: 5
    storage: 100Gi
  security:
    allow: [sysvipc]
```

### Isolation

| Value | Which tasks may reach this namespace's tasks without a policy |
|---|---|
| `namespace` | Tasks of the same namespace. The default. |
| `open` | Every task in the cluster. |
| `locked` | None: only what NetworkPolicies allow. |

The nodes themselves (probes, published ports) always may. See [Network policies](/docs/network/network-policies).

### Security

`security.allow` lists what the namespace's containers may loosen in their jails. A Service asking for something its namespace does not allow is refused, and says why.

| Value | Allows |
|---|---|
| `rawSockets` | Raw sockets (ping, some network tools). |
| `chflags` | Changing file flags. |
| `mlock` | Locking memory. |
| `sysvipc` | System V IPC (needed by some databases). |
| `securelevel` | A `securelevel` below 2. |
| `enforceStatfs` | `enforceStatfs: 1`. |
| `vm` | bhyve virtual machines. bhyve runs on the host, outside any jail. |
| `nfsVolumes` | Volumes the host mounts over NFS. |
| `iscsiVolumes` | Volumes the host mounts from an iSCSI LUN. |
| `pluginVolumes` | Volumes an operator's plugin makes. |

> **Note:** VM pods need `vm` in their namespace's `security.allow`. A Service with a VM container is refused until its namespace allows it; VM tasks already running carry on.

## Tasks

### How to create a namespace

1. Open [Apply YAML](/apply).
2. Write the Namespace, as above. A bare one needs only its name:

```yaml
apiVersion: legion/v1
kind: Namespace
metadata:
  name: shop
```

3. Apply it.

Then give people access with RoleBindings in it. See [Access and roles](/docs/config/access).

### How to set or change a quota, isolation or security

1. Open the Namespace's page and select **Edit YAML**.
2. Change `spec.quota`, `spec.isolation` or `spec.security` and apply.

A tighter quota or security setting holds for what comes next. The **Quota** view shows the new limits at once.

### How to delete a namespace

1. Open its page and select **Delete**.
2. The confirmation says `Its isolation, quota and what its pods may do go back to the defaults. What is in it stays: delete that first if it should go.` Type the namespace's name to go on.

To delete several, choose their rows in the list and select **Delete**; the confirmation asks for the number of namespaces typed.

> **Important:** Deleting cannot be undone. Check what the namespace holds first: choose it in the namespace picker and look at its Services and Volumes.

### How to add a label or a note

On **Details**, add a label with **New label** (`key=value`) and **Add**, or write a note with **Add a note**.

## Permissions

Only the cluster admin may list, read, create, change or delete Namespace objects. A user who opens `/k/Namespace` is refused (`user NAME may not read Namespaces: they are cluster-scoped`). A user still works in the namespaces where they have a role, through the namespace picker.

## Troubleshooting

- **`Read only: only an admin changes what is cluster-wide.`** Only the cluster admin changes Namespaces.
- **`namespace legion-system is reserved for Legion`.** Choose another name.
- **A Service is refused for its namespace's security.** Add what it asks for to the Namespace's `security.allow`, or change the Service not to need it.
- **A task stays pending, held by the quota.** See [Quotas](/docs/config/quotas#troubleshooting).
