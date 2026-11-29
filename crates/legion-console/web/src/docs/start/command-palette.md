---
title: The command palette
summary: How to use Ctrl+K to jump to any page or object, open logs or a shell in the workbench, and change the theme or density, and how to see the keyboard shortcuts.
order: 40
related: start/tour, reference/shortcuts, apps/tasks
---
The command palette is a search box over the whole console. Type part of a name and press **Enter** to go there. It finds pages, kinds of object, your pinned and recent pages, and the Services, Tasks, Volumes and Builds of the namespace you are looking at. It also runs a few actions: keeping a Task's logs open, opening a shell in a Task, and changing the theme or the density.

## Opening it

Press **Ctrl+K** (on a Mac, **Cmd+K** works too) on any page, or click **Jump or run…** in the top bar. Press **Ctrl+K** again, **Escape**, **Close**, or click outside it to close it.

## What it shows

The palette has a search box, **Jump to a service, task, volume, studio, or action…**, and a list under it. Each entry shows an icon, its group, its name in bold and, on the right, a detail: a page's address or shortcut, an object's state, or what an action is for.

| Group | Entries |
|---|---|
| **Pinned** | The pages you pinned to the side bar. |
| **Recent** | The last pages you visited, up to eight, not counting the page you are on or pages you pinned. |
| **Navigation** | The console's pages (Overview, Stacks, Diagnostics, Disk usage, Volumes, Images, Topology, Apply YAML, Deploy, Apps, Templates, Import compose, Network, Alerts; and for the cluster admin Operations, Audit and Console settings), then the list page of each kind of object you may see, such as **Services** or **Routes**. |
| **Cluster objects** | Each Service, Task, Volume and Build in the namespace chosen in the top bar (all you can see, with **All I can see**), and for the cluster admin each Node. An entry reads as its kind, namespace and name, for example `Service shop/web`, with its state on the right. |
| **Quick actions** | **Keep logs open: …** for each Task, **Open jail shell: …** for each running Task you may change, **Switch to dark theme**, **Switch to light theme**, **Follow system theme**, and **Switch to compact density** or **Switch to comfortable density**. |

With nothing typed, the palette shows the first 40 entries. As you type, it shows up to 40 entries that match.

## Tasks

### How to jump to a page or object

1. Press **Ctrl+K**.
2. Type part of its name, for example `web` or `vol db`.
3. Use **Up** and **Down** to choose an entry, or point at it with the mouse.
4. Press **Enter**, or click the entry.

Every word you type must appear somewhere in the entry's name, detail or group, in any order. Entries whose name starts with your first word come first. So `task web` finds the Tasks with `web` in their names, and `vol` finds Volumes, the Volumes page and anything else whose text has `vol`.

> **Tip:** The palette searches the namespace chosen in the top bar. To find an object in another namespace, choose that namespace, or **All I can see**, first.

### How to keep a Task's logs open while you work

1. Press **Ctrl+K** and type the Task's name.
2. Choose **Keep logs open: namespace/name**.

The logs open in a tab of the workbench at the bottom of the page, and stay there as you move between pages. See [The console at a glance](/docs/start/tour#the-workbench).

### How to open a shell in a Task

1. Press **Ctrl+K** and type the Task's name.
2. Choose **Open jail shell: namespace/name**.

A terminal opens in the workbench, inside the Task's jail. This entry shows only for running Tasks, and only if your role in the Task's namespace is `edit` or `admin`.

### How to change the theme or density

Press **Ctrl+K**, type `theme` or `density`, and choose the entry. **Compact** density fits more rows on the screen; **comfortable** is the default. Both are kept in your browser.

## Keyboard shortcuts

Press **?** on any page, or click the question mark in the top bar and choose **Keyboard shortcuts**, to see the keyboard shortcuts. The list shows the general keys (**Ctrl+K**, **?**, **/**, **[**, **Alt** with the arrows) and the **g** chords that go to a page, such as **g** then **t** for Topology. Close it with **Close**, **Escape** or a click outside it. Every shortcut is listed in [Keyboard shortcuts](/docs/reference/shortcuts).

## Permissions

Anyone signed in can use the palette. It lists only what you may see: kinds of cluster-wide object, Nodes and the cluster admin's pages appear only for the cluster admin, and **Open jail shell** only where you may change things.

## Troubleshooting

| What you see | What it means |
|---|---|
| **No matching commands or objects.** | Nothing has every word you typed. Try fewer words, or check the namespace chosen in the top bar. |
| An object you just made is missing | The palette keeps the objects it read for 30 seconds and shows them at once when opened again. Close it and open it again after that time. |
| No objects at all, only pages | The lists could not be read, or the namespace has no Services, Tasks, Volumes or Builds. |
