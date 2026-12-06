---
title: Log sinks
summary: Ship structured task logs off-node to Loki, OpenTelemetry (OTLP/HTTP), S3, or RFC 5424 syslog with bounded local buffering.
pages: /k/LogSink, /k/LogSink/*
order: 55
related: apps/resources, observe/alerts, config/secrets, create/apply
---
A `LogSink` configures node agents to ship structured task logs off-node to an external collector or object store. Agents tail container logs asynchronously outside the jail stdout/stderr path and buffer batches in a strictly bounded memory and optional disk-spill ring so an unreachable destination never stalls running workloads or `legion logs`.

## Destinations

Exactly one destination block is set in `spec`:

- **`loki`**: Grafana Loki HTTP push API (`/loki/api/v1/push`), with optional `authSecret`, `tenantId`, and static `labels`.
- **`otlp`**: OpenTelemetry OTLP/HTTP JSON (`POST /v1/logs`), with optional `headersSecret`.
- **`s3`**: NDJSON (gzip-compressed by default) written to a cluster-scoped `BackupTarget` (`target`) or an inline S3 configuration (`inline`), partitioned by namespace, service, date, and node.
- **`syslog`**: RFC 5424 syslog over `udp`, `tcp`, or `tls` (with optional custom `caSecret`), configurable `facility`, and `appName`.

## Scope and security

- A `LogSink` is namespaced and ships logs only for tasks in its own namespace by default, optionally filtered by `spec.service` and/or `spec.selector`.
- Setting `spec.allNamespaces: true` ships logs across every namespace and is restricted to the cluster administrator.
- Credentials (`authSecret`, `headersSecret`, `caSecret`) are resolved strictly from the `LogSink`'s own namespace; referencing a cluster `BackupTarget` via `spec.s3.target` requires read access to `BackupTarget`.

## Opening it

- In the side bar, open **Observe** and choose **LogSinks**. The address is `/k/LogSink`.
- Choose a sink's name to open its page, `/k/LogSink/<namespace>/<name>`.

## What it shows

### The list

| Column | What it is |
|---|---|
| **Name**, **Namespace** | The `LogSink`. |
| **Destination** | `loki`, `otlp`, `s3`, or `syslog`. |
| **Scope** | `all namespaces`, the selected services or labels, or every task in the namespace. |
| **Sent** | Total log lines delivered across reporting nodes. |
| **Dropped** | Total log lines dropped due to backpressure across reporting nodes. |
| **State** | `ready`, or `failing` while any node's latest delivery failed. |
| **Why** | The latest delivery error reported by a node, until delivery succeeds again. |

### A sink's page

**Details** shows the same fields plus total buffered bytes, version, UID, and labels. **YAML** shows the full object, including per-node delivery counters under `status.nodes`.

## Example

```yaml
apiVersion: legion/v1
kind: LogSink
metadata:
  name: loki-app
  namespace: default
spec:
  service: web
  loki:
    url: http://loki.monitoring.svc:3100/loki/api/v1/push
  buffer:
    maxMemoryBytes: 4Mi
    maxDiskBytes: 16Mi
    batchLines: 200
    flushInterval: 2s
```
