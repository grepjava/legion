---
title: Access and roles
summary: Give users and groups the view, edit or admin role in a namespace with RoleBindings, and see how the console decides what you may do.
pages: /k/RoleBinding, /k/RoleBinding/*
order: 40
related: config/workload-identity, config/namespaces, cluster/operations, cluster/clusters, start/signing-in
---
Legion has two kinds of callers:

- **The cluster admin** (and the managers themselves) may do everything, in every namespace and on cluster-wide objects.
- **A user** may act only in namespaces where a RoleBinding gives them, or a group of theirs, a role. A user never changes cluster-wide objects: Nodes, Namespaces, ImagePolicies, AlertReceivers and BackupTargets.

Rights live in the RoleBindings, not in a user's certificate. Deleting a binding takes its rights away at once.

## Roles

Each role includes the ones before it.

| Role | May |
|---|---|
| `view` | Read every object in the namespace except Secrets. |
| `edit` | Also read Secrets, and create, change and delete objects. |
| `admin` | Also create, change and delete the namespace's RoleBindings. |

When several bindings name a user in one namespace (their own and their groups'), the highest role counts.

## Opening it

- In the side bar, open **Configuration and access** and choose **RoleBindings**.
- Or press Ctrl+K and type `RoleBindings`.
- To open one, select its name. Its page is `/k/RoleBinding/<namespace>/<name>`.

## What it shows

### The list

| Column | What it is |
|---|---|
| **Name** | The binding's name. |
| **Namespace** | The namespace it gives a role in. |
| **User** | The user it names, if it names one. |
| **Group** | The group it names, if it names one. |
| **Role** | `view`, `edit` or `admin`. |

A binding names a user or a group, never both. The list is live.

### A RoleBinding's page

**Details** shows the user or group and the role, the version, UID and labels, and any notes. **YAML** shows the whole object.

## Who a binding names

- **A certificate user**: the name in their certificate, a DNS label such as `alice`.
- **A single sign-on user**: `oidc:` followed by what the identity provider calls them, by default their verified e-mail, for example `oidc:alice@example.com`.
- **A group**: as the identity provider names it, for example `Shop Team`. Groups match exactly, case included. A user's groups are those of their last sign-in.
- **A workload identity**: `service:<namespace>/<service>`, `job:<namespace>/<job>`, or `cronjob:<namespace>/<cronjob>` for pods with [workload identity](/docs/config/workload-identity) enabled.

## Tasks

### How to give a user a role

1. Open [Apply YAML](/apply).
2. Write the binding, in the namespace the role is for:

```yaml
apiVersion: legion/v1
kind: RoleBinding
metadata:
  name: alice-edit
  namespace: shop
spec:
  user: alice
  role: edit
```

3. Apply it. Alice's next request has the role; a console she has open shows it after she reloads.

For a group:

```yaml
apiVersion: legion/v1
kind: RoleBinding
metadata:
  name: shop-team
  namespace: shop
spec:
  group: Shop Team
  role: view
```

### How to make a user with credentials and a role at once

The cluster admin can do both on the [Operations](/cluster) page, under **Users**: give a name, a role and a namespace, and select **Create credentials**. The console saves `NAME.pem` and makes the RoleBinding. See [Operations](/docs/cluster/operations#how-to-create-credentials-for-a-user).

### How to change or take away a role

- To change it, open the binding, select **Edit YAML**, change `role` and apply.
- To take it away, open the binding and select **Delete**. The user's next request is refused. A stream they have open (a watch, a console page) ends within 5 s.

## How the console decides what you may do

When you sign in, the console asks who you are (`/api/me`): your name, whether you are the cluster admin, and your role in each namespace. From that:

- **The side bar.** The **Cluster** section (Nodes, Namespaces, ImagePolicies, AlertReceivers, Operations, Audit, Console settings) is shown only to the cluster admin.
- **The namespace picker** lists the namespaces where you have a role. **All I can see** shows them all together.
- **Buttons.** Where you may not change something, its buttons stay on the page but are disabled, and the page says `Read only:` and why (see the table below). Hovering a disabled button shows the reason too.
- **Lists across namespaces** show only what you may read. A `view` user sees no Secrets there.

| Reason shown | Meaning |
|---|---|
| `your role in NS is view` | You may look in NS, not change. |
| `you have no role in NS` | No binding gives you a role in NS. |
| `only an admin changes what is cluster-wide` | The object is cluster-wide: only the cluster admin changes it. |
| `not signed in` | Your session ended. Sign in again. |

The console's check is a guide. The API decides every request again, on the leader, and refuses what the role does not allow, with a message such as `user alice has role view in namespace shop; to change Services takes edit`.

> **Note:** The console asks for the role the API does: `edit` to change most objects and to read Secrets, `admin` to change RoleBindings. A button you may not use is disabled, with the reason in its tooltip.

## Permissions

| To | Takes |
|---|---|
| List and read RoleBindings | `view` in the namespace |
| Create, change or delete them | `admin` in the namespace |
| Issue a user's certificate | the cluster admin |

## Troubleshooting

- **`user NAME has no role in namespace NS`.** No binding names them or their groups there.
- **`user NAME has role edit in namespace NS; to change RoleBindings takes admin`.** Ask a namespace admin or the cluster admin.
- **name exactly one of user and group.** A binding gave both, or neither.
- **`user: must be 1 to 256 characters on one line`.** An `oidc:` name or group was empty, too long, or held a line break.
- **A single sign-on user's group binding does nothing.** Groups match exactly, including case, and are read at sign-in: the user signs in again after their groups change.
