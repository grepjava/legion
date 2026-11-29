---
title: Backup targets
summary: Add, change and delete the places Volumes are backed up to: a ZFS host over SSH, a directory on the node, or an S3-compatible bucket.
pages: /backup-targets, /k/BackupTarget, /k/BackupTarget/*
order: 70
related: storage/volume-protection, storage/volumes, config/secrets
---
A **backup target** (`BackupTarget`) is a place where Volumes are backed up on a schedule. It is cluster-wide: every namespace's Volumes can use it. A Volume picks a target on its [Protection](/docs/storage/volume-protection) tab, with how often to back up and how many backups to keep.

There are three kinds:

- **A ZFS host over SSH.** Each Volume is received into `DATASET/NAMESPACE.VOLUME` on that host, incrementally after the first backup.
- **A directory on the node holding the data.** Each backup is a whole file under `PATH/NAMESPACE.VOLUME/`. You mount the directory yourself on every node that holds data, for example over NFS or from a second disk.
- **An S3-compatible bucket** (AWS S3, MinIO, Garage, Ceph's RGW, R2, B2 and others). Each backup is a whole object at `PREFIX/NAMESPACE.VOLUME/SNAPSHOT.zfs`.

## Opening it

- In the side bar, choose **Storage and images**, then **Backup targets**.
- On a Volume's **Protection** tab, when no target exists, choose **Add one**.

Each target also has a page at `/k/BackupTarget/_/<name>`. Open it from the target's name in the table.

## What it shows

The **Backup targets** page lists the targets. It updates live.

| Column | What it shows |
|---|---|
| **Name** | The target's name, linked to its page. |
| **Kind** | **ZFS over SSH**, **S3 bucket** or **Directory**. |
| **Where** | For SSH, `user@host:port dataset`. For a directory, "PATH on the node holding the data". For S3, `s3://bucket/prefix/ at endpoint`. |
| (actions) | **Change** and **Delete**. |

**Add a target** above the table opens the form.

A target's own page shows **Where** and **Kind**, its **Version**, **UID** and **Labels**, and a **YAML** tab. It offers **Edit YAML** and **Delete**.

The generic list at `/k/BackupTarget` shows **Name**, **Where** and **Kind**.

## Tasks

### How to make the key's Secret

A target's key is kept in a Secret, as the Secret's text: the SSH private key for a ZFS host, the secret access key for a bucket. On [Apply YAML](/apply), apply one such as this, the key pasted under `text: |` as its file holds it:

```
apiVersion: legion/v1
kind: Secret
metadata: { name: backup-key, namespace: default }
spec:
  text: |
    -----BEGIN OPENSSH PRIVATE KEY-----
    ...
    -----END OPENSSH PRIVATE KEY-----
```

Reading and changing Secrets takes the `edit` role in their namespace. See [Secrets](/docs/config/secrets).

### How to add a ZFS host over SSH

1. Make a Secret holding the SSH private key: see [How to make the key's Secret](#how-to-make-the-key-s-secret).
2. Choose **Add a target**.
3. Type a **Name**, for example `offsite`.
4. Under **Kind**, choose **A ZFS host over SSH**.
5. Type the **Host**, **Port** (22 by default) and **User** (`root` by default). The user must be allowed to run `zfs receive`, `zfs list` and `zfs destroy` under the dataset.
6. Type the **Dataset**, for example `tank/backups`.
7. Type the **Key Secret namespace** and **Key Secret name** of the Secret from step 1.
8. Paste the **Host key** as `ssh-keyscan` prints it, without the host name, for example `ssh-ed25519 AAAA…`. No other host key is believed.
9. Choose **Review the change**. Check the diff, then choose **Add the target**.

```yaml
apiVersion: legion/v1
kind: BackupTarget
metadata:
  name: offsite
spec:
  ssh:
    host: backup.example.org
    port: 22
    user: root
    dataset: tank/backups
    keySecret: { namespace: default, name: backup-key }
    hostKey: ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAA...
```

### How to add a directory

1. Mount the directory on every node that holds Volume data.
2. Choose **Add a target**, type a **Name**, and choose **A directory on the node holding the data**.
3. Type the **Path**. It must start with `/`, for example `/mnt/backups`.
4. Choose **Review the change**, then **Add the target**.

### How to add an S3-compatible bucket

1. Make a Secret holding the secret access key: see [How to make the key's Secret](#how-to-make-the-key-s-secret).
2. Choose **Add a target**, type a **Name**, and choose **An S3-compatible bucket**.
3. Type the **Endpoint**, starting with `http://` or `https://` and with no path, for example `https://s3.eu-west-1.amazonaws.com`.
4. Type the **Region**. Use `us-east-1` for services that have no regions of their own.
5. Type the **Bucket**, and optionally a **Prefix** such as `legion/prod`.
6. Type the **Access key ID**, and the **Secret key Secret namespace** and **Secret key Secret name**.
7. Tick **Name the bucket in the host (bucket.endpoint), for services that take no other** if your service needs `bucket.endpoint` addresses.
8. Choose **Review the change**, then **Add the target**.

```yaml
apiVersion: legion/v1
kind: BackupTarget
metadata:
  name: bucket
spec:
  s3:
    endpoint: http://minio.lan:9000
    region: us-east-1
    bucket: legion-backups
    prefix: legion/prod
    accessKeyId: AKIAEXAMPLE
    secretKeySecret: { namespace: default, name: s3-key }
```

### How to change a target

1. Choose **Change** on its row. The form opens with its settings. The name cannot change.
2. Change the fields, choose **Review the change**, then **Save**.

**Cancel** closes the form without saving.

### How to delete a target

1. Choose **Delete** on its row.
2. The console asks: "Delete backup target offsite? Volumes backed up to it stop being backed up; what it holds stays." Type the name to confirm.

### How to back up a Volume to a target

Open the Volume's [Protection](/docs/storage/volume-protection) tab, tick **Back it up to a target**, pick the target and save. The Volume's **Data** tab then lists what the target holds of it, with **Restore…** on each backup.

## Permissions

Backup targets are cluster-wide, so only the cluster admin may add, change or delete them. For other users, **Add a target**, **Change** and **Delete** are hidden, and the page shows the reason, "only an admin changes what is cluster-wide".

## Troubleshooting

**"No backup target yet."** None exists. Choose **Add a target**.

**Review the change is disabled.** A required field is empty. SSH needs a name, host, user, dataset, key Secret name and host key. S3 needs an endpoint starting with `http://` or `https://`, a bucket, an access key ID and a Secret name. A directory needs a path starting with `/`.

**"It changed meanwhile: review the change again."** Someone changed the target after your review. Review again, then save.

**A Volume's backups fail.** The Volume's **Data** tab shows the error beside **Scheduled backups**. Check that the key Secret exists, that the host key matches, that the directory is mounted on the node holding the data, or that the bucket and credentials are right.
