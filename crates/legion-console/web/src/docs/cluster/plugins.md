---
title: Plugins
summary: Add pages of your own to the console, as a Config holding one HTML page, which reads its namespace as the user and changes nothing.
pages: /plugins/*/*
order: 60
related: config/configs, config/access, create/apply
---
A plugin is a page for something Legion does not know about, shown inside the console: a team's runbook, a view of their Services laid out their way. It is a [Config](/docs/config/configs) holding one self-contained HTML page, labelled `legion.console-plugin: page`. The Config's name is the page's name in the menu.

A plugin is fenced in:

- It runs in a sandbox of its own origin: no cookie, no session, none of the console's storage.
- Its scripts reach no address (`connect-src 'none'`). Only the console may frame it.
- It asks the console for what it reads, in messages. The console answers as the user, for the plugin's own namespace alone, and reads only: no writes, no cluster-wide kinds.

So a plugin learns nothing its author could not read already, and acts for no one.

## Opening it

- In the side bar, open **Plugins** and choose the plugin. The section lists the plugins in the namespaces you may read; with **All I can see**, each is followed by its namespace in brackets. With a namespace chosen, only that namespace's are listed.
- The page is `/plugins/<namespace>/<name>`.

## What it shows

The title is the plugin's name, `plugin in NAMESPACE`. Under it the console says: `A page added in NAMESPACE. It reads that namespace as you, and nothing else; it cannot change anything.` The plugin's page fills a frame below.

## Tasks

### How to add a plugin

1. Write one HTML page, with its scripts and styles inline. Images and fonts may be `data:` URIs. The whole page may be at most 500 KiB, a Config's limit.
2. Put it in a Config labelled `legion.console-plugin: page`, in the namespace it is for:

```yaml
apiVersion: legion/v1
kind: Config
metadata:
  name: services-at-a-glance
  namespace: shop
  labels:
    legion.console-plugin: page
spec:
  text: |
    <!doctype html>
    <html lang="en">
    <meta charset="utf-8">
    <title>Services at a glance</title>
    <ul id="list"></ul>
    <script>
      addEventListener('message', (e) => {
        const m = e.data;
        if (m?.legion !== 1) return;
        if (m.op === 'hello') parent.postMessage({ legion: 1, id: 1, op: 'list', kind: 'Service' }, '*');
        if (m.id === 1 && m.ok) {
          for (const s of m.result) {
            const li = document.createElement('li');
            li.textContent = s.metadata.name;
            document.getElementById('list').append(li);
          }
        }
      });
    </script>
```

3. Apply it with [Apply YAML](/apply) or `legion apply -f`. It appears in the side bar of anyone who may read the namespace.

Legion's repository has a fuller example in `examples/console-plugin/plugin.yaml`: the namespace's Services and their ready tasks, refreshed every 10 seconds.

### How a plugin talks to the console

When the frame has loaded, the console sends:

```
{legion: 1, op: "hello", namespace, language}
```

The plugin asks with `postMessage` to its parent:

| Request | Answer's `result` |
|---|---|
| `{legion: 1, id, op: "list", kind}` | The objects of that kind in the plugin's namespace. |
| `{legion: 1, id, op: "get", kind, name}` | One object. |
| `{legion: 1, id, op: "me"}` | `{name, role}`: the user, and their role in the namespace. |

Each answer is `{legion: 1, id, ok: true, result}`, or `{legion: 1, id, ok: false, error}`. `kind` must be a namespaced kind, such as `Service`, `Task`, `Volume` or `Config`.

### How to change or remove a plugin

It is a Config: open it under **Configs**, select **Edit YAML** to change the page, or **Delete** to remove it.

## Permissions

| To | Takes |
|---|---|
| See and open a plugin | `view` in its namespace |
| Add, change or remove one | `edit` in its namespace (writing Configs) |

What the plugin reads is what the user opening it may read: a `view` user's plugin cannot read Secrets.

## Troubleshooting

- **The frame stays empty or says it is waiting.** The page may wait for `hello` before it does anything: check it listens for `message` events with `legion: 1`.
- **`no such kind`.** The request named a kind Legion does not have.
- **`a plugin reads its own namespace only`.** The request named a cluster-wide kind, such as `Node`.
- **`which object?`.** A `get` had no `name`.
- **`no such request`.** The `op` was not `list`, `get` or `me`.
- **`no such plugin`.** The Config is missing, does not carry the label `legion.console-plugin: page`, or its value is not readable.
- **A script tries to fetch something and fails.** Plugins reach no address. Ask the console for objects instead, or put what the page needs in the page itself.
