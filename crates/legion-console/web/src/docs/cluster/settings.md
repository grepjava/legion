---
title: Console settings
summary: Set this cluster's console for everyone using it: its name, a banner, side-bar links, other clusters, the default namespace and the session length.
pages: /settings
order: 40
related: cluster/clusters, cluster/plugins, start/signing-in
---
Console settings apply to everyone using this cluster's console. They are the same settings `legion console configure` sets, and are kept in the cluster, so every manager's console shows them.

Settings that are your own, not everyone's (the colour theme, the density, pinned pages, the language), are kept in your browser and set where they are shown: the top bar and the side bar.

## Opening it

- In the side bar, open **Cluster** and choose **Console settings**.
- Or press Ctrl+K and type `Console settings`.

The page is `/settings`. The form is shown once the settings are read, so nothing typed before then is overwritten.

## What it shows

| Field | What it sets |
|---|---|
| **Cluster name** | This cluster's name, at the top of the side bar and in every page's title, for example `Services · prod-east · Legion`. Up to 500 characters. |
| **Banner**: **Text** | A line shown above every page, the sign-in page included. Empty for none. Up to 500 characters. |
| **Banner**: **Level** | `info`, `warning` or `danger`: the banner's colour. |
| **Links** | Links in the side bar's **Links** section, one a line, as `Label \| https://address`. They open in a new tab. |
| **Other clusters** | Other clusters' consoles, one a line, as `Name \| https://console-address`. They appear in the side bar's **Clusters** section and on the [Clusters](/clusters) page. |
| **Default namespace** | The namespace users start in, if they may read it. |
| **Session length** | How long a console session lasts, from `5m` to `168h`. Empty for 12h. |

A session never lasts longer than the certificate it was signed in with.

## Tasks

### How to name the cluster and set a banner

1. Type the **Cluster name**.
2. Type the banner's **Text** and choose its **Level**, for example a `warning` banner saying `Production: changes are audited`.
3. Select **Save**.

The banner shows at once for you, and on the next page others load.

### How to add side-bar links

In **Links**, write one link a line:

```
Runbook | https://wiki.example.org/runbook
Grafana | https://grafana.example.org
```

Select **Save**. The last `|` on a line separates the label from the address.

### How to list other clusters

In **Other clusters**, write one console a line:

```
prod-west | https://west.console.example.org
staging | https://staging.console.example.org
```

Select **Save**. For the Clusters page to show who you are on another cluster, that cluster's settings must list this one back. See [Clusters](/docs/cluster/clusters).

### How to change the session length

Type a length such as `8h` or `30m` in **Session length** and select **Save**. New sessions last as long as set here; sessions already open keep theirs.

### How to set the settings from the command line

```sh
legion console settings            # print them
legion console configure -f console.yaml
```

## Permissions

Anyone signed in can read the settings. Only the cluster admin may save them: for others, **Save** is disabled with `only an admin changes what is cluster-wide`.

## Troubleshooting

- **`link line N: write Name | https://address`** or **`cluster line N: write Name | https://address`.** Line N has no `|`, or nothing before it.
- **The form stays greyed out.** The settings could not be read; the error is shown under the form.
- **A user does not start in the default namespace.** They have no role in it, so they start in **All I can see**.
- **A session ended sooner than the length set.** Sessions open before the change keep their old length, and none outlasts its certificate.
