---
title: Keyboard shortcuts
summary: Every keyboard shortcut and g chord in the console, and the keys that work in its menus, trees, tables and dialogs.
order: 10
related: start/command-palette, start/tour, observe/topology
---
The console can be used from the keyboard alone. This topic lists every shortcut. Press **?** on any page to see the main ones in the console itself.

## Global shortcuts

These work on every page once you are signed in. Apart from **Ctrl+K**, they do nothing while you type in a field, while the focus is in a terminal or a dialog, or while the command palette or the shortcuts list is open. They are also ignored when you hold **Ctrl**, **Alt** or **Cmd** (other than for **Ctrl+K**).

| Keys | What they do |
|---|---|
| **Ctrl+K** (or **Cmd+K**) | Opens or closes the [command palette](/docs/start/command-palette): jump to a page or object, or run an action. Works even in a field. |
| **?** | Shows the list of keyboard shortcuts. |
| **F1** | Opens this page's topic in the Codex. Works even in a field. |
| **/** | Puts the cursor in the page's filter or search box, with its text selected. If the page has none, in the side bar's **Filter menu…** box. |
| **[** | Hides or shows the side bar. |

## Go to a page: the g chords

Press **g**, let go, then press the second key within about a second.

| Keys | Page |
|---|---|
| **g** then **o** | Overview |
| **g** then **a** | Alerts |
| **g** then **t** | Topology |
| **g** then **n** | Network |
| **g** then **v** | Volumes |
| **g** then **i** | Images |
| **g** then **b** | Builder |
| **g** then **s** | Stacks |
| **g** then **d** | Deploy |
| **g** then **y** | Apply YAML |
| **g** then **h** | The Codex |
| **g** then **c** | Operations (the cluster admin only) |

## Reordering

| Keys | Where | What they do |
|---|---|---|
| **Alt+Up**, **Alt+Down** | A pinned page in the side bar | Moves the pinned page up or down. |
| **Alt+Left**, **Alt+Right** | A workbench tab | Moves the tab left or right. |

## The command palette

| Keys | What they do |
|---|---|
| **Up**, **Down** | Choose the previous or next entry. The list wraps round. |
| **Enter** | Runs the chosen entry. |
| **Escape** | Closes the palette. |

## The side bar's object trees

In the **Namespaces** and **Nodes** views of the side bar:

| Keys | What they do |
|---|---|
| **Up**, **Down** | Move to the previous or next entry. |
| **Right** | Opens a closed branch, or moves into an open one. |
| **Left** | Closes an open branch, or moves to the parent. |
| **Home**, **End** | Move to the first or last entry. |
| **Enter** | Opens the entry's page. |

## The workbench

| Keys | Where | What they do |
|---|---|---|
| **Left**, **Right** | A workbench tab | Show the previous or next tab. |
| **Home**, **End** | A workbench tab | Show the first or last tab. |
| **Up**, **Down** | The workbench's resize grip | Make the workbench taller or shorter. |
| **Shift+Up**, **Shift+Down** | The workbench's resize grip | The same, in bigger steps. |

## Menus

The menus opened by a right-click, for example on the [Topology](/docs/observe/topology) page:

| Keys | What they do |
|---|---|
| Menu key, or **Shift+F10** | Opens the menu of the focused item. |
| **Up**, **Down** | Move between entries. |
| **Home**, **End** | Move to the first or last entry. |
| **Right** | Opens the submenu of the entry. |
| **Left** | Closes the submenu and goes back. |
| **Escape** | Closes the submenu, or the menu. |
| **Enter** | Chooses the entry. |
| **Tab** | Closes the menu. |

## The Topology map

| Keys or action | What it does |
|---|---|
| **Ctrl** with the mouse wheel, or a pinch | Zooms in or out. |
| **Tab** | Moves between the map's Routes, ports, Services, pods, Volumes and nodes. |
| **Enter** | Opens the focused item's page. |
| Menu key, or **Shift+F10** | Opens the focused item's menu. |

## Dialogs

The shortcuts list and the command palette close with **Escape** or a click outside them. A confirmation dialog (the one that asks before a change) closes with **Escape**, which is the same as **Cancel**; a click outside it does not close it. In a confirmation dialog, **Enter** chooses the action once it is allowed (for example once you have typed the name it asks for).

## Without the keyboard

Two more shortcuts use the mouse. Drop a Compose file anywhere on the console to open it in **Import compose**, or other YAML to open it in **Apply YAML**. Drop an archive or a backup on its own field to choose it there.
