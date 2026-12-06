---
title: Alerts
summary: The list of what to act on now, as the managers work it out, with each alert's severity, cause and how long it has stood.
pages: /alerts
order: 20
related: observe/overview, config/alert-receivers, observe/availability, storage/volume-protection
---
The Alerts page lists what needs acting on now: Tasks that keep crashing, nodes down, lost Volumes, late copies and backups, ZFS pools in trouble, managers that stopped answering, a CA near its expiry, and more. The managers work alerts out from what they hold and the console follows them as a stream, so the page, the count in the side bar and the Overview change as soon as an alert starts or ends. It is the same list `legion alerts` prints.

An alert ends by itself when its cause is gone. There is nothing to acknowledge or close.

## Opening it

Click **Alerts** in the **Observe** section of the side bar, or press **g** then **a**. The side bar entry shows the number of open alerts: red when any is critical, amber otherwise. The [Overview](/) also lists the first five.

## What it shows

| Column | What it is |
|---|---|
| **Severity** | **critical** (red): something is down or data is at risk now. **warning** (amber): it carries on, but needs a look. |
| **What** | The alert's kind, for example `crash-loop` or `node-down`. See [Kinds of alert](#kinds-of-alert). |
| **About** | What it is about, as `namespace/Kind/name` or `Kind/name`, or **the cluster**. A link to its page. |
| **For** | How long the alert has stood, in seconds, minutes or hours. |
| **Message** | What is wrong and, often, what to do. |

The table is sorted with critical alerts first, by default. Click a column heading to sort on it. Type in the search box to keep only the alerts whose severity, kind, object or message contain what you type.

With a namespace chosen in the top bar, the page shows that namespace's alerts and the cluster's own. With **All I can see**, it shows every alert you may see.

### Where the About link goes

| Alert about | Link opens |
|---|---|
| A Task, Volume, Service or Node | That object's page. |
| A manager | The [Availability](/availability) page, as a manager that is a witness has no Node page. |
| The cluster itself | [Operations](/cluster). |

## Kinds of alert

| Kind | Severity | Raised when |
|---|---|---|
| `no-leader` | critical | No manager leads: the cluster takes no changes until a majority of managers reach each other. |
| `no-quorum` | critical | The leader has not heard from a majority of managers for some seconds. |
| `manager-silent` | critical or warning | A manager has not answered the leader. Critical when the cluster can now lose no other manager, or a majority no longer answers; a warning when there is still a manager to spare or the silent one does not vote. |
| `node-down` | critical | A node is down; its Tasks are being placed elsewhere. |
| `node-suspect` | warning | A node missed its heartbeats; it gets no new Tasks. |
| `crash-loop` | critical | A Task restarted many times in a few minutes. |
| `volume-lost` | critical | A Volume was lost with its node. Restore a backup into it on another node. |
| `volume-nearly-full` | warning | A Volume is nearly at its quota. Raise its quota or prune data. |
| `replica-stale` | warning | A Volume's replica was last copied longer ago than it should have been. |
| `snapshot-late` | warning | A Volume's last scheduled snapshot is older than its schedule. |
| `backup-late` | warning | A Volume was not backed up to its target as often as asked, or not yet at all. |
| `pool-degraded` | warning or critical | A node's ZFS pool lacks a device (warning while it still serves, critical when it does not). |
| `pool-errors` | warning | A pool had read, write or checksum errors. `legion node errors-seen` marks them as seen. |
| `pool-nearly-full` | warning or critical | A pool is 80% full or more (critical from 90%). ZFS slows as a pool fills. |
| `scrub-overdue` | warning | A pool was not scrubbed within its schedule, or never. |
| `version-skew` | warning | The nodes run different builds of Legion. Finish the upgrade. |
| `database-degraded` | warning | A replicated database Service is degraded. |
| `database-split` | critical | A replicated database is split. |
| `database-stalled` | critical | A change of primary has been under way too long, with no primary taking writes. |
| `archive-late` | warning | A replicated database's log has not been archived for its last runs. |
| `ca-expiring` | warning or critical | The cluster's CA expires soon. Rotate it with `legion ca rotate`. |
| `external-secret-sync-failed` | warning | An external or `age`-encrypted Secret failed to sync; the last known good value is kept until it recovers. |

For replicated databases, see [Database replication](/docs/concepts/replication). For Volume replicas, snapshots and backups, see [Volume protection](/docs/storage/volume-protection).

## Tasks

### How to act on an alert

1. Read **Message**. Most messages say what to do.
2. Click the link in **About** to open what the alert is about.
3. Put the cause right. The alert ends on its own once the managers see it is gone.

### How to send alerts somewhere

Alerts can be sent by webhook, ntfy or mail (SMTP), once as each is raised and once as it clears. If you are the cluster admin, click **Where they are sent** in the page's header to open the AlertReceivers. See [AlertReceivers](/docs/config/alert-receivers).

## Permissions

Anyone signed in can open the page. You see the alerts of the namespaces you may read, and the cluster's own alerts. **Where they are sent** shows only for the cluster admin.

## Troubleshooting

| What you see | What it means |
|---|---|
| **Nothing to act on.** | There are no open alerts in what you see. |
| **Nothing matches.** | The search box has text that no alert contains. Clear it. |
| An error above the table, and **watch degraded** in the top bar | The alert stream failed. The list may be out of date. The console tries again on its own; the error says why it failed. |
| An alert stays after you fixed its cause | The managers check again on their own schedule. Wait a little. If it stays, read its message again: the cause may be something else. |
