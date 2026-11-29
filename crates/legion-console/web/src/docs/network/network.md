---
title: Network
summary: See which sources may reach each service of a namespace, on which ports, and which node holds each load balancer address.
pages: /network
order: 10
related: network/network-policies, network/routes, config/namespaces, observe/topology, apps/services
---
The **Network** page shows, for one namespace, who may reach whom. For each service it shows which sources may reach its tasks, and on which ports. The API works this out from the namespace's isolation and its [NetworkPolicies](/docs/network/network-policies), both ingress and egress, as the nodes enforce them. It is the same answer `legion reach` gives.

The page also lists the namespace's load balancer addresses and the node that holds each one now.

## Opening it

- In the side bar, choose **Network**, then **Network**.
- Press `g` then `n`.
- Open the command palette and type `Network`.

The page shows the namespace chosen in the side bar, or else the first namespace you have. Its title reads **Network: shop**.

## What it shows

### The reach matrix

The matrix has one column per service of the namespace (**to**), and one row per source (**from**):

- The first row, **other namespaces**, stands for the tasks of every other namespace.
- Each other row is a service of this namespace.

Each cell says what the source may reach of that service's tasks:

| Cell | Meaning |
|---|---|
| **all** | Every port of the service's tasks. |
| A list such as `5432/tcp, 9187/tcp` | Only those ports. |
| `—` | Nothing. |

Service names in the headings link to the Service's page.

The matrix covers traffic between tasks. The nodes themselves may always reach tasks, for health probes and published ports.

What decides a cell:

- The namespace's **isolation**. By default (`namespace`), a namespace's tasks are reached only by its own tasks. `open` lets every task in the cluster in. `locked` lets in nothing, not even the namespace's own tasks, unless a policy allows it. See [Namespaces](/docs/config/namespaces).
- **Ingress** rules of the policies that select the destination service. They let more sources in.
- **Egress** rules of the policies that select the source service. Once a policy gives `egress`, the source may send only what its egress rules allow.

The matrix follows the cluster: it is read again whenever the namespace's Services, Jobs or NetworkPolicies change, or (for the cluster admin) a Namespace's isolation. A Job has a row of its own, labelled **Job NAME**: its tasks send under its egress rules, but nothing reaches a Job by an address, so it has no column.

### Load balancer addresses

This table appears when the namespace has Services with a load balancer address. The nodes share each address with CARP, which moves it on its own when a node fails. The table is followed live.

| Column | What it shows |
|---|---|
| **Service** | The Service, linked to its page. |
| **Address** | The address, and its CARP `vhid`. |
| **Held by** | The node that holds it now (CARP `master`), or **no node**. |
| **Nodes that may hold it** | Each node that may hold it, with its CARP state as it last reported it: `master`, `backup` or `init`, or **not reported**. |

A search box above the table filters it. Click a heading to sort.

## Tasks

### How to check whether one service can reach another

1. Open the Network page for the namespace.
2. Find the source service's row, and the destination service's column.
3. Read the cell. **all** or a port list means the connection is allowed on those ports. `—` means it is refused.

### How to look at another namespace

1. Type its name in the **another namespace** field at the top.
2. Choose **Show**.

Or pick the namespace in the side bar.

### How to let one service reach another

1. Write a NetworkPolicy that selects the destination and lets the source in. See [Network policies](/docs/network/network-policies).
2. Apply it. The Network page shows the new cell within a second or so.

### How to find which node holds a load balancer address

Read the **Held by** column of **Load balancer addresses**. If it says **no node**, look at **Nodes that may hold it** for their states.

## Permissions

Any role in a namespace lets you see its matrix and its load balancer addresses. The page changes nothing.

## Troubleshooting

**"No services in shop."** The namespace has no Services, or you typed a namespace that does not exist.

**An error replaces the matrix.** The API could not work out the reach, for example because you have no role in that namespace.

**A cell shows `—` though a policy should allow it.** Check that the policy's `services` labels match the destination Service's labels, and that its `from` names the right namespace and labels. Also check the source's egress: a policy selecting the source with `egress` limits what it sends.

**A connection is refused though the cell allows it.** The matrix covers the tasks' own ports. Check the Service's target ports, and that a task is ready.
