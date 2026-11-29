---
title: Network policies
summary: List and inspect the NetworkPolicies that let more traffic reach a namespace's services, and limit what they send.
pages: /k/NetworkPolicy, /k/NetworkPolicy/*
order: 30
related: network/network, network/routes, config/namespaces, apps/services, create/apply
---
A **NetworkPolicy** changes who may reach a namespace's tasks, and what they may send. By default, a namespace's tasks are reached only by its own tasks, by the nodes and through published ports. The namespace's `isolation` can make that `open` (every task in the cluster) or `locked` (not even its own). A policy then adds to that:

- **Ingress** rules let more sources in.
- **Egress** rules, when given, limit what the selected tasks send. DNS to their node's resolver always works.

The nodes enforce policies with pf, on the node of the destination. Check the result on the [Network](/docs/network/network) page.

A policy has these fields:

| Field | What it does |
|---|---|
| `services` | Labels. The policy selects the Services of its namespace whose labels include all of these. Empty selects them all. |
| `ingress` | A list of rules. Each has `from` (peers) and `ports`. |
| `ingress[].from` | Peers by `namespace` (the policy's own when not given) and `services` labels (all when empty). No peers: every task in the cluster. |
| `ingress[].ports` | The tasks' ports, as `{ port, protocol }` (`tcp` by default). Empty: all ports. |
| `egress` | Not given: the policy limits nothing. Given: the selected tasks may send only what one of the egress rules of their policies allows. `egress: []` allows nothing more than DNS. |
| `egress[].to` | Destinations: tasks by `namespace` and `services` labels, or IPv4 addresses as `cidr`. Empty: anywhere. |
| `egress[].ports` | The destination's ports (a task's, not a load balancer's). Empty: all. |

## Opening it

In the side bar, choose **Network**, then **NetworkPolicies**.

The list is at `/k/NetworkPolicy`. A policy's page is at `/k/NetworkPolicy/<namespace>/<name>`.

## What it shows

### The list

| Column | What it shows |
|---|---|
| **Name** | The policy's name, linked to its page. |
| **Namespace** | Its namespace. |
| **Services** | The labels it selects Services by, as `key=value`, or **all**. |
| **Ingress rules** | How many ingress rules it has. |
| **Egress** | **not limited** when it has no `egress`, else how many egress rules, for example "2 rules". |

The filter takes words, which match names, and labels as `key=value`, `key!=value` or `!key`. The list updates live. Click a heading to sort. Open a row with its arrow to see what happened to it **Lately**. Tick rows to delete several at once.

### A policy's page

The **Details** tab shows notes, then **Services**, **Ingress rules**, **Egress**, **Version**, **UID** and **Labels**. The **YAML** tab shows the rules themselves. **Edit YAML** opens the policy in [Apply YAML](/docs/create/apply), and **Delete** deletes it.

## Tasks

### How to let another service reach a database

This policy lets the tasks of Services labelled `app: api` reach those labelled `app: db` on port 5432:

```yaml
apiVersion: legion/v1
kind: NetworkPolicy
metadata:
  name: db-in
  namespace: shop
spec:
  services: { app: db }
  ingress:
    - from: [{ services: { app: api } }]
      ports: [{ port: 5432 }]
```

1. On the empty list, choose **Write one**, or open [Apply YAML](/apply).
2. Paste the policy, change the names and labels, and apply it.
3. Open the [Network](/network) page and check the cell from `api` to `db`.

### How to let another namespace in

Name the namespace in the peer:

```yaml
  ingress:
    - from: [{ namespace: monitoring }]
      ports: [{ port: 9187 }]
```

### How to limit what a service sends

This policy lets `app: api` send only to `app: db` on port 5432, and to one outside network on port 443:

```yaml
apiVersion: legion/v1
kind: NetworkPolicy
metadata:
  name: api-out
  namespace: shop
spec:
  services: { app: api }
  egress:
    - to: [{ services: { app: db } }]
      ports: [{ port: 5432 }]
    - to: [{ cidr: 192.0.2.0/24 }]
      ports: [{ port: 443 }]
```

A task may use a load balancer or service address only if its egress allows that service too.

### How to change or delete a policy

1. Open the policy's page.
2. Choose **Edit YAML** to change it, or **Delete** and confirm to delete it.

Rules take effect on the nodes as soon as the change is stored.

## Permissions

Any role in a namespace lets you see its policies. Creating, changing, labelling and deleting them needs the `edit` or `admin` role in the namespace, or cluster admin. Otherwise the buttons are disabled with the reason.

## Troubleshooting

**"No NetworkPolicies here yet."** No policy is in this namespace. Choose **Write one** to make one.

**A policy has no effect.** Its `services` labels must match labels on the destination Service, not on its tasks. Check the Service's labels on its page.

**A service can no longer reach anything.** A policy selecting it gives `egress`. Once any policy gives `egress`, only what the egress rules allow is sent. Add a rule, or remove `egress` from the policy.

**Applying is refused.** The API checks the policy as `legion apply` does. The message names the field, for example a peer namespace that is not a valid name, or a `cidr` that is not `a.b.c.d/n`.
