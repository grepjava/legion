---
title: Templates
summary: Deploy from the built-in example compose files, or from compose files saved as templates.
pages: /templates
order: 30
related: create/import, apps/stacks, create/apps, config/configs
---
Templates are compose files to deploy from. Every console has the examples that come with Legion. Compose files saved from [Import compose](/docs/create/import) are templates too: each is kept as a Config labelled `legion.template: compose`. Choosing a template opens it on Import compose, where its variables become fields to fill in before deploying.

## Opening it

- In the side bar, choose **Create** > **Templates**. The address is `/templates`.

## What it shows

One card per template:

| Part | What it is |
|---|---|
| Name | The template's name, a link to use it. |
| Where it is from | `example` for a built-in example, or `saved in {namespace}` for a saved one. |
| About | The first comment lines of the compose file, up to the first empty comment line. |
| **Use** | Opens the template on [Import compose](/import). |

The examples are:

| Example | What it deploys |
|---|---|
| `counter` | A hit counter: a web tier of two tasks counting in Redis, which keeps its count on a Volume. |
| `node` | Node.js from FreeBSD's packages: two tasks of a small HTTP server, its code from a Config, published on port 30083 of every node. |
| `postgres` | PostgreSQL 17 from FreeBSD's packages: one server, its data on a Volume, the superuser's password from a Secret made of `POSTGRES_PASSWORD`. The namespace must allow `sysvipc`. |
| `python` | Python 3 from FreeBSD's packages: two tasks of a small HTTP server, its code from a Config, published on port 30084 of every node. |
| `redis` | Redis from FreeBSD's packages, its data on a Volume, found by the other services of its namespace as `redis`. |
| `static-site` | Two nginx tasks behind one VIP, published on port 30081 of every node, the page and nginx's configuration from Configs. |

Each example's own **About** text on its card says more. Most take an `IMAGE` variable: where the image is, such as `localhost/examples/nginx:1` once loaded with `legion image load`, or a registry's reference.

## Tasks

### How to deploy from a template

1. Open **Create** > **Templates**.
2. Choose **Use** on the template.
3. On Import compose, the stack is named as the template. Fill in the **Variables** and the **Namespace**.
4. Choose **Show changes**, then **Deploy**.

### How to add a template

1. Open [Import compose](/import) and paste the compose file.
2. Under **Save as a template**, type a **Name** and the namespace to keep it **In namespace**.
3. Choose **Save**.

A Config applied with `legion apply` and labelled `legion.template: compose` is a template too. Begin the file with comment lines to give it an **About** text:

```yaml
# A small web site: nginx serving one page.
#
services:
  web:
    image: "${IMAGE:-localhost/examples/nginx:1}"
    ports: ["30081:80"]
```

### How to remove a template

A saved template is a Config. Open **Configuration and access** > **Configs**, find it in the namespace it was saved in, and delete it. The examples cannot be removed.

## Permissions

Any signed-in user sees the examples. Saved templates show from the namespaces you may read. To save a template, you need the `edit` or `admin` role in its namespace.

## Troubleshooting

| What you see | What it means |
|---|---|
| A red message over the cards | The templates could not be listed. |
| A saved template is missing | It is in a namespace you may not read, or its Config is not labelled `legion.template: compose`. |
| `no template {namespace}/{name}` on Import compose | The template was removed, or the link names one you may not read. |
