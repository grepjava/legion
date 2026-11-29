---
title: Signing in and roles
summary: How to sign in to the console with the command line or single sign-on, how long a session lasts, and what the view, edit and admin roles let you do.
pages: /login
order: 30
related: config/access, cluster/settings, cluster/clusters, start/tour
---
The console has no passwords of its own. You sign in with the identity you already use with the `legion` command: your client certificate. Or, if the cluster admin set it up, with your organisation's single sign-on (OIDC). Either way the console then acts as you: it calls the cluster's API with your identity, so your RoleBindings decide what you can see and do, and the [Audit](/docs/cluster/audit) log records your changes under your name.

## Opening it

The sign-in page is at `/login`. The console takes you there by itself when you are not signed in, or when your session ends.

## What it shows

| Element | What it is |
|---|---|
| The cluster's banner | If the admin set one, it shows above the sign-in page too. |
| The single sign-on button | Shown only when single sign-on is configured. Its label is the one the admin chose (for example the provider's name). |
| `legion console login` | The command that signs you in from the command line. |
| An error line | Why the last attempt failed, for example **Single sign-on failed: …** followed by the provider's reason, or the reason a sign-in link was refused. |
| **Signing in…** | Shown while a sign-in link is being checked. |

## Tasks

### How to sign in from the command line

1. On a machine where the `legion` command works for you (it has your certificate), run `legion console login`.
2. The command prints a link, ending in `/login#code=…`.
3. Open the link in your browser within 60 seconds. It works once.
4. The console signs you in and opens the [Overview](/).

The code is in the part of the link after `#`, which the browser never sends to a server or writes to its logs. The console removes it from the address bar at once.

If the printed link names the manager's own host (for example `localhost`) and you open the console from another machine, give the address you reach the console at:

```
legion console login --url https://console.example.org:7480
```

Or forward the console's port over SSH.

> **Tip:** If a link has expired, run `legion console login` again and paste the new link into the same tab. It signs you in without a reload.

### How to sign in with single sign-on

1. Open the console's address. You are taken to the sign-in page.
2. Click the single sign-on button.
3. Sign in at your identity provider if it asks you to.
4. The provider sends you back to the console, signed in.

A single sign-on user is named `oidc:` followed by the claim the admin configured, by default your verified e-mail address (for example `oidc:ana@example.org`). RoleBindings name you, or one of your groups, by that name. Your groups are read again each time you sign in.

### How to sign out

Click **Sign out** at the foot of the side bar. The session ends on the manager too, and you return to the sign-in page.

## How long a session lasts

A session lasts as long as the cluster admin set in [Console settings](/docs/cluster/settings): from 5 minutes to 168 hours, 12 hours by default. It never lasts past the expiry of the certificate you signed in with. When it ends, the next thing the console asks of the manager takes you back to the sign-in page.

Your session is a cookie that page scripts cannot read and that other sites cannot send. Each change you make carries a separate token for that session, so another site cannot make changes in your name.

Each cluster's console has its own sessions. Signing in to one cluster does not sign you in to another listed under **Clusters**. See [Clusters](/docs/cluster/clusters).

## Roles

What you may do is given by RoleBindings. A RoleBinding gives a user or a group one role in one namespace. There are three roles:

| Role | What it allows in its namespace |
|---|---|
| `view` | Read every object except Secrets. Read Task logs. |
| `edit` | Everything `view` allows, and read Secrets, create, change and delete objects, and open a shell in a Task. |
| `admin` | Everything `edit` allows, and manage the namespace's RoleBindings. |

The **cluster admin** (the identity in `admin.pem`, and the managers) has every right in every namespace and is the only one who acts on cluster-wide objects: Namespaces, Nodes, ImagePolicies, AlertReceivers and BackupTargets. The cluster admin also sees the **Cluster** section of the side bar, the **Nodes** tree, and pages such as [Diagnostics](/docs/observe/diagnostics) and [Operations](/docs/cluster/operations).

A role of `admin` in a namespace does not make you the cluster admin.

To give someone a role, see [Access and RoleBindings](/docs/config/access).

### What you see with fewer rights

The console shows actions you may not take, but disables them. Hover over a disabled button to see why. The reasons read like these:

| Reason shown | What it means |
|---|---|
| **your role in shop is view** | You have a role in that namespace, but it lets you look, not change. |
| **you have no role in shop** | No RoleBinding gives you anything in that namespace. |
| **only an admin changes what is cluster-wide** | The action is on a cluster-wide object, which only the cluster admin changes. |
| **your roles let you look, not change** | On a page whose namespace is in what you send (such as Apply YAML): none of your roles is `edit` or `admin`. |
| **you have no role in any namespace** | You are signed in, but no RoleBinding names you or your groups. |

The console's checks are a convenience. The API decides in the end, and refuses what your roles do not allow.

When a RoleBinding is deleted, the rights it gave end at once, and console sessions that rested on it end within about 5 seconds.

## Troubleshooting

| What you see | What it means and what to do |
|---|---|
| The link does nothing, or shows an error | The code was used already or is older than 60 seconds. Run `legion console login` again. |
| **Single sign-on failed: …** | The identity provider, or the console's check of what it returned, refused the sign-in. The text after the colon says why. Ask the cluster admin to check the single sign-on settings (`legion console oidc`). With providers that do not say an e-mail is verified (for example Microsoft Entra ID), the admin must use another claim. |
| You are signed in but see no objects | No RoleBinding gives you or your groups a role. Ask a namespace admin or the cluster admin for one. |
| You are sent back to the sign-in page | Your session ended: it reached its lifetime, your certificate expired, or your RoleBindings were removed. Sign in again. |
| **Signing in…** stays on the screen | The console cannot reach the manager. Check that the manager is up and that you use the console's right address. |
