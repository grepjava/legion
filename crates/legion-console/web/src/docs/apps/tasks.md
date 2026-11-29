---
title: Tasks
summary: Look at the tasks Services and Jobs run: their state, node, logs and files, and a shell inside them.
pages: /k/Task, /k/Task/*
order: 60
related: apps/services, apps/jobs, apps/service-details, apps/resources, cluster/nodes
---
A task is one running copy of a Service's or a Job's pod: a FreeBSD jail (or a bhyve VM) on one node. Legion makes tasks; you do not write them. A task runs once. When it fails, ends or its node goes down, its owner makes a new task to take its place, and the old one stays listed for a while as ended.

The Tasks list and a task's page are the generic [resource pages](/docs/apps/resources). A task's page adds its logs, its files and a terminal.

## Opening it

- In the side bar, choose **Applications** > **Tasks**. The address is `/k/Task`.
- On a Service's or a Job's **Details** tab, choose a task in **Tasks**.
- On a Node's **Tasks** tab, choose a task.
- In log search results, choose the task that wrote a line.

## What it shows

### The list

| Column | What it is |
|---|---|
| **Name**, **Namespace** | The task. |
| **State** | The task's state, in colour; `paused` while its Service is paused. See [Task states](#task-states). |
| **Ready** | `yes` while its readiness probe passes. |
| **Node** | The node it runs on, a link to the node's page. Empty until the scheduler places it. |
| **IP** | The pod's address. |
| **Restarts** | How many times the agent restarted its containers under the restart policy. |
| **Message** | Why the task is in this state, for people. |

To see one Service's tasks, filter on its name, or open the Service. To see the tasks on one node, open the node's **Tasks** tab.

### Task states

| State | Meaning |
|---|---|
| `pending` | Waiting to be placed, for example for room on a node or for the namespace's quota. |
| `assigned` | Placed on a node. |
| `accepted` | The node's agent has taken it. |
| `preparing` | The agent is fetching images and making the jail's file system. |
| `starting` | Its containers are starting. |
| `running` | Its containers run. |
| `complete` | It ended and succeeded (a Job's task). |
| `failed` | It ended with an error. |
| `rejected` | The node could not run it, for example as its images offer nothing for the node's platform. |
| `shutdown` | Stopped on purpose, as by an update or a scale-down. |
| `orphaned` | Its node went down; its owner replaces it. |

The last five are final: the task will not run again.

### The detail page

A task's page has the tabs **Details**, **Telemetry**, **Logs**, **Files**, **Console**, **Events** and **YAML**. The tag at the top says **FreeBSD Jail**, or **bhyve VM** with its vCPUs, memory and boot loader.

The **Details** tab shows the list's fields, then **Service**, a link to the Service or Job that owns the task, then version, UID and labels.

The task's slot is in its spec (`spec.slot`), shown on the **YAML** tab: a replicated Service's replica number, from 1, or a stateful one's ordinal, from 0. A stateful task is named `<service>-<ordinal>`.

### The Logs tab

The task's output, as `legion logs` prints it: the last lines, then following it while the container runs. Lines written to standard error are shown in another colour.

| Control | What it does |
|---|---|
| **Container** | Which container's output to show. Only shown when the pod has more than one. |
| **Last** … **lines** | How many lines to start from: 100, 500 or 5000. |
| **Follow** | Keep reading new output as it comes. |
| Status | `reading…`, `following`, `ended`, or an error. |

The view stays at the end while you are there. Scroll up to read, and it stops moving; scroll back to the end and it follows again. The page keeps about the last 2 MB of output. A finished task's output is kept until the task is deleted.

### The Files tab

The files in the task's container, as `legion files` and `legion cp` reach them. The task's Volumes are there at their mount paths. Links are shown with their target, never followed.

| Element | What it is |
|---|---|
| **Container** | Which container to browse, when the pod has more than one. |
| Path | Where you are, as parts you can choose to go back up. `/` goes to the root. |
| **Refresh** | Reads the directory again. |
| Search box | Narrows the directory's entries by name. |
| **Name** | A directory (choose it to open it), a file (choose it to download it), or a link with its target. `..` goes up. |
| **Size**, **Mode**, **Modified** | The entry's size, permissions and time of change. |
| **Upload into {path}** | A file input and drop zone, and **Upload**. |

Directories stay above files whichever way the table is sorted.

### The Console tab

A terminal running a command in the task's container, as `legion exec -it` runs it.

| Control | What it does |
|---|---|
| **Container** | Which container to run in, when the pod has more than one. |
| **Command** | The command and its arguments, split on spaces. Default `/bin/sh`. |
| **Open** / **Start again** | Starts the command in the terminal. |
| **Close** | Ends the session. |

When the command exits, the terminal says `the command exited with {exit}`.

## Tasks

### How to follow a task's logs

1. Open the task and choose the **Logs** tab.
2. Choose **Last** to set how many lines to start from.
3. Leave **Follow** ticked to keep reading.

To keep the logs open while you go to other pages, choose **Keep logs open** at the top. They open in the workbench at the bottom of the console. To search the logs of all of a Service's tasks, use the Service's **Logs** tab. See [Log search](/docs/apps/service-details#log-search).

### How to open a shell in a task

1. Open a running task and choose the **Console** tab.
2. Change **Command** if you want something other than `/bin/sh`.
3. Choose **Open**. Type in the terminal.
4. Press **Shift+Esc** to leave the terminal and move the focus back to the page. **Esc** alone still reaches the command.
5. Choose **Close** to end it.

To keep a shell open while you go to other pages, choose **Keep a shell open** at the top. It is shown only while the task runs.

### How to download a file from a task

1. Open a running task and choose the **Files** tab.
2. Choose directories to go to the file.
3. Choose the file's name. The browser downloads it.

### How to upload a file into a task

1. On the **Files** tab, go to the directory to write into.
2. Choose a file in **Upload into {path}**, or drop it on the field.
3. Choose **Upload**.
4. If a file of that name is there, confirm `Replace {path}?`.

The page says `{path} written ({size})` and reads the directory again.

### How to see what a task uses

Open the **Telemetry** tab. See [Usage charts](/docs/apps/service-details#usage-charts).

### How to see a node's tasks

1. Open the node, from **Cluster** > **Nodes** or a task's **Node** link.
2. Choose the **Tasks** tab.

It shows three cards, **Allocatable** (the node's CPU and memory for tasks), **In use now** (CPU and memory of the tasks you can see) and **Tasks** (how many, and how many run), and a table of the node's tasks with **Task**, **Namespace**, **State**, **IP**, **CPU** and **Memory**. Use is reported with the nodes' heartbeats and followed as it comes.

## Permissions

| What | Role needed in the task's namespace |
|---|---|
| See the list and pages, logs, telemetry, events | Any role |
| Files: browse, download, upload | `edit` or `admin`, or the cluster admin |
| Console: open a shell | `edit` or `admin`, or the cluster admin |
| Delete a task | `edit` or `admin`, or the cluster admin |

Reading a task's files, even browsing or downloading them, takes the same role as a shell in it: the files hold the Secrets mounted in the task (under `/run/secrets`), and reading a Secret takes `edit`. Without it, the Files tab says why and points to the **Logs** tab, which any role reads, and the Console's **Open** is disabled.

## Troubleshooting

| What you see | What it means |
|---|---|
| State `pending` for long | The task has nowhere to run: no node with room, a placement constraint no node meets, or the namespace's quota reached. Read **Message**. |
| State `rejected` | The node could not run it. Read **Message**; an image with nothing for the node's platform keeps the Service's tasks off nodes of that platform. |
| **Restarts** going up | A container keeps exiting. Read **Logs**. |
| `No output.` | The container has written nothing yet, or the container chosen is not the one that writes. |
| `A task's files are reached while it runs.` | Files can be browsed only in a running task. |
| **Open** disabled, `The task is not running` | A shell can be opened only in a running task. |
| `the command exited with 127` | The command was not found in the container. Try `/bin/sh` or a full path. |
| A task deleted by hand comes back | Its owner made a new one. Scale or stop the Service instead. |
