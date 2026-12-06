---
title: Secrets
summary: Keep passwords, keys and tokens in the cluster and hand them to containers as read-only files or environment variables.
pages: /k/Secret, /k/Secret/*
order: 10
related: config/configs, config/access, apps/services, create/apply
---
A Secret holds one opaque value: a password, a private key, a token, a registry login. Containers get it as a read-only file or as an environment variable. A Secret belongs to one namespace, and only containers of that namespace can use it.

A Secret is like a [Config](/docs/config/configs) in every way but one: reading a Secret takes the `edit` role, while reading a Config takes only `view`.

## Opening it

- In the side bar, open **Configuration and access** and choose **Secrets**.
- Or press Ctrl+K and type `Secrets`.
- To open one Secret, select its name in the list. Its page is `/k/Secret/<namespace>/<name>`.

The list follows the namespace chosen at the top of the page. With **All I can see**, it lists the Secrets of every namespace where you may read them.

## What it shows

### The list

| Column | What it is |
|---|---|
| **Name** | The Secret's name. Select it to open the Secret's page. |
| **Namespace** | The namespace it belongs to. |
| **Source** | `static`, or the external provider (`vault`, `aws`, `s3`, `age`). |
| **State** | For external Secrets: `synced`, `pending`, or `error`. |
| **Last sync** | When the leader last synced the value from its source. | The count beside the filter (for example `3 of 3, live`) says how many rows pass the filter. The list is live: a Secret made or deleted elsewhere appears or goes at once.



### A Secret's page

The page has two views:

- **Details**: the version (the store's version of the last write, and the generation, which counts changes to the spec), the UID, and the labels.
- **YAML**: the whole object, as `legion get secret NAME -o yaml` prints it.

> **Important:** The value is stored base64-encoded in `spec.data`, not encrypted on the page. The YAML view shows it to anyone who may read Secrets in the namespace. Base64 is an encoding, not protection.

Secrets have no notes section on their page, unlike most kinds.

## Tasks

### How to create a Secret

1. Open [Apply YAML](/apply). An empty list's **Write one** link opens it too.
2. Write the Secret. Give the value as `text`, or as `data` in base64 for binary values:

```yaml
apiVersion: legion/v1
kind: Secret
metadata:
  name: db-password
  namespace: shop
spec:
  text: change-me
```

3. Apply it. Legion stores the value as `data` (base64) whichever way it was given.

A value may be at most 500 KiB. Exactly one of `text` and `data` must be set.

The Images page can also save a registry login as a Secret (**Save GHCR / Registry Credentials Secret**). See [Images](/docs/storage/images).

### How to use a Secret in a container

Name it in the container's `secrets` to get it as a file, or in an `env` entry to get it as a variable:

```yaml
containers:
  - name: app
    image: ghcr.io/example/app:1.0
    secrets:
      - name: db-password            # at /run/secrets/db-password
      - name: tls-key
        target: /usr/local/etc/app/key.pem
    env:
      - name: DB_PASSWORD
        secret: db-password
```

The file is mounted read-only. Without `target`, it is at `/run/secrets/<name>`.

### How to change a Secret

1. Open the Secret's page.
2. Select **Edit YAML**. The editor opens with the Secret as it is stored.
3. Change `data`, or replace it with `text`, and apply.

The change is written only over the version you opened. If someone changed the Secret meanwhile, nothing is written and you are told.

A running task keeps the value it started with. The node reads Secrets once, as a pod starts, so restart the Service—or set `spec.update.rollOnDataChange: true` on the Service to roll tasks automatically whenever a referenced Config or Secret changes. On the node, the files are kept on a memory file system of the task's own, never on disk.

### External and `age`-encrypted Secrets

Instead of storing static plaintext in `spec.text` or `spec.data`, a Secret can set `spec.external` so the Raft leader keeps `spec.data` synced from an upstream provider or decrypts an `age` v1 ciphertext committed in Git:

- **Vault / OpenBao** (`spec.external.vault`): `addr`, `path`, optional `key`, `authSecret`, optional `namespace` and `caSecret`.
- **AWS Secrets Manager** (`spec.external.aws`): `region`, `secretId`, optional `key`, `versionStage`, `authSecret`, optional `endpoint`.
- **S3-compatible object** (`spec.external.s3`): cluster `BackupTarget` via `target` (requires `BackupTarget` read RBAC) or inline `endpoint`/`bucket`/`authSecret`, plus object `key`.
- **`age` decryption** (`spec.external.age`): `keySecret` (same-namespace Secret holding the X25519 private key) and `ciphertext` (ASCII-armored or base64 binary).

Use `legion secret age-keygen`, `legion secret encrypt --recipient age1... --name NAME -n NS --key-secret KEY`, and `legion secret sync NAME [-n NS] [--wait]` (or **Sync now** on the Secret's page) to manage them. If a remote provider is unreachable, Legion retains the last successfully synced value, raises the `external-secret-sync-failed` alert, and retries with exponential backoff.

### How to add or remove a label

On the **Details** view, type `key=value` in the **New label** field and select **Add**. Select **×** beside a label to remove it. Each label links to the list of Secrets that carry it.

### How to delete Secrets

- One Secret: on its page, select **Delete** and confirm.
- Several: in the list, select the check box of each row (or the one in the header for every row shown), then select **Delete** in the toolbar. The confirmation names each one.

### How to find Secrets

Type in the filter box above the list:

- A word matches names (and `namespace/name`).
- `key=value` matches a label, `key!=value` its absence or another value, and `!key` objects without that label.

All terms must hold. The filter is kept in the page's address, so a reload or a shared link keeps it.

## Permissions

| Role in the namespace | What you can do |
|---|---|
| `view` | Nothing: Secrets are not listed, and opening one is refused. |
| `edit` | List, read, create, change and delete Secrets. |
| `admin` | As `edit`. |

The cluster admin may do everything. See [Access and roles](/docs/config/access).

## Troubleshooting

- **Secrets in some namespaces are not shown.** Reading Secrets takes `edit`. Where you have only `view`, the list says so and names those namespaces.
- **`user NAME has role view in namespace NS; to read Secrets takes edit`.** You chose a namespace where you have `view`. Ask a namespace admin for `edit`.
- **The buttons are disabled with `Read only: ...`.** Your role does not let you change objects there. The reason is the text after `Read only:`.
- **spec: set exactly one of data and text.** The Secret gave both, or neither.
- **`spec.data: not valid base64`.** Encode the value with `base64`, or give it as `text`.
- **`spec: N bytes is above the 512000-byte limit`.** The value is larger than 500 KiB.
- **`namespace legion-system is reserved for Legion`.** Legion keeps its own Secrets (console sessions, settings, join tokens) there. Choose another namespace.
