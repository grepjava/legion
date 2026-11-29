---
title: Topology
summary: A live map of one namespace, from Routes and published ports through Services and their pods to Volumes, with what may reach what, the connections seen, database replication and Volume copies, and menus to act on each part.
pages: /topology
order: 40
related: network/network, network/network-policies, network/routes, apps/services, storage/volumes, concepts/replication, concepts/volume-replication
---
The Topology page draws one namespace as a graph. From left to right: the ways in from outside (Routes and published ports), the Services, the pods that run them (jails or bhyve VMs), and the Volumes they use. Arcs between Services show what may connect, as the nodes' packet filter (pf) enforces it, or the connections the nodes actually saw. Arrows show a replicated database's log streaming from its primary to its replicas, and, grouped by node, each Volume's copy on another node. A side panel lists one Service's pf rules, connections, addresses and Volumes.

The map is live. It changes as Services, Tasks, Routes and Volumes change, as CARP moves an address, and as new connections are seen. You can also act from it: right-click anything for a menu, or, with pods grouped by node, drag a Service or Volume onto a node to move it there.

## Opening it

Click **Topology** in the **Observe** section of the side bar, or press **g** then **t**.

The page shows the namespace chosen in the top bar. With **All I can see** chosen, it shows the first namespace you may see that has Services: for the cluster admin, the first of every namespace; for others, the first they have a role in. If none has Services, it shows the first of them, or `default`. The heading says which: **Topology:** and the namespace's name. To look at another namespace without changing the top bar, type its name in **another namespace** (the field suggests the namespaces you may see) and click **Show**. Clear the field and click **Show** to follow the top bar again.

## What it shows

### The header

| Control | What it does |
|---|---|
| **−** and **+** | Zoom out and in, from 60% to 160%. The percentage shows between them. |
| **Reset** | Back to 100%. |
| **another namespace** and **Show** | Shows another namespace. |

### The controls above the map

| Control | What it does |
|---|---|
| **Inspect PF rules for Service:** | A button for each Service. Click one to show it in the side panel and ring it on the map; click it again to clear. Clicking a Service's ring on the map does the same. Until you pick one, the panel shows the first Service, without a ring. |
| **Group pods by:** **Service** or **Node** | Draws each Service's pods beside it, or in a box for each node. The choice is kept in your browser. |
| **Arcs:** **Allowed** or **Seen** | Arcs for what may connect (the pf rules), or for the connections the nodes saw in the last minute and a half. **Seen** is the default. The choice is kept in your browser. |
| Node colours | With pods grouped by Service and more than one node, a key of each node's colour. Each pod and Volume has a stripe in its node's colour. |

### The columns

| Column | What is in it |
|---|---|
| **INGRESS / ROUTES** | Each Route to a Service of the namespace, then each published port, then one box for traffic from elsewhere. |
| **SERVICES** | Each Service, as a ring. |
| **PODS (JAILS / VMS)**, or **NODES / PODS** when grouped by node | Each Service's current pods. |
| **VOLUMES** | Each Volume of the namespace and each Volume a Service names. This column is left out when there are none. |

### Routes and published ports

A **Route** box has a globe icon, the Route's host and path, and **Route** with its name under it. An arrow goes to its Service.

A **published port** box has a plug icon and reads, for example, `:30080 → 80`: the port it is published on, then the Service's port. The line under it says where it is answered: **on every node** (the routing mesh, `ingress`), **on nodes running it** (`host`), or **not published yet** (the box is dashed until the cluster gives it a port).

The last box in this column stands for traffic from elsewhere: **other namespaces** with **Allowed** arcs (what pf lets in from outside the namespace), or **outside the namespace** with **Seen** arcs (connections from other namespaces, nodes, Jobs and clients outside the cluster). It shows only when there are such arcs.

### Services

Each Service is a ring with an icon for its kind of workload. Under it: its name, with its first container port (for example `web :8080`), and how many Tasks are ready out of how many it wants (for example **2/3 ready**), or **not yet placed**.

| Ring and lamp | Meaning |
|---|---|
| Grey ring | Every Task it wants is ready, or it wants none. |
| Amber ring | Some of its Tasks are not ready. |
| Red ring | None of its Tasks are ready. |

The small lamp at the ring's top right has the same colour. A dashed blue halo marks the Service shown in the side panel.

Click a Service's ring to show it in the side panel; with the keyboard, focus it with **Tab** and press **Enter**. To open its page, double-click it, hold **Ctrl** (or **Cmd** on a Mac) as you click it, click its name at the top of the side panel, or choose **Open** in its menu.

### Pods

Each pod box is one Task: what runs, or last tried to, in each of a Service's slots. A failed Task that has been replaced is not drawn; if a slot has no live Task, its newest failed one is.

| Part | What it shows |
|---|---|
| Box and dot colour | Green: running. Red: failed or rejected. Amber: anything else (pending, starting, paused…). |
| First line | The Task's name. |
| Second line | **jail** or **bhyve**, then its IP address (or its state, or `paused`), then its node when grouped by Service. |
| Coloured stripe on the left | Its node's colour, when there is more than one node and pods are grouped by Service. |
| **primary** or **replica** tag | For a replicated database's members: which one takes writes (**primary**, filled) and which follow it (**replica**, outlined). The pod's name gives its ordinal, not its role, which a failover or switchover changes. The tag follows the Service's replication status. |

A grey line joins each Service to its pods.

### Volumes

Each Volume box has a disk icon, the Volume's name and a line under it:

| Line | Meaning |
|---|---|
| **Volume on …** | The node its data is on. |
| **on …, copy on …** | The node its data is on, and the node holding its replica. |
| **Volume** | Its data is on no node yet. |
| **lost** | It was lost with its node. The box is red. |
| **missing** | A Service names it, but no such Volume exists. The box is red. |

A dotted line joins each pod to each Volume it mounts; a Service with no pods draws the line from the Service. A stateful Service's claimed Volumes, one per ordinal, are joined to the pod of that ordinal. A red dotted line means the Volume's data is on another node than the pod: the pod cannot mount it there until it moves. Hover over the line to see both nodes.

### Node boxes

With **Group pods by:** **Node**, the pods column has a box for each node, with its colour's dot, its name and, on the right, its role, state, and availability when not active (for example **worker · ready · drain**). The box is red when the node is down and amber when it is in another state than ready. **no pods of this namespace** shows in a node's box when none of the namespace's pods run there. Pods not yet on a node are in a dashed box, **not placed yet**.

The cluster admin sees every node. Other users see a box only for the nodes the namespace's pods run on.

### Arcs between Services

| Arcs | Drawn as | Meaning |
|---|---|---|
| **Allowed** | Dashed blue arrows | The source Service may open connections to the target, as the nodes' pf enforces the namespace's NetworkPolicies. Hover over one to see the ports, or **all ports**. |
| **Seen** | Solid blue arrows, wider for more | Connections the nodes' pf saw open or close in the last minute and a half. Hover over one to see the ports and the number of connections. |

With **Allowed**, if every Service may reach every other, no arcs are drawn and the map says **Every service may reach every other (the namespace is not isolated by policy).** The same list is on the [Network](/network) page.

### Database replication arrows

For a stateful Service whose members replicate a database, a green arrow goes from the primary's pod to each replica's pod, along the right side of the pods. Hover over it to see whether replication is synchronous or asynchronous and how far behind the replica is, for example "db-0 streams its log to db-1 (asynchronous), 4.0 KiB behind". A dashed amber arrow means the replica is not streaming yet. Both pods must be on the map for the arrow to show. See [Database replication](/docs/concepts/replication).

### Volume copy arrows

With pods grouped by node, a dashed arrow goes from each ZFS Volume with a replica to the box of the node that holds the copy. Hover over it to see the replica's state and how long ago it was last copied. See [Volume replication](/docs/concepts/volume-replication).

### The legend

Under the map, the legend explains the colours: **Ready / Running**, **Starting / Partial** and **Failed / Lost**. It adds an entry for each other kind of line when one is drawn: **Volume on another node than its pod**, **Database log streamed, primary to replica (WAL)**, **Volume's copy on another node (ZFS replica)**, **Shown in the panel**, and the arcs in use. Its last entry says what a click does: a Service is shown in the panel, anything else opens its page.

### The side panel

The panel shows one Service: the one you clicked on the map or picked with its button, else the first. On a narrow window it moves under the map.

| Part | What it lists |
|---|---|
| Name and ready count | The Service, a link to its page. |
| **Inbound PF allow rules** | Who may connect to it and on which ports: other Services, or **other namespaces**. **Isolated: no inbound peers allowed.** when none may. |
| **Outbound PF allow rules** | Which Services of the namespace it may connect to, and on which ports. **No intra-namespace outbound edges.** when none. |
| **Connections seen** | Connections into it (←) and out of it (→) in the last minute and a half: the other end (a Service, a Job, a node, other namespaces, or outside, with how many clients), the port, whether it went **to its service address**, **to a published port** or **to the task**, and how many connections. **None in the last minute and a half.** when none. |
| **CARP VIPs** | Its load balancer addresses, with their vhid. |
| **Published ports** | Each published port, the Service port it leads to, and where it is answered. |
| **Ingress Routes** | Each Route to it, a link to the Route. |
| **Mounted Volumes** | Each Volume it uses, a link to the Volume. |

## Tasks

### How to move around the map

- Drag an empty part of the map to pan it, as with a map. With pods grouped by Service, dragging a Service or Volume pans the map too.
- Hold **Ctrl** and turn the mouse wheel (or pinch) to zoom. Or use **−**, **+** and **Reset**.
- Click a Service to show it in the side panel. Double-click it, or Ctrl+click it, to open its page.
- Click a Route, port, pod, Volume or node to open its page.
- Hover over the map to see what dragging does in the current grouping, and over a line to see what it stands for.

### How to see what may reach a Service

1. Choose **Arcs:** **Allowed**.
2. Click the Service on the map, or its button after **Inspect PF rules for Service:**.
3. Read **Inbound PF allow rules** and **Outbound PF allow rules** in the side panel.

To change what may connect, edit the namespace's NetworkPolicies. See [NetworkPolicies](/docs/network/network-policies).

### How to see which connections are really made

1. Choose **Arcs:** **Seen**.
2. Look at the solid arcs; wider ones carried more connections.
3. Click a Service and read **Connections seen** in the side panel for the other ends, ports and counts.

The leading manager asks every node for its connections every 10 seconds, and the map changes when they do.

### How to open a menu on a part of the map

Right-click a Route, published port, Service, pod, Volume or node box. With the keyboard, focus it with **Tab** and press the menu key or **Shift+F10**. In the menu, **Up** and **Down** move, **Right** opens a submenu, **Left** or **Escape** goes back, and **Enter** chooses. Entries you may not use are disabled; hover over one to see why.

| On | Menu entries |
|---|---|
| A Service | **Open**, **Start** or **Stop**, **Pause** or **Resume**, **Restart**, **Scale** (0 to 5), **Move to**, **Duplicate onto**, **Protect its data** (when it mounts a Volume), **Roll back**, **Logs**, **Events**, **Edit YAML**, **Delete**. |
| A pod | **Open**, **Logs**, **Console**, **Events**, **Its Service**. |
| A node box | **Open**, **Activate**, **Pause**, **Drain**, and **Lead** on a manager that does not lead. |
| A Volume | **Open**, **Protection**, **Snapshots and backups**, **Move to**. The last two only for a ZFS Volume: another driver's data is kept, snapshotted and backed up where it lives. |
| A published port | **Open in browser** (with `https://` or `http://`), **Copy address**, **Its Service**, **Edit ports**, **Stop publishing**. |
| A Route | **Open**, **Open in browser**, **Copy address**, **Its Service**, **Edit YAML**, **Delete**. |

What each entry does, and what it asks first:

| Entry | What it does |
|---|---|
| **Stop** | Asks, then stops the Service: its Tasks go, its spec stays for **Start**. |
| **Start** | Starts a stopped Service again. |
| **Pause** and **Resume** | Pause the Service's Tasks, or let them run again. |
| **Restart** | Asks, then replaces its Tasks, as an update replaces them. |
| **Scale** | Sets the number of replicas, 0 to 5. The current number is marked **(now)**. More than one is disabled for a Service that mounts a Volume, as more replicas would share its data. Disabled for a global Service, which runs a task on every node, and for an autoscaled one, whose autoscaler sets the count. |
| **Move to** | Moves the Service to a node: any that takes tasks, other than the one it is pinned to or the one all its tasks are on. Dropping it on the node it is on already moves nothing. See [How to move a Service to another node](#how-to-move-a-service-to-another-node). |
| **Duplicate onto** | Makes a copy of the Service on a node. See [How to duplicate a Service onto a node](#how-to-duplicate-a-service-onto-a-node). |
| **Protect its data** | Opens its first Volume's **Protection** tab with a replica filled in. |
| **Roll back** | Asks, then rolls the Service back to its spec before its latest update. Disabled when there is no update to roll back. |
| **Logs**, **Events** | Open the Service's or Task's page at those tabs. **Console** opens the Task's terminal tab. |
| **Edit YAML**, **Edit ports** | Open the object in [Apply YAML](/docs/create/apply). |
| **Delete** | Asks you to type the name, then deletes the Service (its Tasks are stopped and removed) or the Route. For a Service the dialog first checks what deleting it would do. |
| **Activate**, **Pause**, **Drain** | Ask, then set the node's availability: active takes new Tasks; pause takes none, its Tasks stay; drain moves its Tasks to other nodes. The drain dialog first checks what would move and what would block it. |
| **Lead** | Asks, then makes that manager the leader. For about 20 seconds nothing is placed or changed while the leader hands over; no node goes down and running Tasks carry on. |
| **Open in browser** | Opens the port at the address you reach the console at (any node answers a port published on every node), or the Route's URL. Disabled for a port not published yet, for a port that is not TCP, and for a Route whose host is a wildcard. |
| **Copy address** | Copies the address or URL. |
| **Stop publishing** | Asks, then removes the port's publishing from the Service. It is still reached inside the cluster. |

### How to move a Service to another node

1. Choose **Group pods by:** **Node**.
2. Drag the Service's ring onto the node's box. A label follows the pointer with the Service's name and the node under it, and the node's box is outlined. Only a node that is ready and active takes the drop, as in **Move to**. Or right-click the Service, choose **Move to**, and pick the node; that works in either grouping.
3. The dialog says what happens and checks it first: which Tasks stop, which Volumes move from which node to which and how much data, and anything that would block the move.
4. Click **Move**.

The Service is pinned to that node (its placement gets `node.name == NODE`, replacing any other node pin). If it mounts Volumes, their data is copied to the node first; the Service stops for the switch-over, then runs there. Every other Service that shares one of those Volumes moves with it, and the dialog names them. Only nodes that are ready and active are offered.

### How to move a Volume to another node

1. Choose **Group pods by:** **Node**.
2. Drag the Volume's box onto the node's box (one that is ready and active), or right-click it and choose **Move to** in either grouping.
3. Read the check in the dialog, then click **Move**.

Its data is copied there; what uses it stops for the switch-over. Progress shows in the workbench's status line and **Activity** tab.

### How to duplicate a Service onto a node

1. Right-click the Service and choose **Duplicate onto**, then the node.
2. Read the dialog and click **Duplicate**.

The copy is named after the Service and the node, for example `web-node2`, and is pinned to that node. Each Volume it mounts is snapshotted and cloned under a new name (for example `data-node2`) and moved to that node, so the copy runs on its own data from then on, with one replica. The copy publishes no ports and holds no load balancer address.

## Permissions

Anyone who may read the namespace can open the map. Menu entries that change a Service, Volume, Route or port need the `edit` or `admin` role in the namespace; without it they are disabled with the reason, and dragging a Service or Volume pans the map instead. Dragging onto a node needs the cluster admin too, as only the admin sees which nodes take tasks. A node's **Activate**, **Pause**, **Drain** and **Lead** need the cluster admin. Only the cluster admin sees every node; others see only the nodes the namespace's pods run on.

## Troubleshooting

| What you see | What it means |
|---|---|
| **No services in …** | The namespace has no Services, or you typed a namespace that does not exist. |
| An error under the description | A list could not be read, often because you have no role in the namespace. |
| **Connections: …** | The connections seen could not be followed. The rest of the map is still current. |
| **Node … did not say its connections: …** | One node did not answer; its connections are missing from **Seen**. |
| **No connections of these services seen in the last minute and a half.** | Nothing connected to or between the Services lately. |
| Dragging a Service or Volume pans the map | Pods are grouped by Service, so there are no node boxes to drop on (choose **Group pods by:** **Node**, or use **Move to** in its menu); or your role does not let you change the namespace. The map's hint says which. |
| A drop on a node box does nothing | The node is not ready and active, so it takes no tasks. |
| A red dotted line to a Volume | The Volume's data is on another node than the pod using it. Move the Volume, or the Service, so they are on one node. |
| A dashed amber replication arrow | The replica is not streaming from the primary yet, for example while it is being copied. |
