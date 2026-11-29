---
title: Import compose
summary: Turn a compose file into Legion objects, look them over with what Legion cannot honour, and deploy them as a stack.
pages: /import
order: 40
related: apps/stacks, create/templates, create/apps, create/apply
---
Import compose takes a compose v3 file (`docker-compose.yml`) and shows the Legion objects it becomes, as `legion stack deploy` would apply them: Services, Volumes, Secrets and Configs. It says what in the file Legion cannot honour, gives each of the file's variables a field, and deploys the objects as a [stack](/docs/apps/stacks). A compose file can also be saved here as a [template](/docs/create/templates) to deploy again.

## Opening it

- In the side bar, choose **Create** > **Import compose**. The address is `/import`.
- On [Templates](/templates), choose **Use** on a template. The page opens with its compose file (`/import?template=<name>`).
- On [Apps](/apps), choose **Deploy** on an app. The page opens with the app's compose file and its variables filled in (`/import?app=<id>`).
- On the [Stacks](/stacks) page, choose **Import a compose file**.
- Drop a file named `compose.yaml`, `compose.yml`, `docker-compose.yml` (or with a part between, such as `compose.prod.yaml`) anywhere in the console. It opens here.
- On a Service using a Linux image, choose the native recipe's link.

## What it shows

The page has the inputs on one side and the objects on the other.

### Inputs

| Field | What it is |
|---|---|
| **Stack** | The stack's name. Every object made is labelled `legion.stack: <stack>`. Required. |
| **Namespace** | The namespace to deploy in. Empty: for the cluster admin, a namespace of the stack's name; for anyone else, the namespace chosen at the top, or the only one you may change. The hint beside the field says which. |
| **Variables** | A field for each `${NAME}` the file uses, with its default as the placeholder. `(required)` marks one with no default. |
| Compose file | The file. Paste it, or drop a file on it. |
| **Save as a template** | **Name**, **In namespace** and **Save**: keeps the file as a template. |

When the page was opened from Apps, a card over the inputs shows the app's name and what it does, and says: `From the daemonless catalog. Its data goes on the Volumes it names; a secret it asks for was made up here: note it before deploying.`

### Objects

The file is converted again a moment after each change. The other side shows:

| Element | What it is |
|---|---|
| `Not honoured: {warning}` | Each part of the file Legion does not honour, such as a bind mount, `depends_on` or `privileged`. |
| Objects | The YAML of the objects the file becomes. |
| **Show changes** | A dry run: each object with `would be created` or `would be updated`, and its diff against what is stored. |
| **Deploy** | Applies the objects. Each is shown with its result and version; a Service's key links to its page. |

Files the compose file names (an `env_file`, a config's `file`) are not read here. Put their content in the compose file, for example as a config's `content`.

For what each compose key becomes, see `docs/COMPOSE.md` in the Legion source.

## Tasks

### How to deploy a compose file

1. Open **Create** > **Import compose**.
2. Paste the compose file in the editor, or drop it there.
3. Type the **Stack** name, for example `site`.
4. Leave **Namespace** empty to deploy into the namespace its hint names, or type another.
5. Fill in the **Variables**.
6. Read the warnings and the objects.
7. Choose **Show changes** to check with the server.
8. Choose **Deploy**.
9. Choose a Service's key to follow it, or open [Stacks](/stacks) to see the stack.

### How to deploy an app from the catalog

1. Open [Apps](/apps) and choose **Deploy** on the app.
2. Look over the variables. A secret the app needs was made up here: note it before you deploy.
3. Choose **Deploy**.

See [Apps](/docs/create/apps).

### How to save a compose file as a template

1. Under **Save as a template**, type the template's **Name**.
2. Type the namespace to keep it in under **In namespace**. Default the namespace chosen at the top, or `default`.
3. Choose **Save**.

The page says `Saved as Config {namespace}/{name}.` The file is kept as a Config labelled `legion.template: compose`, and shows on [Templates](/templates) from then on.

### Example

```yaml
services:
  web:
    image: "${IMAGE:-registry.example/site/nginx:1}"
    ports: ["30081:80"]
    deploy:
      replicas: 2
      update_config: { parallelism: 1, order: start-first }
      resources: { limits: { memory: 64M } }
```

This file has one variable, `IMAGE`, with a default. It becomes a Service `web` of two replicas, its port 80 published on port 30081 of every node.

## Permissions

| What | Role needed |
|---|---|
| Convert and look at the objects | Any signed-in user |
| **Show changes** and **Deploy** | `edit` or `admin` in the target namespace (the one typed, or the one the empty field stands for), or the cluster admin |
| **Save** a template | `edit` or `admin` in the namespace typed under **In namespace** |

With **Namespace** empty, a user deploys into the namespace they work in. Type another to deploy there.

## Troubleshooting

| What you see | What it means |
|---|---|
| Nothing on the objects side | **Stack** or the compose file is empty. |
| An error over the objects | The file could not be converted, for example YAML that is not valid, a port range, or `build` without `image`. The message says where. |
| `Not honoured: …` | That part of the file is ignored. The rest deploys. Change the file if you need it. |
| `no template {name}` | The template asked for in the address is not there, or you may not read its namespace. |
| **Deploy** disabled with a reason | Your role does not let you write in the target namespace. |
| An error over the objects after opening an app | The manager could not fetch the app's manifest from the daemonless catalog. See [Apps](/docs/create/apps#troubleshooting). |
