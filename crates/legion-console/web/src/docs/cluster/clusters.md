---
title: Clusters
summary: Move between the consoles of several clusters and see who you are signed in as on each.
pages: /clusters
order: 50
related: cluster/settings, config/access, start/signing-in
---
Each Legion cluster serves its own console. Several clusters are "one console" by knowing each other: each lists the others in its [console settings](/docs/cluster/settings), and the side bar moves you between them. A console never holds another cluster's sessions or acts there for you.

- **Signed into separately.** Each console has its own session, by its own sign-in: a code from that cluster's CLI, or its own single sign-on.
- **Rights are each cluster's.** What you may do on a cluster comes from its own RoleBindings. Nothing is carried across.

## Opening it

- In the side bar, open **Clusters** and choose **All clusters**. The section is shown once the settings list other clusters.
- The page is `/clusters`.

The **Clusters** section also lists each other cluster by name. Selecting one opens the same page on that cluster: from the list of Services here to the list of Services there.

## What it shows

| Column | What it is |
|---|---|
| **Cluster** | The cluster's name, linked to its console. This one says `(here)`. |
| **Signed in as** | Your name on that cluster. |
| **Access** | What you may do there: `admin everywhere`, `reads everywhere`, `no namespaces`, or each namespace and your role in it, as `shop: edit, web: view`. |

For another cluster, the row may instead say:

| Shown | Meaning |
|---|---|
| `Asking…` | The console is asking that cluster who you are. |
| **Sign in** | You are not signed in there. Select it to sign in. |
| `Cannot tell: WHY.` with **Open it** | The cluster could not be asked: it is down, does not list this console back, or the browser kept the session from it. |

## Tasks

### How to set up several clusters

1. On each cluster's [Console settings](/settings), give it a **Cluster name**.
2. In **Other clusters**, list the other consoles, one a line, as `Name | https://console-address`.
3. Do the same on every cluster, so each lists the others back.

### How to sign in to another cluster

Select **Sign in** on its row, and sign in as that cluster asks. With single sign-on, the identity provider usually remembers you, so it is one click.

## Requirements

- **Listed back.** A console tells another who you are only if its own settings list that console.
- **One site.** The session cookie is `SameSite=Strict`. The Clusters page sees a session only where the consoles are on one site, such as `a.console.example.org` and `b.console.example.org`. Elsewhere, it shows **Sign in**.
- **Their own host names.** Browsers send cookies by host, not by port. Two clusters' consoles on one host would receive each other's cookies: give each its own host name.

## Permissions

Anyone signed in can open the page. What it shows for each cluster is what that cluster's bindings give you.

## Troubleshooting

- **No Clusters section in the side bar.** The console settings list no other cluster.
- **`Cannot tell: ...` for a cluster that is up.** That cluster's settings may not list this console back, or the two consoles are not on one site.
- **Always Sign in, though you signed in there.** The consoles are on different sites, so the browser does not send that session to this page. Use the link to open the cluster.
