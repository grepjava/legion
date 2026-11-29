---
title: Configs
summary: Keep configuration files and settings in the cluster and hand them to containers as read-only files or environment variables.
pages: /k/Config, /k/Config/*
order: 20
related: config/secrets, cluster/plugins, apps/services, create/apply
---
A Config holds one value: a configuration file, a setting, a short script. Containers get it as a read-only file or as an environment variable. A Config belongs to one namespace, and only containers of that namespace can use it.

A Config works as a [Secret](/docs/config/secrets) does, but anyone with the `view` role can read it. Put passwords and keys in Secrets, not Configs.

The console also keeps two things of its own as Configs:

- **Notes.** A note written on an object's page is a Config labelled `legion.note: <Kind>/<name>`.
- **Plugins.** A Config labelled `legion.console-plugin: page` is a page added to the console. See [Plugins](/docs/cluster/plugins).

## Opening it

- In the side bar, open **Configuration and access** and choose **Configs**.
- Or press Ctrl+K and type `Configs`.
- To open one Config, select its name in the list. Its page is `/k/Config/<namespace>/<name>`.

The list follows the namespace chosen at the top of the page.

## What it shows

### The list

| Column | What it is |
|---|---|
| **Name** | The Config's name. Select it to open its page. |
| **Namespace** | The namespace it belongs to. |

The count beside the filter says how many rows pass the filter, out of all listed. The list is live. The arrow before a name opens the row on **Lately**, its latest events.

### A Config's page

- **Details**: the version and generation, the UID and the labels. For a note, **A note on** links to the object the note is about.
- **YAML**: the whole object. The value is in `spec.data`, base64-encoded.

## Tasks

### How to create a Config

1. Open [Apply YAML](/apply), or select **Write one** on an empty list.
2. Write the Config, with the value as `text` (or `data` in base64):

```yaml
apiVersion: legion/v1
kind: Config
metadata:
  name: nginx-conf
  namespace: shop
spec:
  text: |
    server {
      listen 80;
      root /usr/local/www;
    }
```

3. Apply it.

A value may be at most 500 KiB. Exactly one of `text` and `data` must be set. Legion stores it as `data`.

### How to use a Config in a container

```yaml
containers:
  - name: web
    image: ghcr.io/example/web:1.0
    configs:
      - name: nginx-conf
        target: /usr/local/etc/nginx/nginx.conf
    env:
      - name: GREETING
        config: greeting
```

Without `target`, the file is at `/run/configs/<name>`. It is mounted read-only.

### How to change a Config

1. Open the Config's page and select **Edit YAML**.
2. Change the value and apply.

The change is written only over the version you opened. Running tasks keep the file they started with until they are replaced: restart the Service to give them the new value. See [Services](/docs/apps/services).

### How to add a note to an object

Notes are written on the object's own page, not here:

1. Open the object (a Service, a Node, a Volume).
2. On **Details**, select **Add a note**.
3. Write it in Markdown, check **Preview**, and select **Save note**.

The note is kept as the Config `note-<kind>-<name>` in the object's namespace, or in `default` for a Node. It is listed here like any other Config.

### How to add or remove a label, find or delete Configs

These work as for every list. See [Secrets](/docs/config/secrets#tasks) for the filter, the labels and deleting several rows at once.

## Permissions

| Role in the namespace | What you can do |
|---|---|
| `view` | List and read Configs. |
| `edit` | Also create, change and delete them, and write notes. |
| `admin` | As `edit`. |

The cluster admin may do everything. See [Access and roles](/docs/config/access).

## Troubleshooting

- **The buttons are disabled with `Read only: your role in NS is view`.** You may read Configs there but not change them.
- **spec: set exactly one of data and text**, **`spec.data: not valid base64`**, or a size above 512000 bytes: as for [Secrets](/docs/config/secrets#troubleshooting).
- **A Config you did not write appears in the list.** It may be a note (label `legion.note`) or a plugin's page (label `legion.console-plugin`). Deleting it removes the note or the plugin.
