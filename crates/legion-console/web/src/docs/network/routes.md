---
title: Routes
summary: List, create, and inspect the Routes that send HTTP and HTTPS requests for a host and path to a Service.
pages: /k/Route, /k/Route/*
order: 20
related: network/network, network/network-policies, apps/services, config/secrets, observe/topology, create/apply
---
A **Route** sends HTTP requests for a host and a path to a Service of its namespace. Every node started with `--ingress-listen` runs a proxy that serves the Routes. With `--ingress-tls-listen`, it serves HTTPS too.

A Route has these fields:

| Field | What it does |
|---|---|
| `host` | The request's host, in lower case, without a port. `*.example.org` matches any one label in front of `example.org`. |
| `path` | A path prefix of whole segments, `/` by default. `/shop` matches `/shop` and `/shop/cart`, not `/shopping`. |
| `service` | A Service of the Route's namespace. |
| `port` | The Service's port. Needed when the Service has more than one TCP port. |
| `protocol` | How the proxy talks to the backend: `http1` (default) or `h2c` (alias `grpc`, HTTP/2 in the clear with trailers preserved for gRPC). |
| `retries` | How many other ready tasks to try when a backend refuses or resets a connection before sending headers (up to `5`). Unset retries safe empty-body `GET`/`HEAD`/`OPTIONS` once; `0` disables retries; `1..=5` also retries `PUT`/`DELETE` with bodies up to 64 KiB. `POST` is never retried. |
| `tls.secret` | A Secret of the namespace holding the certificate chain and private key in PEM, for HTTPS. |
| `tls.acme` | Have the leader get and renew the certificate from an ACME authority (Let's Encrypt by default), validated over HTTP-01 on port 80, or over DNS-01 when `tls.acme.dns` is set (required for `*.` wildcards and private routes). |

A request goes to the Route that matches its host with the longest path. An exact host wins over a wildcard. The proxy then sends it to the Service's ready tasks in turn. The backend sees the client in `X-Forwarded-For`. WebSockets work over both HTTP/1.1 and HTTP/2 (RFC 8441).

## Opening it

- In the side bar, choose **Network**, then **Routes**.
- On the [Topology](/topology) page, open a Route's menu and choose **Open**.

The list is at `/k/Route`. A Route's page is at `/k/Route/<namespace>/<name>`.

## What it shows

### The list

| Column | What it shows |
|---|---|
| **Name** | The Route's name, linked to its page. |
| **Namespace** | Its namespace. |
| **Host** | The host it serves. |
| **Path** | The path prefix, `/` when the Route names none. |
| **Service** | The Service it sends requests to, linked to its page. |
| **Port** | The Service's port, when the Route names one. |
| **Protocol** | Backend protocol: `http1` (muted) or `h2c` for HTTP/2 cleartext and gRPC backends. |
| **TLS** | For HTTPS, the Secret holding the certificate: **Secret shop-cert**, **ACME, in Secret shop-cert** (HTTP-01), or **ACME DNS-01, in Secret shop-cert**. Empty for plain HTTP. |
| **Certificate** | For a Route with `tls.acme`: **pending** before the first order, **validating** while the authority checks the host, **valid until** a date (amber within a week of it), **expired**, or **failing** in red when the last order failed. |

The filter takes words, which match names, and labels as `key=value`, `key!=value` or `!key`. The count beside it reads "n of total, live": the list updates as Routes change. Click a heading to sort. Tick rows to delete several at once.

### A Route's page

The **Details** tab shows notes on the Route, then **Host**, **Path**, **Service**, **Port**, **Protocol**, **Retries**, **TLS** and **Certificate**. For a Route with `tls.acme` it also shows:

- **ACME challenge**: **HTTP-01** or **DNS-01** with the configured provider (`cloudflare`, `rfc2136`, or `webhook`).
- **ACME authority**: Let's Encrypt, or the directory the Route names, and the account's email if it gives one.
- **Why**: why the last order failed, and how many failed in a row.
- **Next try**: when the leader orders again after a failure.

Then come **Version**, **UID** and **Labels**. Empty facts are left out. You can add and remove labels there.

The **YAML** tab shows the whole Route. Its `status.acme` holds the same certificate state: `notAfter`, `error`, `failures` and `retryAt`.

**Edit YAML** opens the Route in [Apply YAML](/docs/create/apply). **Delete** deletes it.

A Service's page lists its Routes as links under **Open**, as `http://host/path`, or `https://` for a Route with TLS.

## Tasks

### How to create a Route

1. On the Routes list (`/k/Route`), choose **New Route** (or **Create one** on an empty list) to open the guided form with live YAML preview.
2. Fill in **Name**, **Namespace**, **Host**, **Path prefix**, and **Backend Service** (autocomplete lists Services in the chosen namespace), plus optional **Port**, **Backend protocol** (`http1` or `h2c`), **Retries**, and **TLS / HTTPS** (existing Secret, ACME HTTP-01, or ACME DNS-01 with Cloudflare, RFC 2136, or Webhook).
3. Choose **Show changes** to dry-run and review the diff, then **Create Route**.
4. Or open [Apply YAML](/apply) and apply the YAML directly:

```yaml
apiVersion: legion/v1
kind: Route
metadata:
  name: shop
  namespace: shop
spec:
  host: shop.example.org
  path: /
  service: web
  port: 8080
```

### How to serve a Route over HTTPS

With a certificate you have, put the chain and the key in a Secret of the namespace, then name it:

```yaml
apiVersion: legion/v1
kind: Route
metadata:
  name: shop
  namespace: shop
spec:
  host: shop.example.org
  service: web
  tls:
    secret: shop-cert
```

To have the leader get the certificate from Let's Encrypt, add `acme`:

```yaml
  tls:
    secret: shop-cert
    acme:
      email: ops@example.org
```

Applying a Route with `acme` accepts the authority's terms. With HTTP-01 (the default), the host's name must lead to a node serving port 80. For a wildcard host (`*.example.org`) or a private host not reachable on port 80, add `acme.dns` with one provider (`cloudflare`, `rfc2136`, or `webhook`) referencing a Secret of the Route's namespace:

```yaml
  host: "*.example.org"
  tls:
    secret: wildcard-cert
    acme:
      email: ops@example.org
      dns:
        cloudflare:
          apiTokenSecret: cf-dns-token
```

### How to change a Route

1. Open the Route's page and choose **Edit YAML**.
2. Change it and apply.

### How to delete a Route

1. On its page, choose **Delete**, and confirm "Delete Route shop/shop?".
2. Or tick it in the list and choose **Delete**.

The host is no longer routed to the Service.

## Permissions

Any role in a namespace lets you see its Routes. Creating, changing, labelling and deleting them needs the `edit` or `admin` role in the namespace, or cluster admin. Otherwise the buttons are disabled, with the reason, for example "Read only: your role in shop is view."

## Troubleshooting

**"No Routes here yet."** No Route is in this namespace. Choose **Create one** or **Write YAML** to make one.

**Requests get 404.** No Route matches the request's host and path. Check the host, in lower case and without a port, and the path prefix.

**Requests get 503.** The Service has no ready task.

**Requests get 502 or 504.** A task does not answer, or did not answer within 5 seconds.

**The HTTPS handshake fails.** The node has no certificate for the host. Check that the Secret holds a certificate and a key in PEM. If nodes are labelled `legion.ingress=true`, only those nodes can read certificates, so HTTPS works only on them.

**The ACME certificate does not arrive.** Read **Why** on the Route's **Details** tab, or `status.acme.error` on the **YAML** tab. After a failure the leader waits 10 minutes, then twice as long each time, up to a day. A changed Route is tried again at once.

**Applying is refused because another namespace has the host.** A host, and a `*.` host covering it, belong to one namespace's Routes.
