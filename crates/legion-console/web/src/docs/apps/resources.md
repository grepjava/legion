---
title: Resource lists and pages
summary: The list and detail pages every kind of object shares, with their filter, bulk actions, tabs and actions.
pages: /k/*, /k/*/*
order: 10
related: apps/services, apps/tasks, apps/jobs, apps/cronjobs, create/apply, start/command-palette
---
Every kind of object the API knows (Service, Task, Job, CronJob, Node, Volume, Secret, Config, Route, NetworkPolicy and the others) has two generic pages in the console. The *list page* shows every object of the kind in the namespaces you look at. The *detail page* shows one object, what you can do to it, and the views its kind has. Both pages follow the cluster live: what changes in the cluster shows without a reload.

Some kinds add their own parts to these pages. Those parts are described in the topic of each kind, for example [Services](/docs/apps/services) and [Tasks](/docs/apps/tasks). This topic describes what all kinds share.

## Opening it

- In the side bar, choose a kind under **Applications** (Services, Jobs, CronJobs, Tasks) or under the other groups. The address is `/k/<Kind>`, for example `/k/Service`.
- On a list, choose an object's name to open its detail page. The address is `/k/<Kind>/<namespace>/<name>`. For a kind that is not in a namespace (a Node, a Namespace), the namespace part is `_`, for example `/k/Node/_/n1`.
- A label on a detail page opens the list of its kind filtered on that label.

The namespace chooser at the top of the console decides which namespaces a list shows. **All I can see** shows every namespace you have a role in. Kinds that are cluster-wide, such as Node, ignore the chooser.

## What it shows

### The list page

The heading is the kind's plural name with its icon. Under it is one toolbar. When no row is chosen, the toolbar holds the filter and a count. When rows are chosen, it holds the bulk actions instead.

| Element | What it is |
|---|---|
| Filter box | Narrows the list. The text typed is kept in the address (`?filter=`), so a reload or a shared link keeps it. |
| Count | `{shown} of {total}, live`: how many rows the filter keeps, of how many objects there are. |
| Checkbox column | Chooses rows for the bulk actions. The checkbox in the header chooses every row shown, or clears them. |
| Arrow beside the name | Opens the row in place to show what happened to the object lately (**Lately**), and for a Volume its ZFS snapshots (**Snapshots**). Only the kinds that have events have it: Task, Service, Job, CronJob, Node, Volume and Build. |
| **Name** | The object's name, a link to its detail page. |
| **Namespace** | The object's namespace. Not shown for cluster-wide kinds. |
| Kind columns | The columns of the kind, described below. |

Every column header is a button that sorts on that column. Choose it again to sort the other way. The list starts sorted by name. Numbers inside names sort as numbers, so `web-2` comes before `web-10`.

A list longer than 50 rows is shown in pages. The pager under the table has **First**, **Previous**, **Next** and **Last**, and says which rows are shown, for example `1–50 of 120`. A new filter or sort goes back to the first page.

An empty cell shows a dash. A state is shown in a colour: green for states such as `running`, `ready` and `complete`; amber for states such as `pending`, `starting` and `paused`; red for states such as `failed`, `rejected` and `orphaned`.

### Columns by kind

| Kind | Columns besides Name and Namespace |
|---|---|
| Service | **Mode**, **Replicas**, **Image**, **Ready**, **Address** |
| Task | **State**, **Ready**, **Node**, **IP**, **Restarts**, **Message** |
| Job | **State**, **Completions** |
| CronJob | **Schedule** |
| Node | **State**, **Availability**, **Role**, **Platform**, **Address**, **Host** |
| Volume | **Driver**, **Node**, **Size**, **Lost**, **Replica** |
| Route | **Host**, **Service**, **TLS** |
| NetworkPolicy | **Services**, **Ingress rules**, **Egress** |
| ImagePolicy | **Images**, **Keys**, **Mode**, **Attestations** |
| BackupTarget | **Where**, **Kind** |
| AlertReceiver | **Sends by**, **Chooses**, **Delivered**, **State**, **Why** |
| LogSink | **Destination**, **Scope**, **Sent**, **Dropped**, **State**, **Why** |
| Build | **Phase**, **Image**, **Source**, **Node**, **Pushed**, **Why** |
| RoleBinding | **User**, **Group**, **Role** |

Other kinds show only the name and namespace. A column that names a node links to that node's page.

### The detail page

The top of the page stays in place as you scroll. It holds:

- The title: the kind's plural name (a link back to the list), a coloured dot for the object's state, the name, and the namespace as a chip.
- For a Task or a Service, a tag saying how it runs: **FreeBSD Jail**, or **bhyve VM** with its vCPUs, memory and boot loader.
- Buttons that open the object in the workbench at the bottom of the console, so it stays open while you go to other pages: **Keep events open** (Task, Service, Job, CronJob, Node, Volume, Build), **Keep logs open** and **Keep a shell open** (Task), **Keep build log open** (Build).
- The actions row: **Edit YAML**, the kind's own actions, and **Delete**. See [Actions](#actions).
- The tabs of the object's views.

If the object is deleted while the page is open, a red **deleted** tag takes the place of the buttons, and the actions go.

### Tabs

Every kind has **Details** first and **YAML** last. Other tabs come with some kinds:

| Tab | Kinds | What it shows |
|---|---|---|
| **Details** | All | Notes, the kind's fields, version, UID and labels, and the kind's own parts. |
| **Rollout** | Service | Tasks against what the Service wants, the latest update, and a new image per container. See [Services](/docs/apps/services). |
| **Replication** | Service that replicates a database | Members, roles and lag, and a form to change the primary. See [Service detail parts](/docs/apps/service-details). |
| **Logs** | Service, Job | A search through the logs of all its tasks. |
| **Logs**, **Files**, **Console** | Task | The task's output, its container's files, and a terminal. See [Tasks](/docs/apps/tasks). |
| **Tasks** | Node | The node's capacity and the tasks on it. |
| **Telemetry** | Task, Service, Node | CPU and memory charts, and for a node its ZFS pool, pool I/O and network. |
| **Data**, **Protection**, **Replica** | Volume | See [Volumes](/docs/storage/volumes). |
| **Quota** | Namespace | Use against the namespace's quota. See [Quotas](/docs/config/quotas). |
| **Log** | Build | The build's output. See [Builder](/docs/create/builder). |
| **Events** | Task, Service, Job, CronJob, Node, Volume, Build | What happened to the object lately. For a CronJob: each run started (**Ran**) or skipped (**Skipped**, with why). |
| **YAML** | All | The object as stored, read only. |

The tab open is kept in the address (`?tab=`), so a reload or a link opens the same tab. With the keyboard, the arrow keys move between tabs, and **Home** and **End** go to the first and last.

### The Details tab

- **Notes**: Markdown notes on the object. See [Notes](#notes). Not shown for Configs and Secrets.
- A card with the kind's fields, the same as the list columns. A field with no value is left out.
- **Service** (Task only): the Service or Job that owns the task, as a link.
- **Version**: the object's version and generation, for example `42 (generation 3)`. The version changes with every write; the generation changes when the spec changes.
- **UID**: the object's unique ID.
- **Labels**: the object's labels. See [How to add or remove a label](#how-to-add-or-remove-a-label).
- **A note on** (a Config that is a note): the object the note is about.

### The Events tab

A table of what happened to the object, newest first, followed as it happens. For a Service or a Job, the events of its tasks are in it too.

| Column | What it is |
|---|---|
| **Time** | When it happened. Hover for the full date and time. |
| **Object** | `this` for the object itself, else the task or other object it happened to, as a link. |
| **What happened** | The reason, a short word. |
| **Why** | The message. |

The search box over the table narrows the rows to those holding every word typed. The manager you are connected to works the events out from what it sees change and keeps one hour of them. After that manager restarts, there are fewer.

### The YAML tab

The object as YAML, read only, the way `legion get -o yaml` prints it. To change it, use **Edit YAML**.

## Tasks

### How to filter a list

1. Type in the filter box over the list.
2. Use any of these terms, separated by spaces or commas. A row must match every term.

| Term | Matches |
|---|---|
| `web` | Objects whose `namespace/name` contains `web`. |
| `app=web` | Objects with the label `app` set to `web`. |
| `app!=web` | Objects whose label `app` is not `web`, or that have no `app` label. |
| `!canary` | Objects with no `canary` label. |

To show everything again, empty the box. When no row matches, choose **Clear the filter**.

### How to sort a list

1. Choose a column header. The list sorts on it, ascending.
2. Choose the same header again to sort descending.

### How to see what happened to an object without leaving the list

1. Choose the arrow at the start of the row.
2. The row opens on **Lately**, the object's recent events. For a Volume it also shows **Snapshots**.
3. Choose the arrow again to close it. Several rows can be open at once.

### How to delete several objects

1. Tick the checkbox of each row, or the checkbox in the header to choose every row shown.
2. In the toolbar, choose **Delete**.
3. The dialog asks `Delete {n} {kinds}: {names}?`. For Services and Nodes it first checks what the deletion would do and lists what it finds; it does not confirm while something blocks it.
4. For Volumes, Namespaces and Nodes, type the names of those chosen to go on, in any order, between spaces or commas.
5. Choose **Delete**.

The objects are deleted one after another. If some fail, one message lists each that failed and why.

### How to restart several Services

1. On the Services list, choose the rows.
2. Choose **Restart** in the toolbar. This button shows only on the Services list.
3. Confirm. Each Service gets new tasks on the same spec, replacing the old ones as an update does.

To stop choosing rows, choose **Clear**.

### How to edit an object's YAML

1. On the detail page, choose **Edit YAML**.
2. The [Apply YAML](/docs/create/apply) page opens with the object's manifest.
3. Change it, choose **Show changes** to see the diff, then **Apply**.

The change is applied only over the version you opened. If someone changed the object meanwhile, nothing is written and you are asked to reload.

### How to delete an object from its page

1. Choose **Delete**.
2. Read what the dialog says goes with the object (see the table below). For a Service or a Node, the dialog also checks what the deletion would do and lists it.
3. For a Volume, a Namespace or a Node, type its name.
4. Choose **Delete**. The console goes back to the list.

| Kind | What the dialog says goes with it |
|---|---|
| Service, Job | Its tasks are stopped and removed. |
| CronJob | It makes no more runs. |
| Node | It leaves the cluster: its tasks are placed elsewhere, and it has to join again to come back. |
| Volume | Its data is destroyed. The API refuses while a task uses it. |
| Namespace | It is deleted only if it holds nothing: otherwise it is refused, saying what it holds. **Delete with everything in it** takes that too. See [Namespaces](/docs/config/namespaces#how-to-delete-a-namespace). |

### How to add or remove a label

1. On the **Details** tab, find **Labels**.
2. Type `key=value` in the **key=value** box and choose **Add**.
3. To remove a label, choose the **×** beside it.

A label that is not `key=value` is refused with `a label is key=value`. Choose a label to open the list of the kind filtered on it.

### How to keep events, logs or a shell open

1. On the detail page, choose **Keep events open**, **Keep logs open**, **Keep a shell open** or **Keep build log open**.
2. A tab opens in the workbench at the bottom of the console. It stays open as you go to other pages.
3. Use **Minimize**, **Expand**, **Close tab** and **Close all** on the workbench to manage the tabs. Drag the edge of the workbench to change its height.

The thin bar under the workbench shows what runs now in the cluster, or the last thing done. Choose it to open the **Activity** tab: the long operations (drains, Volume moves, restores, replicas' first copies) with their stage, bytes sent, state and messages, and under them **Done in this console**, what you did here and how each ended.

### Notes

Notes are Markdown text kept on an object. Each note is a Config labelled `legion.note: <Kind>/<name>`, in the object's namespace. `legion apply` can write them too.

Adding or changing a note takes the `edit` or `admin` role in the object's namespace, as writing a Config there does. A cluster-wide object (a Node, a Namespace) has no namespace: its notes are kept in `default`, and only the cluster admin adds them, as only the cluster admin reads or changes such objects. A note on one is shown wherever it is kept, so notes written with `legion apply` in another namespace show too. When you may not add a note, **Add a note** is disabled, with the reason on hover.

1. On the **Details** tab, choose **Add a note** (or **Add another note**).
2. Write the note in Markdown. A preview shows under the text.
3. Choose **Save note**. The line under it says which Config keeps it.
4. To change a note, choose **Edit note** under it.

## Actions

Each kind has its own actions beside **Edit YAML** and **Delete**:

| Kind | Actions |
|---|---|
| Service | **Build a new image**, **Replicas** and **Scale**, **Roll back**, **Restart**, **Stop** or **Start**, **Pause** or **Resume**. See [Services](/docs/apps/services). |
| CronJob | **Run now**, **Suspend** or **Resume**. See [CronJobs](/docs/apps/cronjobs). |
| Node | **Activate**, **Pause**, **Drain**, **Promote** or **Demote**, **Lead**. See [Nodes](/docs/cluster/nodes). |
| Volume | A node box and **Move**. See [Volumes](/docs/storage/volumes). |
| AlertReceiver | **Send a test**. See [Alert receivers](/docs/config/alert-receivers). |

An action that worked says so in a message at the bottom of the screen. An action that failed shows its error under the buttons until the next try.

## Permissions

- To look at lists and detail pages, you need a role in the namespace (any role, `view` included).
- To change an object (edit, delete, label, notes, actions), you need the `edit` or `admin` role in its namespace, or to be the cluster admin.
- Cluster-wide kinds (Node, Namespace and others) can be changed only by the cluster admin.

When you may not change an object, the buttons are still shown but disabled, with the reason on hover, and the page says `Read only: {why}.`, for example `your role in shop is view`. The API decides in the end.

## Troubleshooting

| What you see | What it means |
|---|---|
| Grey bars in the shape of a table | The list is loading: the console has not heard back from the manager yet. |
| `No {kinds} here yet.` | There are none in the namespaces you look at. For Services, **Deploy one** opens [Deploy](/deploy); for Jobs, CronJobs, Volumes, Secrets, Configs, Routes and NetworkPolicies, **Write one** opens [Apply YAML](/apply). |
| `None match the filter.` | The filter hides every object. Choose **Clear the filter**. |
| A red message over the list | The manager refused the list, for example because you have no role in the namespace chosen. |
| `deleted` on a detail page | The object was deleted while the page was open. |
| `Nothing has happened to it lately that this manager saw.` | No events in the last hour, or the manager restarted since. |
| Buttons disabled with `Read only:` | Your role does not let you change the object. See [Permissions](#permissions). |
