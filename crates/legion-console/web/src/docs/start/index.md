---
title: Welcome to the Legion console
summary: What Legion and its web console are, how these help topics are organised, and where to begin.
order: 10
related: start/tour, start/signing-in, observe/overview, reference/glossary
---
Legion is a container orchestrator for FreeBSD. It runs workloads as jails (and, where asked, as bhyve virtual machines) from OCI images, which it pulls into ZFS and runs itself. Its operating model is Docker Swarm's, with selected Kubernetes features added: namespaces, role-based access, network policy, quotas, jobs, stateful services and more. A cluster is a set of FreeBSD machines called nodes. Some of them are managers, which keep the cluster's state in a replicated store (Raft) and decide where work runs.

The web console is served by the managers themselves. It shows the cluster as it is, live, and lets you change it, with the same rights you have on the command line. Every page reads through the managers' API as you, so what you can see and do is what your RoleBindings allow. Most lists and pages update by themselves as the cluster changes; you rarely need to reload.

## How these topics are organised

The help is split into sections. Each topic covers one page of the console or one idea, and lists related topics at its end.

| Section | What it covers |
|---|---|
| Getting started | This page, [the console's layout](/docs/start/tour), [signing in](/docs/start/signing-in) and [the command palette](/docs/start/command-palette). |
| Observe | The pages for looking at the cluster: [Overview](/docs/observe/overview), [Alerts](/docs/observe/alerts), [Availability](/docs/observe/availability), [Topology](/docs/observe/topology) and [Diagnostics](/docs/observe/diagnostics). |
| Applications | Services, Jobs, CronJobs, Tasks and Stacks, and the generic list and detail pages every kind of object has. Start with [Services](/docs/apps/services). |
| Create | Ways to make things run: [Deploy](/docs/create/deploy), [Apps](/docs/create/apps), [Templates](/docs/create/templates), [Import compose](/docs/create/import), [Apply YAML](/docs/create/apply) and the [Builder](/docs/create/builder). |
| Storage and images | [Volumes](/docs/storage/volumes) and how to protect them, [Disk usage](/docs/storage/disk), [Images](/docs/storage/images), [Builds](/docs/storage/builds) and [Backup targets](/docs/storage/backup-targets). |
| Network | The [Network](/docs/network/network) page, [Routes](/docs/network/routes) and [NetworkPolicies](/docs/network/network-policies). |
| Configuration and access | [Secrets](/docs/config/secrets), [Configs](/docs/config/configs), [Namespaces](/docs/config/namespaces), [access and RoleBindings](/docs/config/access), [ImagePolicies](/docs/config/image-policies), [AlertReceivers](/docs/config/alert-receivers) and [quotas](/docs/config/quotas). |
| Cluster | The cluster admin's pages: [Nodes](/docs/cluster/nodes), [Operations](/docs/cluster/operations), [Audit](/docs/cluster/audit), [Console settings](/docs/cluster/settings), [Clusters](/docs/cluster/clusters) and [Plugins](/docs/cluster/plugins). |
| Concepts | How Legion behaves underneath: [high availability](/docs/concepts/high-availability), [database replication](/docs/concepts/replication), [Volume replication](/docs/concepts/volume-replication), [network partitions](/docs/concepts/partitions) and [preferred placement](/docs/concepts/preferred-placement). |
| Reference | [Keyboard shortcuts](/docs/reference/shortcuts) and the [glossary](/docs/reference/glossary). |

Topics that document a page follow the same pattern: what the page is for, how to open it, what it shows, the tasks you can do on it, the role you need, and what its error and empty states mean.

## Where to begin

1. Sign in. See [Signing in](/docs/start/signing-in) if you have not done so before.
2. Read [The console at a glance](/docs/start/tour) to learn the top bar and the side bar.
3. Open the [Overview](/) and read its [help topic](/docs/observe/overview). It says in one word whether the cluster is healthy, and links to what needs a look.
4. To run something, go to [Deploy](/deploy) or [Apps](/apps). See [Deploy](/docs/create/deploy).
5. Learn **Ctrl+K**. The [command palette](/docs/start/command-palette) finds any page, Service, Task, Volume or Build by name.

> **Tip:** Press **?** on any page to see the keyboard shortcuts. The full list is in [Keyboard shortcuts](/docs/reference/shortcuts).

## Words used in these topics

The console uses Legion's own names for things: a *Service* runs *Tasks*, a *Task* runs a *pod* (one jail, or a bhyve VM), a *Volume* holds data on a node's ZFS pool. If a word is new to you, look it up in the [glossary](/docs/reference/glossary).
