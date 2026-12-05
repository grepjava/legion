---
title: GitRepos
summary: Reconcile Legion manifests continuously from a Git repository into a namespace.
pages: /k/GitRepo, /k/GitRepo/*
order: 48
related: apps/resources, apps/services, config/secrets, create/apply
---
A `GitRepo` points Legion at a Git repository and continuously reconciles the YAML manifests inside a path into the `GitRepo`'s namespace. Whenever the repository advances, the spec changes, drift occurs out of band, or a push webhook or **Sync now** triggers a run, the leader fetches the commit, applies changes in dependency order, heals drift, and optionally prunes objects removed from Git.

## Security boundaries

- A `GitRepo` is strictly namespaced: it may only manage `Config`, `Secret`, `Volume`, `NetworkPolicy`, `Build`, `Service`, `Job`, `CronJob`, and `Route` objects inside its own namespace.
- Cluster-scoped kinds, cross-namespace manifests, `RoleBinding`, `Task`, and nested `GitRepo` objects are refused before anything is written.
- SSH URLs require a pinned `spec.hostKey`; HTTP(S) and SSH credentials are read from a namespace `Secret` (`spec.authSecret`) and never appear in logs, status, or diffs. `Secret` payloads are redacted from `status.diff`.
- Pruning (`spec.prune: true`) runs only after a clean fetch and apply, and only removes objects still carrying the label `legion.gitops: <repo name>`.

## Opening it

- In the side bar, choose **Applications** > **GitRepos**. The address is `/k/GitRepo`.
- Choose a GitRepo's name to open its page, `/k/GitRepo/<namespace>/<name>`.

## What it shows

### The list

| Column | What it is |
|---|---|
| **Name**, **Namespace** | The `GitRepo`. |
| **State** | `synced`, `syncing`, `drifted`, `failed`, `suspended`, or `pending`, in colour. |
| **Ref** | Branch, tag, or commit SHA (`HEAD` when omitted). |
| **Commit** | Short commit SHA last reconciled. |
| **Managed** | Count of objects currently managed by this repository. |
| **Last sync** | Timestamp of the latest reconciliation. |

### The detail page

A `GitRepo`'s page has the tabs **Details**, **Events**, and **YAML**.

- **Details**: repository URL, ref, path, interval, prune setting, commit, managed objects with direct links, the unified diff of the latest changes (with `Secret` values redacted), and the 10 most recent sync runs.
- **Events**: state transitions and sync failures recorded for the `GitRepo`.
- **YAML**: the stored object, including full `status`.

Actions on a `GitRepo`:

- **Sync now**: triggers an immediate reconciliation even if the remote commit has not changed (useful to check and heal drift on demand).
- **Suspend** / **Resume**: toggles `spec.suspend` to pause or resume automatic reconciliation.
- **Edit YAML** and **Delete**: edit the repository specification or remove the `GitRepo` (its already-applied objects stay in the namespace).

## Push webhooks

When `spec.webhookSecret` names a `Secret` in the same namespace, Git hosts can trigger immediate syncs by sending `POST /api/gitops/webhook/<namespace>/<name>` to the console/gateway listener with a signed payload:

- **GitHub**: `X-Hub-Signature-256: sha256=<hex>`
- **Gitea / Forgejo**: `X-Gitea-Signature: <hex>`
- **GitLab**: `X-Gitlab-Token: <secret>`

## Example

```yaml
apiVersion: legion/v1
kind: GitRepo
metadata:
  name: prod-apps
  namespace: shop
spec:
  url: https://github.com/example/shop-deploy.git
  ref: main
  path: deploy/prod
  intervalSeconds: 60
  prune: true
```

## CLI

```sh
legion get gitrepo -n shop
legion gitrepo status prod-apps -n shop --diff
legion gitrepo sync prod-apps -n shop --wait
legion gitrepo suspend prod-apps -n shop
legion gitrepo resume prod-apps -n shop
```
