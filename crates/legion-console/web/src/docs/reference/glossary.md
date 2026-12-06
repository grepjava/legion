---
title: Glossary
summary: The terms the console and these topics use, each defined in a few sentences, in alphabetical order.
order: 20
related: start/index, concepts/high-availability, concepts/replication, concepts/volume-replication
---
The words below are Legion's own, or are used in a sense particular to Legion. Where a topic covers the term in depth, the definition links to it.

## A

### Activity

The cluster's long operations, such as drains, Volume moves, restores and replica copies, with their stage and the bytes sent. The workbench's status line shows what runs now, and its **Activity** tab lists them. See [Operations](/docs/cluster/operations).

### Admin role

The `admin` role in a namespace: everything `edit` allows, and managing the namespace's RoleBindings. It is not the same as the cluster admin. See [Signing in and roles](/docs/start/signing-in#roles).

### Alert

Something the managers found that needs acting on now, such as a node down or a Task crash-looping. Each has a severity, **critical** or **warning**, and ends by itself when its cause is gone. See [Alerts](/docs/observe/alerts).

### AlertReceiver

A cluster-wide object that sends chosen alerts somewhere (a webhook, ntfy or mail) as each is raised and as it clears. See [AlertReceivers](/docs/config/alert-receivers).

### Anti-affinity

A placement rule that keeps a Service's Tasks off the nodes where another Service's (or its own) Tasks run. It can be preferred, or required. See [Preferred placement](/docs/concepts/preferred-placement).

### App

A ready-to-deploy application from the catalog on the **Apps** page, deployed as a stack. See [Apps](/docs/create/apps).

### Availability (node)

Whether a node takes Tasks: **active** (takes new Tasks), **pause** (takes no new Tasks, its Tasks stay) or **drain** (takes none, and its Tasks move to other nodes). See [Nodes](/docs/cluster/nodes).

### Availability (page)

The console page listing the cluster's single points of failure: what would stop, or lose data, if one machine were lost. See [Availability](/docs/observe/availability).

## B

### BackupTarget

A cluster-wide object naming where Volume backups go: an S3-compatible bucket, a ZFS host over SSH, or a directory on a node. A Volume's backup schedule names its target. See [Backup targets](/docs/storage/backup-targets).

### bhyve

FreeBSD's hypervisor. A pod whose container asks for a VM runs as a bhyve virtual machine instead of a jail.

### Build

An object that builds an image from a Containerfile on a node, with nothing but the FreeBSD base system, and can push it to a registry. See [Builds](/docs/storage/builds).

## C

### CARP

FreeBSD's Common Address Redundancy Protocol. Legion uses it to keep a load balancer address (a VIP) on one ready node at a time and move it to another when that node is lost.

### Claim

A volume in a stateful Service's pod written as `claim: { size }`. Each ordinal gets a Volume of its own, named `<claim>-<service>-<ordinal>`, which Legion makes and keeps when the Service shrinks.

### Cluster admin

The identity in `admin.pem` (and the managers). It has every right in every namespace and alone acts on cluster-wide objects: Namespaces, Nodes, ImagePolicies, AlertReceivers and BackupTargets.

### Config

A namespaced object holding configuration data that pods can mount as files or read as environment values. Unlike a Secret, a `view` user may read it. See [Configs](/docs/config/configs).

### Constraint

A placement rule a node must meet for a Service's Tasks to run there, for example `node.name == n1` or a label match. Moving a Service on the Topology page sets a `node.name` constraint.

### CronJob

An object that makes a Job on a schedule, with a policy for runs that overlap and a limit on the history kept. See [CronJobs](/docs/apps/cronjobs).

## D

### Drain

Setting a node's availability to drain: it takes no new Tasks, and its Tasks, and the stateful Volumes they use, move to other nodes. See [Nodes](/docs/cluster/nodes).

## E

### Edit role

The `edit` role in a namespace: everything `view` allows, and reading Secrets, creating, changing and deleting objects, and opening a shell in a Task.

## F

### Failover

A replica taking over when the primary (of a database, or a Volume's data) is lost. It is automatic by default for replicated databases; for Volume replicas it is automatic only with `failover: automatic`. See [Database replication](/docs/concepts/replication) and [Volume replication](/docs/concepts/volume-replication).

### Fencing

Making sure an old primary has stopped (or is cut off) before a replica takes over, so that two copies never take writes at once.

## G

### Global service

A Service in `mode: global`: one Task on every node that may run it, rather than a set number of replicas.

## I

### Image

An OCI image a pod runs, pulled from a registry into the node's ZFS pool. Legion runs FreeBSD-native images, and Linux images through FreeBSD's Linux compatibility. See [Images](/docs/storage/images).

### ImagePolicy

A cluster-wide object that says which images may run: repository patterns, the public keys their signatures must match, and whether to enforce or only warn. See [ImagePolicies](/docs/config/image-policies).

### Ingress

Two related things. Publishing a Service's port with `publish: ingress` makes every node answer it (the routing mesh). Nodes started with an ingress listener serve Routes: HTTP and HTTPS by host and path. See [Routes](/docs/network/routes).

## J

### Jail

FreeBSD's lightweight container. Most pods run as jails.

### Job

An object whose Tasks run to completion rather than for ever. Its output is kept until its Task is deleted. See [Jobs](/docs/apps/jobs).

## L

### Label

A `key=value` pair on an object or a node, used to select, group and place things. Nodes are labelled with `legion node label`.

### Leader

The manager that currently decides for the cluster: it writes every change to the replicated store and places Tasks. A new one is elected if it is lost, as long as a quorum remains.

### Learner

A manager that has joined Raft but does not vote yet, while it catches up. It becomes a voter once it has.

### LogSink

A namespaced object (or cluster-wide when `allNamespaces: true` is set by the cluster admin) that configures node agents to ship structured JSON task logs off-node to Loki, OpenTelemetry (OTLP/HTTP), S3, or RFC 5424 syslog with bounded local buffering. See [Log sinks](/docs/observe/log-sinks).

### Load balancer address

A Service's `endpoint.loadBalancer` address: a VIP held by one ready node at a time through CARP, so clients have one address that survives losing a node.

## M

### Manager

A node that takes part in Raft and keeps the cluster's store. Managers also serve the API and the console. A manager can run Tasks too.

### maximumLag

In a replicated database's settings, how far behind the primary a replica may be and still be chosen by automatic failover. A replica further behind is passed over.

## N

### Namespace

A cluster-wide object that groups namespaced objects (Services, Volumes, Secrets…) and the rights over them. RoleBindings, quotas and NetworkPolicies apply per namespace. See [Namespaces](/docs/config/namespaces).

### NetworkPolicy

A namespaced object saying which pods may connect to which, on which ports. The nodes enforce policies with pf. Without one, every Service of a namespace may reach every other. See [NetworkPolicies](/docs/network/network-policies).

### Node

A FreeBSD machine in the cluster. Each runs Legion's agent; a node is a manager or a worker. See [Nodes](/docs/cluster/nodes).

## O

### onPartition

A pod setting for what happens when its node is cut off from the managers: `run` (the default) keeps it running, `stop` stops it, so that a replacement elsewhere can safely take over its data. See [Network partitions](/docs/concepts/partitions).

### Ordinal

A stateful Service's Task number, from 0. Each ordinal has a stable name, `<service>-<n>`, its own hostname and DNS name, and its own claimed Volumes.

## P

### pf

FreeBSD's packet filter. Legion writes pf rules on each node to enforce NetworkPolicies, publish ports and route traffic; `legion doctor` checks that pf calls Legion's anchors. See [Diagnostics](/docs/observe/diagnostics).

### Pod

What one Task runs: one or more containers sharing an address, as a jail or a bhyve VM.

### Primary

Of a replicated database: the member that takes writes. Legion decides which member it is and records it in its store. Of a Volume: the node holding the data in use, as against its replica.

### Published port

A Service's port opened outside the cluster: on every node (`publish: ingress`) or on the nodes running its Tasks (`publish: host`).

## Q

### Quorum

A majority of the voting managers. With a quorum, a leader can be elected and changes can be made; without one, running Tasks carry on but nothing is placed or changed.

### Quota

A namespace's limits on what its objects may use, such as CPU, memory and storage. See [Quotas](/docs/config/quotas).

## R

### Raft

The protocol the managers use to agree on one copy of the cluster's store. It elects a leader and needs a quorum to make changes.

### Replica

Of a Service: one of the copies it runs (`replicas: 3` runs three). Of a replicated database: a member that streams the log from the primary and can take over. Of a Volume: a copy of its data on another node. See [Volume replication](/docs/concepts/volume-replication).

### RoleBinding

A namespaced object that gives a user or a group one role (`view`, `edit` or `admin`) in its namespace. See [Access and RoleBindings](/docs/config/access).

### Route

A namespaced object that sends HTTP or HTTPS requests for a host and path to a Service's ready Tasks, through the nodes' ingress listeners. It can keep its certificate filled from Let's Encrypt. See [Routes](/docs/network/routes).

## S

### Secret

A namespaced object holding sensitive data, such as passwords and keys, that pods mount or read. Only `edit` and `admin` roles may read Secrets. See [Secrets](/docs/config/secrets).

### Service

A namespaced object that keeps a number of identical Tasks running from one pod spec, gives them one address and DNS name, and replaces them when they fail or are updated. See [Services](/docs/apps/services).

### Slot

One place in a Service for a Task: a replicated Service has one per replica, a global Service one per node. A slot runs at most one current Task at a time, named `<service>-<slot>-<n>`; a replacement keeps the slot and counts up `n`.

### Stack

A set of Services, Volumes and other objects deployed together from a Compose file or an app, and stopped, started or removed together. See [Stacks](/docs/apps/stacks).

### Stateful service

A Service in `mode: stateful`, for databases and the like: its Tasks have ordinals with stable names, each with its own claimed Volumes, and start, update and shrink one at a time in order.

### Store version

A number that grows with every change written to the cluster's store. The top bar's Raft pill shows it.

### Switchover

Handing the primary role of a replicated database to a chosen replica on purpose, with no data lost (`legion replication switchover`).

## T

### Taint

A mark on a node that keeps Tasks off it unless they tolerate it. Its effect is `NoSchedule` (no new Tasks), `PreferNoSchedule` (only if nowhere else) or `NoExecute` (running Tasks are evicted too).

### Task

One run of a pod on a node: a Service's or Job's unit of work. A Task has a state (pending, assigned, starting, running, complete, failed…), an address, logs and events. See [Tasks](/docs/apps/tasks).

### Term

The Raft election number. It grows by one each time a new leader is elected.

## V

### View role

The `view` role in a namespace: reading every object except Secrets, and Task logs.

### VIP

A virtual IP address. Each Service has one inside the cluster that reaches its ready Tasks. A load balancer address is a VIP outside it, moved between nodes by CARP. Managers can also share one for the API.

### Volume

A namespaced object for data that outlives Tasks. A ZFS Volume's data is a dataset on one node's pool, and can be moved, snapshotted, backed up and replicated to another node; other drivers keep data on network storage. See [Volumes](/docs/storage/volumes).

### Voter

A manager that votes in Raft elections and counts towards the quorum. Full managers and witnesses vote; learners do not yet.

## W

### WAL

The write-ahead log of a database such as PostgreSQL. A replicated database's replicas stream it from the primary; the Topology page draws this as an arrow from the primary's pod to each replica's. It can also be archived to a BackupTarget.

### Witness

A manager that votes in Raft but runs no Tasks and never leads. Two full managers and a witness on any small FreeBSD machine make three voters, so the cluster survives losing any one of them. See [High availability](/docs/concepts/high-availability).

### Worker

A node that runs Tasks but is not a manager.

### Workbench

The strip at the bottom of every console page, holding tabs that stay open across pages: logs, shells, Build logs, events and Activity. See [The console at a glance](/docs/start/tour#the-workbench).

## Z

### ZFS replica

A copy of a ZFS Volume's data kept on another node, refreshed every so many seconds by sending only what changed. It can take over if the node holding the data is lost. See [Volume replication](/docs/concepts/volume-replication).
