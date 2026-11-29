---
title: Stacks
summary: See the services a compose file became together, and stop, start or remove them as one.
pages: /stacks
order: 70
related: create/import, create/apps, create/templates, apps/services
---
A stack is the set of Services a compose file became, deployed from [Import compose](/docs/create/import), from [Apps](/docs/create/apps), or with `legion stack deploy`. Each object of a stack carries the label `legion.stack: <stack>`. The Stacks page groups the Services by that label, so you can see a whole application at once and stop, start or remove it together.

## Opening it

- In the side bar, choose **Applications** > **Stacks**. The address is `/stacks`.

The page shows the stacks of the namespace chosen at the top of the console, or of every namespace you can see with **All I can see**. It follows the Services live.

## What it shows

One section per stack, sorted by namespace and name:

| Element | What it is |
|---|---|
| Heading | The stack's name, its namespace, and its condition: `running` (no Service stopped), `partly stopped` or `stopped` (every Service stopped). |
| Summary | How many Services it has, and how many of their tasks are ready of those wanted, for example `3 services, 4 of 5 tasks ready`. |
| Service list | Each Service, a link to its page, with its ready count such as `2/2`, or `stopped`. |
| **Stop all** | Stops every Service of the stack. Disabled when all are stopped. |
| **Start all** | Starts every stopped Service of the stack. Disabled when none is stopped. |
| **Remove** | Removes the stack's Services, Secrets and Configs. |

The condition is green when every task wanted is ready, else amber.

## Tasks

### How to deploy a stack

1. Choose **Import a compose file** at the top of the page, or open [Import compose](/import).
2. Paste the compose file, name the stack, and choose **Deploy**. See [Import compose](/docs/create/import).

Each stack gets a namespace of its name unless you give another. Services find each other by their compose names in it.

### How to stop a stack

1. Choose **Stop all**.
2. Confirm `Stop every service of {stack}?`.

Each Service keeps its spec but runs no tasks, as **Stop** on a Service does. The page says `{stack}: stopped`.

### How to start a stack again

1. Choose **Start all**. It does not ask.
2. Each stopped Service runs its tasks again. The page says `{stack}: started`.

### How to remove a stack

1. Choose **Remove**.
2. The dialog asks `Remove stack {stack}: its services, Secrets and Configs? Its Volumes and their data stay.` It checks first what deleting each Service would do and lists what it finds.
3. Choose **Remove**.

The page says `{stack} removed; its Volumes stay`. To delete the Volumes too, delete them on the [Volumes](/docs/storage/volumes) page. The namespace the stack was deployed in is not deleted.

> **Note:** Remove tries every object labelled with the stack's name, even when one fails. If some could not be removed, the page names each with its error; choose **Remove** again once the cause is dealt with. **Stop all** and **Start all** do the same for the Services.

## Permissions

| What | Role needed in the stack's namespace |
|---|---|
| See the stacks | Any role |
| Stop all, Start all, Remove | `edit` or `admin`, or the cluster admin |

Without the role, the buttons are disabled with the reason on hover.

## Troubleshooting

| What you see | What it means |
|---|---|
| `No stacks here yet.` | No Service in the namespaces you look at has a `legion.stack` label. Services deployed from [Deploy](/deploy) or [Apply YAML](/apply) are not stacks unless you add the label. |
| A stack is missing | The namespace chooser at the top hides it. Choose **All I can see** or the stack's namespace. |
| `partly stopped` | Some of its Services were stopped one by one. Choose **Start all** to start them. |
| Ready count below what is wanted | A Service's tasks are not ready. Open the Service to see its tasks. |
