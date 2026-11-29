---
title: Jobs
summary: Run pods to completion, retrying failures, and follow their tasks and logs.
pages: /k/Job, /k/Job/*
order: 40
related: apps/cronjobs, apps/tasks, apps/resources, apps/service-details, create/apply
---
A Job runs a pod to completion: a migration, a batch run, a backup. Unlike a Service, it does not keep tasks running. A task that succeeds counts as a completion; a task that fails is retried as a new task, up to `backoffLimit`. When enough tasks have completed, the Job is `complete`. When it runs out of retries or time, it is `failed`.

The Jobs list and a Job's page are the generic [resource pages](/docs/apps/resources). A [CronJob](/docs/apps/cronjobs) makes a Job for each of its runs.

## Opening it

- In the side bar, choose **Applications** > **Jobs**. The address is `/k/Job`.
- Choose a Job's name to open its page, `/k/Job/<namespace>/<name>`.
- From a task of a Job, choose the **Service** link on its **Details** tab.

## What it shows

### The list

| Column | What it is |
|---|---|
| **Name**, **Namespace** | The Job. |
| **State** | `running`, `complete` or `failed`, in colour. |
| **Completions** | The number of tasks that must complete, as the spec says. Empty for a global Job. |

The Jobs a CronJob made carry the label `legion.cronjob: <cronjob name>`. Filter on it, for example `legion.cronjob=backup`, to see one CronJob's runs.

### The detail page

A Job's page has the tabs **Details**, **Logs**, **Events** and **YAML**.

- **Details**: the State and Completions, version, UID and labels, then **Tasks**, the Job's tasks with their state, node, IP and restarts. See [Tasks](/docs/apps/service-details#tasks).
- **Logs**: a search through the logs of all the Job's tasks. See [Log search](/docs/apps/service-details#log-search).
- **Events**: what happened to the Job and its tasks lately.
- **YAML**: the Job as stored. Its status holds `active`, `succeeded` and `failed` counts, and when it `started` and `finished`.

A Job's actions are **Edit YAML** and **Delete**.

## The Job spec

| Field | Default | Meaning |
|---|---|---|
| `mode` | `replicated` | `replicated`: `completions` tasks, `parallelism` at a time. `global`: one task on every eligible node. |
| `completions` | 1 | Replicated only: tasks that must complete. |
| `parallelism` | 1 | Replicated only: at most this many tasks at once. |
| `backoffLimit` | 6 | Failed tasks allowed before the Job fails. |
| `activeDeadline` | none | The Job fails if it runs longer than this, for example `30m`. |
| `pod` | | The pod to run. Its restart condition defaults to `none`: a failed task is retried as a new task. |
| `placement` | | Where its tasks may run, as for a Service. |

```yaml
apiVersion: legion/v1
kind: Job
metadata: { name: migrate, namespace: shop }
spec:
  completions: 1
  parallelism: 1
  backoffLimit: 3
  activeDeadline: 30m
  pod:
    containers:
      - name: migrate
        image: registry.example/shop/tools:1
        command: [/usr/local/bin/migrate, --apply]
```

## Tasks

### How to run a Job

1. Open [Apply YAML](/apply).
2. Write or paste the Job, as in the example above.
3. Choose **Show changes** to check it, then **Apply**.
4. Open **Applications** > **Jobs** and choose the Job to follow it.

A Job runs once. To run it again, delete it and apply it again, or apply it under another name. To run it on a schedule, use a [CronJob](/docs/apps/cronjobs).

### How to follow a Job

1. Open the Job. The **Tasks** table on **Details** shows each task as it runs and ends.
2. Choose a task and its **Logs** tab to read its output. A finished task's output is kept until the task is deleted, so logs work on a completed Job.
3. Or open the Job's **Logs** tab and choose **Search** to read the lines of all its tasks together.

### How to find why a Job failed

1. Open the Job's **Events** tab to see which tasks failed and when.
2. Open a failed task and read its **Message** and **Logs**.
3. On the **YAML** tab, the Job's `status.message` says why it failed, for example a deadline passed or the backoff limit reached.

### How to delete a Job

1. Choose **Delete**.
2. Confirm. Its tasks are stopped and removed.

## Permissions

| What | Role needed in the Job's namespace |
|---|---|
| See the list and pages, tasks, logs, events | Any role |
| Apply, edit or delete a Job | `edit` or `admin`, or the cluster admin |

## Troubleshooting

| What you see | What it means |
|---|---|
| `No Jobs here yet.` | There are none in the namespaces you look at. **Write one** opens [Apply YAML](/apply). |
| State `failed` | More tasks failed than `backoffLimit` allows, or it ran past `activeDeadline`. See [How to find why a Job failed](#how-to-find-why-a-job-failed). |
| Tasks stay `pending` | No node has room or meets its placement, or the namespace's quota is reached. Read the task's **Message**. |
| `No tasks yet.` | The controller has not made the Job's first task yet. |
