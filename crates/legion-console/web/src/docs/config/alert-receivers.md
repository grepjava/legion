---
title: Alert receivers
summary: Send chosen alerts out of the cluster by webhook, ntfy or mail, once as each is raised and once as it clears.
pages: /k/AlertReceiver, /k/AlertReceiver/*
order: 60
related: observe/alerts, config/secrets
---
An AlertReceiver sends alerts out of the cluster: to a webhook, an [ntfy](https://ntfy.sh) topic or a mail address. The leader sends each alert the receiver chooses once as it is raised and once as it clears. A new leader carries on from what was sent, so nothing is sent twice or missed when leadership moves.

AlertReceivers are cluster-scoped. The [Alerts](/alerts) page links here with **Where they are sent**.

## Opening it

- In the side bar, open **Cluster** and choose **AlertReceivers**. The section is shown only to the cluster admin.
- Or select **Where they are sent** on the Alerts page.
- To open one, select its name. Its page is `/k/AlertReceiver/_/<name>`.

## What it shows

### The list

| Column | What it is |
|---|---|
| **Name** | The receiver's name. |
| **Sends by** | `webhook`, `ntfy` or `mail`. |
| **Chooses** | Which alerts it sends: `critical only` or `every severity`, then the namespaces it is limited to (`the cluster` for the cluster's own alerts), then the alert kinds it is limited to. |
| **Delivered** | When it last delivered an alert, or `not yet`. |
| **State** | `ready`, or `failing` while its last attempt failed. |
| **Why** | Why the last attempt failed, until one succeeds. |

### A receiver's page

**Details** shows the same fields, with the version, UID, labels and notes. **YAML** shows the whole object.

## The spec

Exactly one of `webhook`, `ntfy` and `smtp` says where the alerts go.

```yaml
apiVersion: legion/v1
kind: AlertReceiver
metadata:
  name: ops-phone
spec:
  ntfy:
    url: https://ntfy.sh/example-topic
    secret: { namespace: default, name: ntfy-token }   # optional access token
  severity: critical          # warning (every alert, the default) or critical
  namespaces: ["", shop]      # "" is the cluster's own alerts; none means all
  kinds: [node-down, pool-degraded]                    # none means all
```

A webhook gets each alert as JSON in an HTTP POST:

```yaml
spec:
  webhook:
    url: https://hooks.example.org/legion
    secret: { namespace: default, name: hook-token }   # sent as Authorization: Bearer
```

A mail goes through an SMTP server:

```yaml
spec:
  smtp:
    server: mail.example.org:587
    tls: starttls             # starttls (the default), tls (port 465) or none
    from: legion@example.org
    to: [ops@example.org]
    username: legion          # with secret: its password
    secret: { namespace: default, name: smtp-password }
```

| Field | What it is |
|---|---|
| `severity` | The least severe alert sent: `warning` sends every alert, `critical` only critical ones. |
| `namespaces` | The namespaces whose alerts are sent. The empty string `""` names the cluster's own alerts (a node down, a pool degraded). Empty: every namespace and the cluster. |
| `kinds` | The alert kinds sent, such as `node-down` or `pool-degraded`. Empty: all. |
| `secret` | A Secret, by namespace and name, whose whole value is the token or password. |

## Tasks

### How to add a receiver

1. If it needs a token or password, make a [Secret](/docs/config/secrets) holding it.
2. Open [Apply YAML](/apply), write the receiver and apply it.
3. Open its page and select **Send a test**.

### How to test a receiver

On the receiver's page, select **Send a test**. It sends a test through the receiver now, as it sends alerts. The console says `NAME took the test` when it was delivered, or shows the error beside the buttons.

From the command line: `legion alerts test NAME`.

### How to change or remove a receiver

- Open its page, select **Edit YAML**, change it and apply.
- Select **Delete** to stop sending through it.

## Permissions

Only the cluster admin may list, read, create, change, test or delete AlertReceivers.

## Troubleshooting

- **State `failing`.** Read **Why**: the server's answer or the connection error. It stays until an attempt succeeds. Use **Send a test** after you fix it.
- **`exactly one of webhook, ntfy and smtp says where the alerts go`.** Give one of the three.
- **`webhook.url: an http:// or https:// URL`** or **`ntfy.url: the topic's URL: https://ntfy.sh/my-topic`.** The URL must start with `http://` or `https://`.
- **`smtp.server: host:port, e.g. mail.example.com:587`.** Give the port.
- **`smtp.username: a login needs both a username and a secret holding its password`.** Give both, or neither.
- **`kinds[N]: an alert's kind: ...`.** The message lists every kind there is; use one of them.
- **Nothing arrives, and the state is `ready`.** The receiver may not choose those alerts: check **Chooses** against the alert's severity, namespace and kind.
