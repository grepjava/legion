---
title: The console at a glance
summary: The parts of every console page, the top bar, the side bar and the workbench, and what each control in them does.
order: 20
related: start/command-palette, start/signing-in, reference/shortcuts, cluster/settings
---
Every page of the console has the same frame: a top bar across the top, a side bar on the left with the console's pages, the page itself in the middle, and the workbench docked at the bottom. This topic describes each part, from left to right and top to bottom.

## Banners above the page

Two kinds of banner can appear above the top bar.

| Banner | When it shows | What it means |
|---|---|---|
| The cluster's banner | The cluster admin set one in [Console settings](/docs/cluster/settings). | A message for everyone who uses this console, shown on every page, the sign-in page included. Its colour follows the level the admin chose. |
| **Not current: …** | A live view lost its stream to the manager. | What you see may be out of date. The console reconnects on its own and the banner goes once it has. The text after "Not current:" says why the stream stopped. |

## The top bar

| Control | What it does |
|---|---|
| Side bar button (a panel icon) | Hides or shows the side bar. The shortcut is **[**. |
| **Legion** and the logo | Goes to the [Overview](/). If the admin named the cluster, its name follows, after a dot. |
| Namespace selector | Chooses the namespace the pages look at. See [Choosing a namespace](#choosing-a-namespace). |
| **quorum** or **no leader** pill | The state of the managers' Raft group. A green dot and **quorum** mean a manager leads; a red dot and **no leader** mean no manager leads and the cluster takes no changes. Hover over it to see how many managers vote, the Raft term and the store version. |
| **watch degraded** pill | Shown only when the stream of alerts failed. Hover over it to see why. Until it recovers, the alert count may be out of date. |
| **Pin** | Pins the page you are on to the side bar, or unpins it. The star is filled while the page is pinned. |
| **Jump or run…** (**Ctrl+K**) | Opens the [command palette](/docs/start/command-palette). |
| Theme button (moon, sun or monitor) | Changes the colour theme. Each click goes to the next of **Dark**, **Light** and **System** (which follows your operating system). Hover over it to see the theme now and the next one. |
| Help button (a question mark) | A menu: **Help on this page** opens this page's topic in the Codex (**F1** does too), **Keyboard shortcuts** the list of [keyboard shortcuts](/docs/reference/shortcuts) (**?**), and **Open the Codex** its first page. |

Your name, the language and **Sign out** are at the foot of the side bar, not in the top bar. See [The foot of the side bar](#the-foot-of-the-side-bar).

### Choosing a namespace

The namespace selector lists **All I can see** and then each namespace you may read. The cluster admin sees every namespace; other users see the namespaces they have a role in.

- **All I can see** shows the objects of every namespace you may read, together.
- A namespace's name limits the pages to that namespace. Cluster-wide things, such as nodes and cluster alerts, still show.

The namespace you choose is kept in the page's address as `?ns=` (`?ns=*` for all), so a reload or a link you share opens the same view. When you sign in, the console starts in the namespace the address names, if you may read it; otherwise in the default namespace the admin set in [Console settings](/docs/cluster/settings), if you may read that.

## The side bar

The side bar has, from the top: a filter box, a switch for what the side bar shows, the pages or tree, and your name.

### Filtering the menu

Type in **Filter menu…** to show only the entries whose names contain what you type. While the filter has text, every section opens and the sections with no matching entry are hidden. In the tree views the filter keeps the matching objects and the branches that lead to them, opened. Press **/** to put the cursor in the filter when the page has no search box of its own.

### What the side bar shows

The switch under the filter has four choices:

| Choice | What the side bar shows |
|---|---|
| **Pages** | The console's pages, in groups. This is the default. |
| **Namespaces** | A tree of objects by namespace: each namespace, its Services with their running Tasks under them, Tasks that belong to no Service, and its Volumes. |
| **Nodes** | A tree of objects by node: each node (managers marked **manager**), the running Tasks on it and the Volumes whose data is on it. Only the cluster admin has this choice. |
| **Codex** | The documentation's contents: its sections and their topics, the one open marked. The filter narrows them by title. Opening a documentation page switches to it, and leaving puts back the choice that was showing. |

The choice is kept in your browser for your next visit.

### The pages

In the **Pages** view the side bar has these sections. A section opens and closes when you click its heading, and the console remembers which you closed. **Create** and **Configuration and access** start closed. A section always opens while the page you are on is in it.

| Section | Entries |
|---|---|
| **Pinned** | The pages you pinned, in your order. Shown once you pin a page. |
| **Observe** | **Overview**, **Alerts** (with a count of open alerts), **Availability**, **Topology**, **Diagnostics**. |
| **Applications** | **Services**, **Jobs**, **CronJobs**, **Tasks**, **Stacks**. |
| **Create** | **Deploy**, **Apps**, **Templates**, **Import compose**, **Apply YAML**, **Builder**. |
| **Storage and images** | **Volumes**, **Disk usage**, **Images**, **Builds**, and for the cluster admin **Backup targets**. |
| **Network** | **Network**, **Routes**, **NetworkPolicies**. |
| **Configuration and access** | **Secrets**, **Configs**, **RoleBindings**, and any other kind of object in a namespace. |
| **Clusters** | **All clusters** and each other cluster the admin listed. Shown only when other clusters are listed. |
| **Plugins** | The pages plugins add, in the namespaces you read. With **All I can see** chosen, each shows its namespace in brackets. |
| **Links** | Links the admin added in [Console settings](/docs/cluster/settings). They open in a new browser tab. |
| **Cluster** | For the cluster admin only: **Namespaces**, **Nodes**, **ImagePolicies**, **AlertReceivers**, **Operations**, **Audit**, **Console settings**. |

The **Alerts** entry shows the number of open alerts. The count is red when any alert is critical, amber otherwise. See [Alerts](/docs/observe/alerts).

A small dot after an entry means a draft is kept there: you started a form on that page (for example on **Deploy**) and left without finishing it. Open the page to go on where you left off.

A cluster link in the **Clusters** section opens the same page on that cluster's console. Each cluster's console has its own sign-in, so you may be asked to sign in there. See [Clusters](/docs/cluster/clusters).

### The object trees

In the **Namespaces** and **Nodes** views each object has its kind's icon, its name and a coloured dot for its state: green when it runs or is ready, amber while it starts or waits, red when it failed, is down or is lost. A Volume shows a red dot when it was lost with its node, and an amber one when its replica is stale. A closed branch shows how many entries are under it. Click a name to open its page, or the triangle beside it to open or close the branch. The trees update by themselves as objects change.

You can walk a tree with the keyboard: **Up** and **Down** move, **Right** opens a branch or goes into it, **Left** closes it or goes to its parent, **Home** and **End** go to the first and last entry, and **Enter** opens the page.

### Pinned pages

To pin a page, open it and click **Pin** in the top bar. To unpin it, click **Pin** again, or click the cross beside it in the **Pinned** section. To change the order, drag a pinned page by its grip, or focus it and press **Alt+Up** or **Alt+Down**. Pins are kept in your browser, so they are your own and are not shared with other users or other browsers.

### The foot of the side bar

At the foot of the side bar are your name (hover over it to see your role), a language selector when the console has more than one language, and **Sign out**.

## The workbench

The workbench is the strip at the bottom of every page. It holds tabs that stay open while you move between pages: a Task's logs, a shell in a Task, a Build's log, an object's events, and **Activity**.

- The status line at the very bottom shows what runs now in the cluster (for example a Volume being copied, with how much was sent), or else the latest thing that ended and how long ago. Click it to open or close the **Activity** tab. **Nothing has run lately** means there is nothing to show. **activity not current** means its stream failed.
- When tabs are open, each has a name. Click a tab to show it. **Close tab** closes the one shown, **Minimize** folds the workbench down (and **Expand** opens it again), and **Close all** closes every tab.
- Drag the grip on the workbench's top edge to make it taller or shorter. With the grip focused, **Up** and **Down** change its height (with **Shift**, in bigger steps).
- With a tab focused, **Left**, **Right**, **Home** and **End** move between tabs, and **Alt+Left** or **Alt+Right** move the tab itself.

## Dropping files

You can drop a file anywhere on the console. A Compose file opens in [Import compose](/docs/create/import); other YAML or JSON opens in [Apply YAML](/docs/create/apply). Any other file is refused with a note, unless you drop it on a field that takes it (for example an archive or a backup on its own field).

## On a narrow window

When the window is narrower than 48rem (about 768 pixels at the usual text size), the side bar is hidden until you ask for it with the side bar button or **[**, and it closes again when you go to a page.
