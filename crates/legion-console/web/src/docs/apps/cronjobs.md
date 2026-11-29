---
title: CronJobs
summary: Make a Job on a schedule, run one now, and suspend or resume the schedule.
pages: /k/CronJob, /k/CronJob/*
order: 50
related: apps/jobs, apps/tasks, apps/resources, create/apply
---
A CronJob makes a [Job](/docs/apps/jobs) on a schedule: a nightly backup, a report every hour. Each run is a Job named `<cronjob>-<minute>`, labelled `legion.cronjob: <cronjob>`, so there is at most one run a minute. The CronJob keeps a few finished Jobs as its history and deletes older ones.

The CronJobs list and a CronJob's page are the generic [resource pages](/docs/apps/resources), with the actions **Run now** and **Suspend**.

## Opening it

- In the side bar, choose **Applications** > **CronJobs**. The address is `/k/CronJob`.
- Choose a CronJob's name to open its page, `/k/CronJob/<namespace>/<name>`.

## What it shows

### The list

| Column | What it is |
|---|---|
| **Name**, **Namespace** | The CronJob. |
| **Schedule** | Its five-field cron schedule, in UTC. |

### The detail page

A CronJob's page has the tabs **Details**, **Events** and **YAML**. **Details** shows the schedule, version, UID and labels, and notes, then **Runs**: the Jobs the CronJob made, newest first, each with its state, when it started and finished, and how many of its tasks succeeded, failed or run. **Events** says each run started (**Ran**, with its Job) or skipped (**Skipped**, with why), and each change to the spec. **YAML** shows the CronJob as stored, with its status:

| Status field | Meaning |
|---|---|
| `lastSchedule` | The latest run time dealt with, run or skipped. Set when the controller first sees the CronJob: earlier runs are not owed. |
| `lastJob` | The Job of the latest run. |
| `message` | Why the latest run did not happen, if it did not. |

The CronJob's actions are **Edit YAML**, **Run now**, **Suspend** (or **Resume**) and **Delete**.

## The CronJob spec

| Field | Default | Meaning |
|---|---|---|
| `schedule` | | Five-field cron schedule in UTC: minute, hour, day of month, month, day of week. For example `30 2 * * *` is 02:30 UTC every day. |
| `concurrencyPolicy` | `allow` | What a run does while an earlier run's Job still runs: `allow` runs alongside it, `forbid` skips the new run, `replace` stops the old Job and takes its place. |
| `startingDeadline` | none | A run that could not start within this of its time is skipped. At least `1s`. |
| `suspend` | false | No new runs while set; running Jobs go on. |
| `successfulJobsHistoryLimit` | 3 | Succeeded Jobs kept. |
| `failedJobsHistoryLimit` | 1 | Failed Jobs kept. |
| `job` | | The Job spec each run makes. See [Jobs](/docs/apps/jobs#the-job-spec). |

```yaml
apiVersion: legion/v1
kind: CronJob
metadata: { name: backup, namespace: shop }
spec:
  schedule: "30 2 * * *"
  concurrencyPolicy: forbid
  job:
    completions: 1
    backoffLimit: 3
    activeDeadline: 1h
    pod:
      containers: [{ name: dump, image: "registry.example/shop/tools:1" }]
```

## Tasks

### How to make a CronJob

1. Open [Apply YAML](/apply).
2. Write or paste the CronJob, as in the example above.
3. Choose **Show changes**, then **Apply**. A schedule that is not valid cron is refused with the reason, at `spec.schedule`.

### How to run a CronJob now

1. Open the CronJob.
2. Choose **Run now**. It makes a run now, outside its schedule. It does not ask first.
3. The message says which Job was made, as `Job/{namespace}/{job} started, for CronJob/{namespace}/{name}`. Open **Applications** > **Jobs** to follow it.

A run is named for its minute. A second **Run now** in the same minute, or in the minute of a scheduled run, is refused: the error, shown under the buttons, says the CronJob already ran this minute.

### How to suspend and resume a CronJob

1. Choose **Suspend**. The CronJob makes no new runs. Jobs already running go on.
2. Choose **Resume** to start the schedule again.

Neither asks first. The message says `{name} suspended` or `{name} resumed`.

### How to see a CronJob's runs

Open the CronJob: its **Details** tab lists them under **Runs**, as they start and end. Each links to its Job.

Or open **Applications** > **Jobs** and type `legion.cronjob=<name>` in the filter, for example `legion.cronjob=backup`.

### How to delete a CronJob

1. Choose **Delete**.
2. Confirm. It makes no more runs.

## Permissions

| What | Role needed in the CronJob's namespace |
|---|---|
| See the list and pages | Any role |
| Run now, suspend, resume, edit, delete | `edit` or `admin`, or the cluster admin |

## Troubleshooting

| What you see | What it means |
|---|---|
| No run at the time expected | The schedule is in UTC, not your local time. Check `lastSchedule` and `message` on the **YAML** tab. |
| A run was skipped | With `concurrencyPolicy: forbid`, a run is skipped while the last one still runs; with `startingDeadline`, a run that could not start in time is skipped. `message` says which. |
| `CronJob/{namespace}/{name} already ran this minute, as Job/…` | A Job for this minute is there already, from the schedule or an earlier **Run now**. Wait for the next minute. |
| Old runs gone | The CronJob keeps only `successfulJobsHistoryLimit` succeeded and `failedJobsHistoryLimit` failed Jobs. |
