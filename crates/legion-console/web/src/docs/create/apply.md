---
title: Apply YAML
summary: Write, paste or edit objects as YAML, see the server's diff of what would change, and apply them.
pages: /apply
order: 50
related: create/deploy, create/import, apps/resources, apps/services
---
Apply YAML takes one or more objects as `legion apply` takes them, any kind the API knows, and applies them. Before you apply, it shows what the server would store, as a unified diff against what is stored now, so you see each change before it is made. The same page edits one object that is there: **Edit YAML** on any object's page opens it here.

## Opening it

- In the side bar, choose **Create** > **Apply YAML**. The address is `/apply`.
- On an object's page, choose **Edit YAML**. The page opens on `/apply?kind=<Kind>&namespace=<ns>&name=<name>`, filled with that object's manifest.
- On an empty list of Jobs, CronJobs, Volumes, Secrets, Configs, Routes or NetworkPolicies, choose **Write one**.
- Drop a `.yaml`, `.yml` or `.json` file anywhere in the console, away from a field that takes files. It opens here. (A file named like `compose.yaml` or `docker-compose.yml` opens on [Import compose](/docs/create/import) instead.)

## What it shows

The heading is **Apply YAML**, or **Edit** and the object's kind and name (a link to its page) when you edit one.

| Element | What it is |
|---|---|
| **Insert starter:** | Buttons that fill the editor with an example: **Service**, **ZFS Volume** and **GHCR Build**, in the namespace chosen at the top of the console (or `default`). Not shown when you edit an object. |
| Editor | The YAML. Objects are separated by `---`. Drop a text file on it to read the file in. |
| **Show changes** | Asks the server what applying would do (a dry run). |
| **Apply** | Applies the YAML. |
| **Live dry-run diff** | Ticked (the default), the preview is asked for again about half a second after you stop typing. |
| Preview | **Dry-run preview** after a dry run, **Apply result** after an apply. |

The preview lists each object by its key, `Kind/namespace/name`, with what happened or would happen to it:

| Result | Meaning |
|---|---|
| `created` | The object is new. |
| `updated` | The object was there and changes. |
| `unchanged` | The object is there as written. |

After a dry run it says `would be {result}`; after an apply, `{result}, version {version}`. Under each is the diff, lines added in green and removed in red, or `No manifest changes.`

When you edit an object, the line under the heading says `Applied only over version {version}: if it changes meanwhile, nothing is written.`

### The starters

```yaml
apiVersion: legion/v1
kind: Service
metadata:
  name: web
  namespace: default
spec:
  replicas: 2
  pod:
    containers:
      - name: web
        image: ghcr.io/daemonless/nginx:latest
        ports:
          - name: http
            containerPort: 80
```

The **ZFS Volume** starter is a 10Gi Volume named `pgdata`. The **GHCR Build** starter is a Build of an inline Containerfile, pushed to `ghcr.io/your-org/jail-app:v1`; change the image to a repository you can push to. See [Builder](/docs/create/builder).

## Tasks

### How to apply objects

1. Open **Create** > **Apply YAML**.
2. Paste or write the objects, or choose a starter. Give each its `apiVersion: legion/v1`, `kind`, `metadata` (`name`, and `namespace` for kinds in one) and `spec`.
3. Read the preview. With **Live dry-run diff** ticked it follows your typing; else choose **Show changes**.
4. Choose **Apply**.

The server checks every object by the same rules as `legion apply`. If one is refused, the message names the field and why, for example `spec.replicas: a global service runs one task per node and takes no replica count`.

### How to edit an object

1. On the object's page, choose **Edit YAML**.
2. Change the YAML. The preview shows the diff against what is stored.
3. Choose **Apply**.

The change is written only over the version you opened. If someone changed the object since, nothing is written, and the page says `It changed after you opened it; reload the page to edit what is stored now.` Reload the page, make your change again on what is stored now, and apply.

### How to check YAML without applying it

1. Untick **Live dry-run diff** if you do not want a preview while you type.
2. Choose **Show changes**. Nothing is written.

### How to open a file

Drop the file on the editor, or anywhere in the console. Text files up to 2 MB are read into the editor.

## Permissions

To apply, you need the `edit` or `admin` role in at least one namespace, or to be the cluster admin. The server then checks each object against your role in its namespace. Cluster-wide kinds need the cluster admin. A user with only `view` roles sees `Read only: your roles let you look, not change.`, and the buttons are disabled.

## Troubleshooting

| What you see | What it means |
|---|---|
| `Write or paste YAML on the left to preview the unified server diff before applying.` | The editor is empty, or no preview has been asked for yet. |
| An error naming a field | The server refused the object. Change that field. |
| A message ending `It changed after you opened it; reload the page to edit what is stored now.` | Someone changed the object while you edited it. Reload. |
| A permission error for one object | Your role does not let you write in that object's namespace. |
| The preview does not change as you type | **Live dry-run diff** is unticked, or the YAML is what you last applied. Choose **Show changes**. |
