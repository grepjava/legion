---
title: Workload identities
summary: Give pods short-lived, auto-rotated SPIFFE X.509 certificates and optional OIDC JWTs on tmpfs for pod-to-pod mTLS, Legion API RBAC, and external federation.
pages: /k/Service/*, /k/Job/*, /k/CronJob/*
order: 45
related: config/access, config/secrets, storage/images, network/network-policies
---
A pod can opt in to a **workload identity**: a short-lived X.509 client/server certificate signed by the cluster CA (and optionally a signed ES256 OIDC JWT), generated per pod on the node agent and rotated automatically before expiry without restarting containers.

Private keys live only in the pod's private `0700` `tmpfs` and never touch ZFS disk.

## Enabling workload identity

Add `identity` under `spec.pod` (or `spec.template.pod` for a CronJob):

```yaml
apiVersion: legion/v1
kind: Service
metadata:
  name: api
  namespace: shop
spec:
  replicas: 2
  pod:
    identity:
      enabled: true
      ttl: 24h            # optional; 1m .. 168h (default 24h)
      mountPath: /var/run/legion/identity
      token: true         # optional; also write signed OIDC JWT
      audiences:          # optional; defaults to the cluster OIDC issuer
        - https://vault.example
    containers:
      - name: app
        image: registry.example/api:1
```

## Mounted files and environment variables

Every init and app container receives `<mountPath>` mounted read-only:

| File | Contents |
|---|---|
| `cert.pem` | Short-lived leaf X.509 certificate with SPIFFE URI SAN and service DNS SANs. |
| `key.pem` | Private key generated on the node agent (never leaves RAM). |
| `ca.pem` | Cluster CA trust bundle (includes both CAs during CA rotation). |
| `bundle.pem` | Combined PEM (`cert.pem` + `key.pem` + `ca.pem`) usable directly by `legion`. |
| `spiffe-id` | The workload's SPIFFE ID (e.g. `spiffe://legion.local/ns/shop/svc/api`). |
| `token` | Signed ES256 OIDC JWT (present only when `token: true`). |

The agent also injects default environment variables (unless already set on the container): `LEGION_IDENTITY_DIR`, `LEGION_IDENTITY` (`<mountPath>/bundle.pem`), `LEGION_SPIFFE_ID`, and `LEGION_SERVER`.

## Auto-rotation without restarts

The node agent rotates the keypair, certificate, and JWT at two-thirds of `ttl`, and immediately whenever the cluster CA rotates. Files are updated via an atomic `..data` symlink swap inside the mounted directory so running processes observe rotated credentials with no gap and no container restart.

## Access control (RBAC)

A workload certificate carries zero Legion API or built-in cluster registry rights by default. Grant rights in a namespace with a [RoleBinding](/docs/config/access) naming the workload:

- **Service**: `service:<namespace>/<service>` (SPIFFE ID `spiffe://<trust-domain>/ns/<namespace>/svc/<service>`)
- **Job**: `job:<namespace>/<job>` (SPIFFE ID `spiffe://<trust-domain>/ns/<namespace>/job/<job>`)
- **CronJob**: `cronjob:<namespace>/<cronjob>` (SPIFFE ID `spiffe://<trust-domain>/ns/<namespace>/cronjob/<cronjob>`)

```yaml
apiVersion: legion/v1
kind: RoleBinding
metadata:
  name: api-reader
  namespace: shop
spec:
  user: service:shop/api
  role: view
```

Deleting or changing the RoleBinding takes effect immediately for both the Legion API and the built-in cluster OCI registry. Workloads can never access cluster-wide objects or sign in to the web console.

## OIDC discovery and federation

When the HTTPS console gateway is enabled, managers serve unauthenticated read-only OIDC metadata for workload JWTs:

- `GET /.well-known/openid-configuration`
- `GET /.well-known/jwks.json`

External systems (Vault, AWS STS, GCP Workload Identity, custom services) can verify the mounted `token` file against those endpoints. Set `--trust-domain` on `legion daemon` to change the SPIFFE trust domain from `legion.local`.
