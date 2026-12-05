---
title: Builds
summary: Follow the image builds that builder nodes run, read their logs, and see what each one pushed.
pages: /k/Build, /k/Build/*
order: 60
related: create/builder, storage/images, apps/services, config/image-policies, config/secrets
---
A **Build** builds one OCI image and pushes it to a registry. Its source is a Git repository (a URL, a branch or tag, and a directory), or a Containerfile written out with nothing beside it. Once pushed, a Build can roll a Service out to the new image, pinned to the digest it pushed.

A Build runs once. To build again, make another Build. Builds run on nodes labelled `legion.builder=true`, one build at a time on each. A Build waits while no such node is free.

You start a Build from the [Builder](/docs/create/builder), from a Service's **Build a new image** button, or from the **Package & Push to GHCR** tab of [Images](/docs/storage/images). This topic covers the list of Builds and each Build's page.

## Opening it

- In the side bar, choose **Storage and images**, then **Builds**.
- From the **Recent Build runs** table on the Images page, choose a Build's name.
- When you start a Build in the console, its log opens in the workbench.

The list is at `/k/Build`. A Build's page is at `/k/Build/<namespace>/<name>`. A link with `?tab=buildlog` opens its log.

## What it shows

### The list

| Column | What it shows |
|---|---|
| **Name** | The Build's name, linked to its page. |
| **Namespace** | Its namespace. |
| **Phase** | `Pending`, `Running`, `Succeeded` or `Failed`, in colour. |
| **Image** | Where it pushes, `registry/repository:tag`. |
| **Source** | The Git URL, or **Containerfile**. |
| **Node** | The builder node, once one took it, linked to the node. |
| **Pushed** | The pushed image, pinned to its digest. |
| **Why** | Why it waits, or why it failed. |

The filter takes words, which match names, and labels as `key=value`, `key!=value` or `!key`. Click a heading to sort. Open a row with its arrow to see what happened to the Build **Lately**. Tick rows to delete several at once.

### A Build's page

At the top are **Keep build log open** and **Keep events open**, which open the log or the events in the workbench and keep them open as you move around the console. Below them are **Edit YAML** and **Delete**.

| Tab | What it holds |
|---|---|
| **Details** | Notes, and the facts from the list: **Phase**, **Image**, **Source**, **Node**, **Pushed**, **Why**, then **Version**, **UID** and **Labels**. |
| **Log** | The build's output. |
| **Events** | Each change of phase, followed live. |
| **YAML** | The whole object. Its status holds the digest pushed, whether the image was signed and attested (`attested`), when it started and ended, and the end of its log. |

The **Log** tab says what it is doing above the log:

| Message | Meaning |
|---|---|
| "Waiting for a builder node." | The Build is `Pending`. No log yet. |
| "reading…" | The console is fetching the log. |
| "following" | The Build is `Running`. New output appears as the node writes it. |
| "ended" | The log stream closed. |
| "The build succeeded." | The Build is `Succeeded`. |
| "The build failed: …" | The Build is `Failed`, with the reason. |

The log scrolls to the end as it grows. Scroll up to stop it following; scroll back to the bottom to follow again. After a Build ends, the log shows the last 32 KiB its status kept.

## Tasks

### How to follow a running build

1. Open the Build's page and choose **Log**.
2. To keep it open while you work elsewhere, choose **Keep build log open**.

### How to see what a build pushed

1. Open the Build's page.
2. **Pushed** gives the image pinned to its digest. The full digest is under `status.digest` on the **YAML** tab.

### How to build again

A Build runs once. Start a new one from the [Builder](/docs/create/builder), or copy this one in [Apply YAML](/docs/create/apply) under a new name:

```yaml
apiVersion: legion/v1
kind: Build
metadata:
  name: web-2
  namespace: shop
spec:
  source:
    git:
      url: https://github.com/example/web.git
      ref: main
      path: .
  image: ghcr.io/example/web:v2
  pushSecret: ghcr-cred
  rollout:
    service: web
```

`pushSecret` names a Secret holding the registry login as a Docker config. When `spec.image` targets the built-in cluster registry (`local://<namespace>/<name>:<tag>`), omit `pushSecret`: the manager mints a scoped short-lived token automatically. `signingKeySecret` names a Secret holding a P-256 private key: the image is then pushed signed, with SLSA provenance and an SPDX SBOM attested, as an [image policy](/docs/config/image-policies) can require. `rollout.container` names the container to change when the pod has more than one.

### How to delete a Build

1. On its page, choose **Delete** and confirm. Or tick it in the list and choose **Delete**.

Deleting a Build does not remove the image it pushed.

## Permissions

Anyone who may write Services in a namespace may write Builds there: the `edit` or `admin` role, or cluster admin. Any role in the namespace lets you see Builds and their logs.

## Troubleshooting

**A Build stays Pending.** No node labelled `legion.builder=true` is ready and free. Label a FreeBSD node with `legion.builder=true` on its page, or wait for the running build to end.

**A Build failed.** Read **Why** and the end of the **Log**. Common causes are a Git URL the node cannot reach (a repository is read with no login), a push without a valid login Secret, and a failing `RUN` step.

**It failed when the node or the leader went away.** The build session ending early, the node being lost or the leader changing fail the Build, saying so. Start a new Build.

**"No Builds here yet."** No Build exists in this namespace.
