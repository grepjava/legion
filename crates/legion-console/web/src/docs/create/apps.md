---
title: Apps
summary: Pick a ready-to-deploy FreeBSD application from the daemonless catalog and deploy it as a stack.
pages: /apps
order: 20
related: create/import, apps/stacks, create/templates, storage/images
---
The Apps page lists FreeBSD applications from the daemonless catalog, ready to deploy as a [stack](/docs/apps/stacks). Each app is a compose file of FreeBSD-native OCI images, with what it asks for (its variables) described. Choosing an app opens it on [Import compose](/docs/create/import) with its variables filled in, so you look it over before anything is deployed.

The catalog is read from `https://catalog.daemonless.io/v1/daemonless` by the manager each time the page opens. Nothing of it is bundled with Legion or kept.

## Opening it

- In the side bar, choose **Create** > **Apps**. The address is `/apps`.

## What it shows

| Element | What it is |
|---|---|
| Search box | **Search by name or what it does…**: narrows the apps to those whose id, name, category or description hold every word typed. |
| Category buttons | **All**, then one button per category in the catalog. Choose one to show only its apps. |
| Count | How many apps are shown, of how many. |
| App cards | One per app, sorted by name, 24 to a page. |
| Pager | Under the cards when there are more than 24. |

Each card shows:

| Part | What it is |
|---|---|
| Badge and name | The app's first letter and its name. |
| Category and version | The app's category in the catalog, and its version when the catalog gives one. |
| Description | What the app does. |
| **Its site** | The app's own web site, in a new tab, when the catalog gives one. |
| **Deploy** | Opens the app on [Import compose](/import). |

## Tasks

### How to find an app

1. Open **Create** > **Apps**.
2. Type part of its name or what it does in the search box.
3. Or choose a category.

### How to deploy an app

1. Choose **Deploy** on the app's card.
2. [Import compose](/import) opens with the app's compose file, the stack named as the app, and each variable filled in with its default. A secret the app asks for (a password, a key) was made up for you.
3. Note any secret before you deploy. A new visit to the page makes up another.
4. Change **Namespace** if you want another than the stack's name, and change any variables.
5. Choose **Show changes**, then **Deploy**.

The app's data goes on the Volumes its compose file names. Removing the stack later keeps them.

## Permissions

Any signed-in user can see the catalog. To deploy an app, you need the `edit` or `admin` role in the namespace it goes to, or to be the cluster admin. See [Import compose](/docs/create/import#permissions).

## Troubleshooting

| What you see | What it means |
|---|---|
| `Reading the catalog…` | The manager is fetching the catalog. |
| `The catalog could not be read: {why}` | The manager could not fetch or read `catalog.json`, for example as it has no access to the internet. The catalog is read by the manager, not by your browser. |
| `Nothing matches.` | No app holds every word of the search in the category chosen. Choose **All** or change the search. |
