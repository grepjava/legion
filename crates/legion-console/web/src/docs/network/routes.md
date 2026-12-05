---
title: Routes
summary: List, create, and inspect the Routes that send HTTP and HTTPS requests for a host and path to one or more Services, with canary weights, rewrites, rate limits, headers, and CORS.
pages: /k/Route, /k/Route/*
order: 20
related: network/network, network/network-policies, apps/services, config/secrets, observe/topology, create/apply
---
A **Route** sends HTTP requests for a host and a path to one or more Services of its namespace. Every node started with `--ingress-listen` runs a proxy that serves the Routes. With `--ingress-tls-listen`, it serves HTTPS too.

A Route has these fields:

| Field | What it does |
|---|---|
| `host` | The request's host, in lower case, without a port. `*.example.org` matches any one label in front of `example.org`. |
| `path` | A path prefix of whole segments, `/` by default. `/shop` matches `/shop` and `/shop/cart`, not `/shopping`. |
| `service` | Single backend Service of the Route's namespace (mutually exclusive with `backends`). |
| `port` | The Service's port. Needed when the Service has more than one TCP port. |
| `backends` | Weighted backend pool (`[{ service, port, weight }]`, up to 16 entries) for canary and blue/green traffic splits via smooth weighted round-robin. |
| `matches` | Ordered header/cookie match rules (`[{ headers, cookies, service, port }]`) evaluated before the weighted pool to pin canary testers or internal traffic to a specific Service. |
| `stripPrefix` | Remove the matched `path` prefix before forwarding (`/api/users` with `path: /api` forwards as `/users`). Mutually exclusive with `rewritePath`. |
| `rewritePath` | Replace the matched `path` prefix with a new prefix (`/api/users` with `path: /api`, `rewritePath: /v2` forwards as `/v2/users`). Preserves query strings. |
| `rateLimit` | Token-bucket rate limit (`requestsPerSecond`, optional `burst`, `by: clientIp | route`). Requests over the limit get `429 Too Many Requests` with `Retry-After`. ACME HTTP-01 challenges are never rate-limited. |
| `headers` | Custom response headers (`responseSet` to set/overwrite, `responseRemove` to strip headers like `Server` or `X-Powered-By`). |
| `cors` | Cross-Origin Resource Sharing (`allowOrigins`, `allowMethods`, `allowHeaders`, `exposeHeaders`, `allowCredentials`, `maxAgeSeconds`). Answers browser `OPTIONS` preflights directly with `204`. |
| `protocol` | How the proxy talks to the backend: `http1` (default) or `h2c` (alias `grpc`, HTTP/2 in the clear with trailers preserved for gRPC). |
| `retries` | How many other ready tasks to try when a backend refuses or resets a connection before sending headers (up to `5`). Unset retries safe empty-body `GET`/`HEAD`/`OPTIONS` once; `0` disables retries; `1..=5` also retries `PUT`/`DELETE` with bodies up to 64 KiB. `POST` is never retried. |
| `tls.secret` | A Secret of the namespace holding the certificate chain and private key in PEM, for HTTPS. |
| `tls.acme` | Have the leader get and renew the certificate from an ACME authority (Let's Encrypt by default), validated over HTTP-01 on port 80, or over DNS-01 when `tls.acme.dns` is set (required for `*.` wildcards and private routes). |

A request goes to the Route that matches its host with the longest path. An exact host wins over a wildcard. If any `matches` rule matches the request's headers and cookies, that backend is chosen; otherwise the proxy selects a backend from `backends` (or `service`) using smooth weighted round-robin and sends it to that Service's ready tasks in turn. The backend sees the client in `X-Forwarded-For`. WebSockets work over both HTTP/1.1 and HTTP/2 (RFC 8441).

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
| **Backends** | The single backend Service (linked to its page) or weighted backends with percentages (e.g. `web-v1 (90%), web-v2 (10%)`). |
| **Controls** | Summary of active traffic controls: match rule count, `stripPrefix` / `→ rewritePath`, rate limit (`rps`), `CORS`, and `headers`. |
| **Protocol** | Backend protocol: `http1` (muted) or `h2c` for HTTP/2 cleartext and gRPC backends. |
| **TLS** | For HTTPS, the Secret holding the certificate: **Secret shop-cert**, **ACME, in Secret shop-cert** (HTTP-01), or **ACME DNS-01, in Secret shop-cert**. Empty for plain HTTP. |
| **Certificate** | For a Route with `tls.acme`: **pending** before the first order, **validating** while the authority checks the host, **valid until** a date (amber within a week of it), **expired**, or **failing** in red when the last order failed. |

The filter takes words, which match names, and labels as `key=value`, `key!=value` or `!key`. The count beside it reads "n of total, live": the list updates as Routes change. Click a heading to sort. Tick rows to delete several at once.

### A Route's page

The **Details** tab shows notes on the Route, then **Host**, **Path**, **Backends**, **Controls**, **Port**, **Protocol**, **Retries**, **TLS** and **Certificate**. For a Route with `tls.acme` it also shows:

- **ACME challenge**: **HTTP-01** or **DNS-01** with the configured provider (`cloudflare`, `rfc2136`, or `webhook`).
- **ACME authority**: Let's Encrypt, or the directory the Route names, and the account's email if it gives one.
- **Why**: why the last order failed, and how many failed in a row.
- **Next try**: when the leader orders again after a failure.

Below the facts card, **Traffic controls** provides live canary controls:

- On a single-service Route, click **Start canary split** to pick a second Service and begin a `90/10` weighted split.
- On a weighted Route, drag the weight sliders or use the **90 / 10**, **50 / 50**, and **10 / 90** presets and click **Apply weights**, or click **Promote 100%** / **Abort canary** to return cleanly to a single-service Route and clear temporary match rules.
- Active **Header / cookie match rules**, **Path rewrite**, **Rate limit**, **Response headers**, and **CORS** rules are summarized in the same panel.

The **YAML** tab shows the whole Route. Its `status.acme` holds the same certificate state: `notAfter`, `error`, `failures` and `retryAt`.

**Edit YAML** opens the Route in [Apply YAML](/docs/create/apply). **Delete** deletes it.

A Service's page lists its Routes as links under **Open**, as `http://host/path`, or `https://` for a Route with TLS (including weighted percentages or match-rule indicators).

## Tasks

### How to create a Route

1. On the Routes list (`/k/Route`), choose **New Route** (or **Create one** on an empty list) to open the guided form with live YAML preview.
2. Fill in **Name**, **Namespace**, **Host**, **Path prefix**, and choose **Single Service** or **Weighted / Canary split** (autocomplete lists Services in the chosen namespace).
3. Expand **Traffic controls** to add header/cookie canary matches, path rewrites (`stripPrefix` or `rewritePath`), rate limiting, custom response headers, or CORS.
4. Choose **Backend protocol** (`http1` or `h2c`), **Retries**, and **TLS / HTTPS** (existing Secret, ACME HTTP-01, or ACME DNS-01).
5. Choose **Show changes** to dry-run and review the diff, then **Create Route**.
6. Or open [Apply YAML](/apply) and apply the YAML directly:

```yaml
apiVersion: legion/v1
kind: Route
metadata:
  name: shop
  namespace: shop
spec:
  host: shop.example.org
  path: /api
  stripPrefix: true
  backends:
    - service: api-v1
      weight: 90
    - service: api-v2
      weight: 10
  matches:
    - headers:
        x-canary: "true"
      service: api-v2
  rateLimit:
    requestsPerSecond: 100
    burst: 200
    by: clientIp
  headers:
    responseSet:
      X-Frame-Options: DENY
    responseRemove:
      - Server
  cors:
    allowOrigins:
      - https://shop.example.org
    allowMethods: [GET, POST]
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

### How to run a canary rollout

1. Deploy the new version as a separate Service (for example, `web-v2`) alongside the stable Service (`web-v1`).
2. Open the Route's page and click **Start canary split**, select `web-v2`, and apply the `90 / 10` split.
3. Shift traffic with the sliders or presets (`50 / 50`, `10 / 90`) as telemetry looks healthy.
4. Click **Promote 100%** on `web-v2` to switch the Route cleanly to single-service mode (`spec.service: web-v2`), or **Abort canary** to return 100% to `web-v1`.

### How to change a Route

1. Open the Route's page and use **Traffic controls** for live canary weights, or choose **Edit YAML**.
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

**Requests get 429 Too Many Requests.** The Route's `rateLimit` token bucket was exhausted for that client IP (or the whole Route when `by: route`). Wait the number of seconds in the `Retry-After` header or raise `requestsPerSecond` / `burst`.

**Requests get 503.** The chosen backend Service has no ready task.

**Requests get 502 or 504.** A task does not answer, or did not answer within 5 seconds.

**The HTTPS handshake fails.** The node has no certificate for the host. Check that the Secret holds a certificate and a key in PEM. If nodes are labelled `legion.ingress=true`, only those nodes can read certificates, so HTTPS works only on them.

**The ACME certificate does not arrive.** Read **Why** on the Route's **Details** tab, or `status.acme.error` on the **YAML** tab. After a failure the leader waits 10 minutes, then twice as long each time, up to a day. A changed Route is tried again at once.

**Applying is refused because another namespace has the host.** A host, and a `*.` host covering it, belong to one namespace's Routes.
