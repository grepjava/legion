---
title: Quotas
summary: Limit how much CPU, memory, tasks, Volumes and storage a namespace may take, and see how much of it is used.
order: 70
related: config/namespaces, observe/overview, apps/tasks
---
A quota limits what one namespace may take from the cluster. It is set on the [Namespace](/docs/config/namespaces), so only the cluster admin sets it. A namespace without a quota is not limited.

The console shows quotas in two places:

- The **Quota** view of a Namespace's page, for that namespace.
- The **Quotas** section of the [Overview](/), for the namespace chosen at the top, or every namespace you can see.

## What a quota limits

| Resource | What counts | Shown as |
|---|---|---|
| `cpu` | The CPU requests of the namespace's placed tasks, in all. | cores, for example `1.50 cores` |
| `memory` | The memory requests of its placed tasks, in all. | Gi |
| `tasks` | Tasks placed on nodes at once. | a count |
| `volumes` | Volumes it holds. | a count |
| `storage` | The sizes of its Volumes, in all. | Gi |

Only the resources the quota names are limited and shown.

```yaml
apiVersion: legion/v1
kind: Namespace
metadata:
  name: shop
spec:
  quota:
    cpu: "4"          # or 4000m
    memory: 8Gi
    tasks: 20
    volumes: 5
    storage: 100Gi
```

Snapshots count against a Volume's size, and so against `storage` through it.

## What happens at the limit

- **Admission** refuses a Service or Volume whose desired state would take the namespace over its quota, saying which limit, for example `cpu 4500m of 4`.
- **The scheduler** holds a task that would take the namespace over. The task waits, pending, until there is room.

## What it shows

Each limited resource is one row:

| Part | What it is |
|---|---|
| Name | The resource: `cpu`, `memory`, `tasks`, `volumes` or `storage`. |
| Bar | How much of the limit is used. Amber from 75 %, red from 90 %. |
| Figures | `used of limit (percent)`, so the bar is never read alone. |

On the Overview, each namespace's rows come under its name, which links to its Namespace page.

The figures are fetched again half a second after any task or Volume of the namespace changes, so they follow tasks being placed and ending.

## Tasks

### How to set a quota

1. Open the Namespace: **Cluster**, **Namespaces**, then its name.
2. Select **Edit YAML**.
3. Add or change `spec.quota` and apply.
4. Open the **Quota** view to see the new limits against what is used.

### How to remove a limit

Remove its line from `spec.quota` and apply. Remove the whole `quota` to lift every limit.

### How to see quotas from the command line

```sh
legion quota            # every namespace you may read
legion quota -n shop
```

## Permissions

- Anyone with a role in a namespace sees its quota and use, on the Overview.
- Only the cluster admin sets quotas, as they are part of the Namespace.

## Troubleshooting

- **`NAMESPACE has no quota.`** The Namespace sets none. Nothing in it is limited.
- **`No namespace you can see has a quota.`** None of the namespaces you may read sets one.
- **A task stays pending though nodes have room.** Its namespace may be at its quota: open the namespace's **Quota** view, then lower what its Services request, scale one down, or raise the limit.
- **A Service or Volume is refused with a resource `of` a limit.** The new desired state would go over the quota. Ask the cluster admin to raise it, or ask for less.
