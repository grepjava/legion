---
title: Audit
summary: See who did what to which object, and whether it went through, filtered as legion audit filters it.
pages: /audit
order: 30
related: cluster/operations, config/access
---
The Audit page lists what callers did through the API: who acted, what they did, to which object, and whether it was allowed. Every manager records the requests it served, and the leader keeps them, so the log is the same whichever manager you ask.

## Opening it

- In the side bar, open **Cluster** and choose **Audit**.
- Or press Ctrl+K and type `Audit`.

The page is `/audit`. It loads the last hour once as it opens; after that it loads only when you select **Show**.

## What it shows

### Filters

| Field | What it narrows to |
|---|---|
| **who** | One caller, by the name in their certificate (or `oidc:` name). |
| **action** | One action: `apply`, `delete`, `exec`, `logs`, `port-forward`, `init`, `join`, `join-token`, `issue-user`, `volume-backup`, `volume-restore`, `autolock`. |
| **namespace** | Objects in one namespace. |
| **kind** | Objects of one kind, such as `Service`. |
| **any result** | `ok`, `denied` or `error`. |
| **Since** | `last hour`, `last day`, `last week` or `all kept`. |

At most 200 entries are fetched.

### The table

| Column | What it is |
|---|---|
| **When** | The time of the request, in your browser's time. |
| **Who** | The caller's name, or their kind (a manager, the admin) when it has none. |
| **Action** | What was asked. |
| **Object** | The kind, namespace and name of what it was done to, linked to its page. For an action on a whole kind, the kind's plural follows. |
| **Result** | `ok` (green), `denied` or `error` (red). |
| **Why** | The message: why it was refused or failed. |

The newest come first. Any column sorts, and the search box looks through the entries fetched.

## Tasks

### How to see who changed an object

1. Type its **kind** and **namespace**, and choose a **Since** far enough back.
2. Select **Show**.
3. Search for the object's name in the search box above the table.

### How to find refused requests

Choose `denied` under **any result** and select **Show**. **Why** says what role the caller had and what the action needed.

### How to read the audit from the command line

```sh
legion audit --since 24h --actor alice
legion audit --namespace shop --kind Service --denied
```

## How long entries are kept

The leader keeps entries for 30 days and at most 100 000 of them, by default. The daemon's `--audit-retention-days` and `--audit-max-events` change that.

## Permissions

Only the cluster admin may read the audit log.

## Troubleshooting

- **`More matched than 200: the newest are left out. Narrow the filter or the time.`** More entries matched than are fetched. Choose a shorter **Since** or add a filter.
- **`Nothing matches.`** No entry matches the filters in the time chosen, or the search hides them.
- **A refusal for a user who is not the cluster admin.** Only the cluster admin may read the audit log.
