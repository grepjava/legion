---
title: Operations
summary: Run the cluster as its admin: the certificate authority and its rotation, join tokens, autolock, backups of the control state, and users' credentials.
pages: /cluster
order: 20
related: cluster/nodes, concepts/high-availability, config/access, cluster/audit
---
The Operations page holds what the cluster admin runs the cluster with, as the CLI does it: the certificate authority (CA) and its rotation, the join tokens, autolock, a backup of the control state, and credentials for users.

The managers themselves (who leads, who votes, the witness) are shown on the [Overview](/) and handled on each manager's [Node](/docs/cluster/nodes) page. See [Managers and leadership](#managers-and-leadership) below.

## Opening it

- In the side bar, open **Cluster** and choose **Operations**.
- Or select **Operations** on the Overview's **Managers** tile, or press Ctrl+K and type `Operations`.

The page is `/cluster`. For anyone but the cluster admin it says `Only an admin runs the cluster.`

## What it shows

### Certificate authority

**Issuing:** gives the first 12 digits of the digest of the CA that signs certificates now. During a rotation it also says `rotating from DIGEST since TIME: N of M moved`.

A table lists every holder of a certificate:

| Column | What it is |
|---|---|
| **Holder** | The manager or node. |
| **Kind** | What kind of holder it is. |
| **Its CA** | The digest of the CA its certificate is from: green when it is the issuing one, amber while it still has the old one. |

The table can be searched and sorted, and is followed live during a rotation.

### Join tokens

One row each for `worker` and `manager`. The token is hidden (`••••••••`) until you select **Show**.

### Autolock

With autolock on, a manager that restarts starts only once it is given the key with `legion unlock`. After **Show**, the page says `On; key:` with the key, or `Off.`

### Backup

**Download a backup** saves the control state: every object, the Secrets, and the cluster's keys and join tokens, as `legion restore` takes it.

**Restoring the cluster from a backup** opens the steps for a restore, which is done on a manager's host, not here.

### Users

A form to create a user's credentials: **name**, a role (`no role yet`, `view`, `edit` or `admin`), **in namespace**, and **days** valid.

## Tasks

### How to rotate the CA

1. Under **Certificate authority**, select **Rotate the CA**.
2. Confirm. The confirmation says: `Every node moves to a new CA by itself, the old one trusted until all have. Then users' certificates and copies of admin.pem from before are refused: issue them again.`
3. Watch **Its CA** turn green for each holder. The button stays disabled until the rotation is done.

When every holder has moved, issue users' certificates again, and copy the new `admin.pem` where you use it.

### How to get or rotate a join token

- To see a token, select **Show** on its row.
- To make a new one, select **Rotate** and confirm. The one before stops working.

A node joins with the token:

```sh
legion join LGN-1-... --manager n1.example.org:7470            # a worker or manager
legion join --witness --manager n1.example.org:7470 LGN-1-...  # a witness
```

### How to turn autolock on or off

- **Show**: says whether autolock is on, and the key if it is.
- **Turn on**: asks first, then shows the key. Keep it safe: a manager restarted from then on starts only after `legion unlock` with it.
- **New key**: asks first; the key before stops working.
- **Turn off**: asks first; managers then start without the key.

### How to back up the control state

Select **Download a backup**. Keep the file as safe as the CA's key: it holds the Secrets and join tokens.

A backup does not hold each manager's keys (keep each manager's `pki` directory) nor any Volume's data (back those up from each Volume's page).

### How to restore the cluster from a backup

A restore replaces a stopped manager's store, so it is done on that manager's host:

1. Stop its daemon: `service legion stop`
2. Restore the backup into its data directory: `legion restore legion-backup-….json --data-dir /var/db/legion` (add `--unlock-key-file` with autolock on; the old store is kept beside the new one).
3. Start its daemon: `service legion start`. It is now the cluster's only manager.
4. Have the other managers join it again, each from an empty data directory, with a manager join token from it.

### How to create credentials for a user

1. Under **Users**, type the user's **name** (a DNS label, such as `alice`).
2. To give them a role now, choose it and type the namespace. A role and a namespace go together. Choose `no role yet` to make a RoleBinding later.
3. Optionally, type how many **days** the certificate is valid. Empty, it is 90 days.
4. Select **Create credentials**.

The browser saves `NAME.pem`, and the page says how long it is valid and which RoleBinding was made. Hand the file to the user for `--identity`. It is not shown again, and nothing keeps it.

## Managers and leadership

The console shows the managers in three places:

- **The top bar** shows `quorum` while there is a leader, `no leader` while there is none. Its tooltip says how many managers vote, the Raft term and the store version.
- **The Overview's Managers tile** says `Leader elected` or `No leader`, and lists each manager by address, tagged `leader`, `learner` (not voting yet) or `witness`.
- **Each manager's Node page** has **Lead**, to hand leadership to it, and **Demote**. A worker's has **Promote**.

What is done where:

| To | Do |
|---|---|
| Hand leadership to another manager | **Lead** on its Node page, or `legion node lead NAME`. |
| Make a worker a manager | **Promote** on its Node page. |
| Make a manager a worker | **Demote** on its Node page, checked first. |
| Prefer a manager as leader | Label its Node `legion.lead=true`. |
| Add a manager or a witness | `legion join` on the new machine, with a manager token from this page. |
| Remove a manager | Drain it, then **Delete** on its Node page. |
| Remove a witness | **Remove** beside it on the Overview's **Managers** card, or `legion delete node NAME` from the CLI: a witness has no Node page. |
| Find single points of failure | The [Availability](/availability) page, or `legion ha`. |

### Upgrading

The console has no upgrade function. Upgrade one machine at a time: the managers first, then the workers. Before upgrading or rebooting the leader's machine, hand leadership to another manager with **Lead**, so nothing waits on an election. Label the manager meant to lead `legion.lead=true`, and it leads again once it is back and has caught up.

## Permissions

Everything on this page is the cluster admin's alone. For anyone else its buttons are disabled, with the reason in their tooltip, and the API refuses the requests (`only the cluster admin may`).

## Troubleshooting

- **`Only an admin runs the cluster.`** You are not signed in as the cluster admin.
- **Rotate the CA stays disabled.** A rotation is under way. Wait for every holder to move.
- **A holder stays amber.** That node has not taken its new certificate. It may be down: check it on the Nodes page.
- **`a role and a namespace go together`.** Give both, or neither.
- **`user name: ...`.** The name is not a DNS label: use lowercase letters, digits and `-`.
