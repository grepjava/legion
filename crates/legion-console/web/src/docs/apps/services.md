---
title: Services
summary: Run and manage long-running workloads: their modes, replicas, ports, updates, scaling and restarts.
pages: /k/Service, /k/Service/*
order: 20
related: apps/service-details, apps/tasks, apps/resources, create/deploy, concepts/replication, network/routes
---
A Service keeps a number of tasks running from one pod spec. Each task is a FreeBSD jail (or a bhyve VM) on a node. Legion replaces a task that fails or whose node goes down, rolls out a new spec task by task, and gives the Service one address its clients use.

The Services list and a Service's page are the generic [resource pages](/docs/apps/resources) with parts of their own. This topic covers what a Service is and what you can do to it. The parts of its detail page (tasks, ports, replication, logs, charts) are in [Service detail parts](/docs/apps/service-details).

## Modes

A Service's `spec.mode` decides how many tasks it runs and how they are named.

| Mode | Tasks | Replicas |
|---|---|---|
| `replicated` (default) | `replicas` tasks on any nodes that fit. | Default 1. Can be set by `autoscale` between `min` and `max`. |
| `global` | One task on every eligible node. | Takes no replica count; the API refuses one. |
| `stateful` | Tasks with ordinals from 0, each named `<service>-<n>` to its pod and DNS. A pod volume with `claim` gives each task a Volume of its own, `<claim>-<service>-<n>`. Ordinal `n` starts only once every lower one is ready; it shrinks from the highest ordinal and updates from the highest down. | Default 1. |

Only a `stateful` Service can claim Volumes, snapshot them before an update (`update.snapshot`), or replicate a database among its members (`replication`). A `stateful` Service cannot use `update.order: start-first`, because a task's volumes are its own.

## Opening it

- In the side bar, choose **Applications** > **Services**. The address is `/k/Service`.
- Choose a Service's name to open its page, `/k/Service/<namespace>/<name>`.
- After you deploy from [Deploy](/deploy), choose **See {name} roll out**.

## What it shows

### The list

| Column | What it is |
|---|---|
| **Name**, **Namespace** | The Service. |
| **Mode** | `replicated`, `global` or `stateful`. |
| **Replicas** | The replica count in the spec. Empty for a global Service. |
| **Image** | The image of each container. `(Linux)` marks an image run through FreeBSD's Linux ABI. `(tag moved)` marks an image whose tag names another image now than the one the tasks run. |
| **Ready** | Ready tasks of those wanted, for example `2/3`, in the colour of the Service's state. `stopped` for a stopped Service, `paused {n}/{of}` for a paused one. |
| **Address** | The load balancer address and its CARP vhid when the Service has one, else its virtual IP. |

A Service has no state of its own. The console works one out:

| State | When |
|---|---|
| `stopped` | The spec says `stopped: true`. |
| `paused` | The spec says `paused: true`. |
| `ready` | Every task wanted is ready. |
| `pending` | Some tasks wanted are ready. |
| `failed` | None of the tasks wanted is ready. |

### The detail page

The tabs of a Service are **Details**, **Rollout**, **Replication** (only for a Service that replicates a database, or did), **Logs**, **Telemetry**, **Events** and **YAML**.

The **Details** tab shows the list's fields, then two cards when they apply:

- **Linux image**: an image runs through FreeBSD's Linux ABI. Where a native recipe does the same from FreeBSD's packages, a link opens it on [Import compose](/import).
- **Tag moved since the rollout**: an image's tag names a new digest, not the image the tasks run. Restart the Service to run what the tag names now, or name the image by its digest to keep it as it is.

Under the fields are the Service's **Tasks** and the **Open** list of the links that reach its ports. See [Service detail parts](/docs/apps/service-details).

### The Rollout tab

Three cards and a table:

| Element | What it is |
|---|---|
| **Tasks** | Ready tasks of those wanted, and how many run. |
| **Latest update** | The state of the latest update and the generation it came from, with its message. `None yet.` before the first. |
| **Spec** | The spec's generation, and whether the controller has taken it up (`seen by the controller`) or not (`not yet taken up`). |
| Container table | Each container's **Container** name, its **Image**, and a **New image** box with **Roll out**. |

An update is in one of these states:

| State | Meaning |
|---|---|
| `updating` | Tasks are being replaced with the new spec. |
| `paused` | A new task failed and `failureAction` is `pause`: no more tasks are replaced until the spec changes again. |
| `completed` | Every task runs the new spec. |
| `rolling-back` | Going back to the previous spec, after a failure or by request. |
| `rollback-paused` | A task failed while rolling back. |
| `rolled-back` | Back on the previous spec. |

## Endpoint and ports

A Service with `endpoint.ports` gets an address its clients use. In `vip` mode (the default) it is one virtual IP, load-balanced by pf, from `10.201.0.0/16`. In `dnsrr` mode, DNS returns every ready task's address instead.

Each port has a `publish` setting:

| `publish` | Reached |
|---|---|
| `none` (default) | Inside the cluster only. |
| `ingress` | On every node, through the routing mesh, at `publishedPort`. Legion picks one from 30000–32767 when it is not given. Not allowed with `dnsrr`. |
| `host` | On the nodes that run a task, directly. |

An `endpoint.loadBalancer` gives the Service an address on the nodes' own network, held by one node at a time with CARP and moved when that node fails. To reach a Service by host name, add a [Route](/docs/network/routes).

```yaml
apiVersion: legion/v1
kind: Service
metadata: { name: web, namespace: shop, labels: { app: web } }
spec:
  mode: replicated
  replicas: 3
  pod:
    containers:
      - name: web
        image: registry.example/shop/web:1
        ports: [{ name: http, containerPort: 8080 }]
  endpoint:
    ports:
      - { name: http, port: 80, targetPort: http, publish: ingress, publishedPort: 30080 }
  update: { parallelism: 1, order: start-first, failureAction: rollback, monitor: 10s }
```

## Autoscaling and scale-to-zero

A `replicated` Service can set `spec.autoscale` to adjust its replica count automatically between `min` and `max` using CPU, memory, and/or HTTP ingress traffic targets observed by Legion's built-in `Route` proxy:

| Field | Default | Meaning |
|---|---|---|
| `min`, `max` | required | Replica bounds (`min: 0` enables scale-to-zero on stateless Services with an HTTP traffic target). |
| `cpu`, `memory` | — | Target average utilisation percentage (1–100) across tasks requesting that resource. |
| `rps` | — | Target HTTP requests per second per replica. |
| `concurrency` | — | Target concurrent in-flight HTTP requests per replica. |
| `p95Latency` | — | Target p95 HTTP response latency (for example `100ms` or `250ms`). |
| `downDelay` | `5m` | Wait before shrinking after load drops. |
| `idleTimeout` | `downDelay` | Idle window with zero HTTP traffic before scaling `1 → 0`. |
| `wakeTimeout` | `30s` | Maximum time the ingress proxy holds a request while waking a scaled-to-zero Service (`504` on timeout). |
| `maxWakeQueue` | `256` | Maximum held requests per ingress node while waking (`503` with `Retry-After: 1` when full). |

```yaml
spec:
  mode: replicated
  replicas: 1
  autoscale:
    min: 0
    max: 10
    rps: 50
    concurrency: 20
    p95Latency: 100ms
    idleTimeout: 5m
    wakeTimeout: 30s
```

When a Service scales to zero (`0/0 (idle)`), incoming HTTP/HTTPS requests to its `Route` are held transparently by the ingress proxy while a fast-path wake RPC signals the leader to start replicas and forward the first request as soon as a task is ready.

## Placement

`spec.placement` controls where tasks run:

| Field | Meaning |
|---|---|
| `constraints` | Hard node filters such as `node.labels.disk == ssd` or `node.platform.arch == arm64`. |
| `preferences` | Soft spread across label values (`spread: node.labels.zone`). |
| `tolerations` | Allow scheduling on tainted nodes (`NoSchedule`, `PreferNoSchedule`, `NoExecute`). |
| `affinity` / `antiAffinity` | Keep tasks near or away from another Service's tasks (soft, or hard with `required: true`). |
| `maxReplicasPerNode` | Hard cap (`>= 1`) on how many tasks of this Service may run on any single node. Also checked by `legion node drain --dry-run`. |

## Updates

Any change to the spec is an update. The `update` part of the spec decides how tasks are replaced:

| Field | Default | Meaning |
|---|---|---|
| `parallelism` | 1 | Tasks replaced at a time; 0 replaces all at once. |
| `delay` | 0 | Wait between batches. |
| `order` | `stop-first` | `stop-first` stops a task before its replacement starts; `start-first` starts the replacement first. |
| `failureAction` | `pause` | What a failed new task does: `pause`, `continue` or `rollback`. |
| `monitor` | 5s | How long a new task must stay running to count as updated. |
| `snapshot` | false | Stateful only: snapshot each task's claimed Volumes before its new task runs; a rollback returns them to it. |
| `rollOnDataChange` | false | Automatically roll tasks when any referenced Config or Secret changes (mounts, `env`, or VM cloud-init; ignores `imagePullSecrets`). |

`maxUnavailable` limits how many slots may lack a ready task during an update or a drain.

## Tasks

### How to deploy a Service

Use [Deploy](/deploy) for a Service from an image, [Import compose](/import) for a compose file, or [Apply YAML](/apply) for any spec. See [Deploy from an image](/docs/create/deploy).

### How to scale a Service

1. On the Service's page, type the count in **Replicas**.
2. Choose **Scale**.
3. If the count is above one, above the current one, and the pod mounts a Volume directly (not a stateful claim), the console asks first. Its tasks would share that Volume, which is fine for files only read and fatal for a database. Choose **Scale** to go on.

The message says `{name} scaled to {n}`, or `{name} already has {n}` if nothing changed. A global Service has no **Replicas** box: it runs a task on every node. An autoscaled one shows `Autoscaled, {min} to {max} tasks` instead, as its autoscaler sets the count; change `autoscale` to change that.

### How to roll out a new image

1. Open the **Rollout** tab.
2. In the container's row, type the image in **New image**, for example `registry.example/web:2`.
3. Choose **Roll out**.

The new spec is applied only over the version shown. If the Service changed meanwhile, the console says `The Service changed meanwhile; look at it again and roll out once more.` If the container already runs that image, it says so and changes nothing.

To build the image first, choose **Build a new image**. The [Builder](/docs/create/builder) opens for this Service and rolls the image out once it is pushed.

### How to roll back an update

1. Choose **Roll back**. It is disabled when there is no update to roll back.
2. Confirm `Roll {name} back to the spec before its latest update?`.

### How to restart a Service

1. Choose **Restart**.
2. Confirm. New tasks on the same spec replace the old ones, as an update replaces them.

Restart also runs what a moved tag names now. To restart several Services, choose them on the list and choose **Restart** in the toolbar.

### How to stop and start a Service

1. Choose **Stop** and confirm `Stop {name}? Its tasks go until it is started.`
2. The Service keeps its spec, the replica count included, but runs no tasks.
3. Choose **Start** to run its tasks again. Start does not ask.

### How to pause and resume a Service

1. Choose **Pause** and confirm. Its tasks stay where they are but are frozen (a jail's processes stopped, a VM's virtual CPUs held), out of its endpoints, and their probes held.
2. Choose **Resume** to let them go on where they were.

**Pause** is disabled for a stopped Service: it has no tasks to pause. A task on a node whose agent is too old to pause it runs on.

### How to delete a Service

1. Choose **Delete**.
2. The dialog checks what the deletion would do first and lists it. Its tasks are stopped and removed.
3. Choose **Delete**.

A stateful Service's claimed Volumes are kept when it goes.

## Permissions

| What | Role needed in the Service's namespace |
|---|---|
| See the list and pages, logs, events, charts | Any role |
| Scale, roll out, roll back, restart, stop, start, pause, resume, edit, delete, build a new image | `edit` or `admin`, or the cluster admin |

A user who may only look sees the buttons disabled, with the reason.

## Troubleshooting

| What you see | What it means |
|---|---|
| **Ready** `0/3` in red | No task is ready. Open **Tasks** on the Details tab and a task's **Message**, **Logs** and **Events**. |
| **Latest update** `paused` | A new task failed. Fix the spec and apply it again, or choose **Roll back**. |
| `not yet taken up` | The controller has not seen the latest spec yet; it usually does within a moment. |
| **Roll back** disabled, `No update to roll back` | The Service has had no update. |
| `{image} (tag moved)` | The tag now names another image. Choose **Restart** to run it. |
| `The Service changed meanwhile` | Someone changed it after the page read it. Look again and roll out once more. |
