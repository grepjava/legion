---
title: Image policies
summary: Run images from chosen repositories only when they carry a good cosign signature, and optionally signed attestations such as an SBOM.
pages: /k/ImagePolicy, /k/ImagePolicy/*
order: 50
related: storage/images, apps/services, storage/builds
---
An ImagePolicy says that images from some repositories run only with a good signature: one made as `cosign sign --key` makes it, by one of the policy's public keys. It can also require attestations signed by those keys, such as an SPDX SBOM or SLSA provenance.

ImagePolicies are cluster-scoped. Every policy whose patterns match an image must be met.

## Opening it

- In the side bar, open **Cluster** and choose **ImagePolicies**. The section is shown only to the cluster admin.
- Or press Ctrl+K and type `ImagePolicies`.
- To open one, select its name. Its page is `/k/ImagePolicy/_/<name>`.

## What it shows

### The list

| Column | What it is |
|---|---|
| **Name** | The policy's name. |
| **Images** | Its repository patterns. |
| **Keys** | How many public keys it trusts. |
| **Mode** | `enforce` (the default) or `warn`. |
| **Attestations** | The attestation types each image must also carry, as URIs without `https://`. |

### A policy's page

**Details** shows the same fields, the version, UID, labels and notes. **YAML** shows the whole object, keys included.

## The spec

```yaml
apiVersion: legion/v1
kind: ImagePolicy
metadata:
  name: our-images
spec:
  images:
    - ghcr.io/example/**
    - registry.example.org:5000/shop/*
  keys:
    - |
      -----BEGIN PUBLIC KEY-----
      MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAE...
      -----END PUBLIC KEY-----
  mode: enforce
  attestations: [spdx]
```

| Field | What it is |
|---|---|
| `images` | Repository patterns: `registry[:port]/path`. `*` matches within one path segment; `**` matches any number of whole segments, none included. A pattern starts with a registry and holds no tag or digest. Docker Hub images are matched as `docker.io/library/NAME`. |
| `keys` | ECDSA P-256 public keys, PEM (`-----BEGIN PUBLIC KEY-----`), as `cosign generate-key-pair` makes them. At least one. |
| `mode` | `enforce`: a pod whose image has no good signature gets no tasks. `warn`: it runs, and its owner's status says what was found. |
| `attestations` | Predicate types each image must also carry, signed by one of the keys (`cosign attest --key`): `spdx`, `cyclonedx`, `slsaprovenance`, `slsaprovenance1`, `vuln`, or an `https://` URI. |

## What happens to a workload

The leader checks each image a policy covers as it resolves the pod, against the exact digest that will run:

- **A good signature** is recorded with the Service's resolved images (`status.images.verified`). Scaling, restarts and replacements reuse it.
- **Under `enforce`**, an image unsigned, badly signed, or whose signatures cannot be read (the registry down) holds the pod with no tasks. The Service's status says which image and why. An update waits with its old tasks still running. The check is tried again every 30 s, so a signature added later is found.
- **Under `warn`**, the pod runs, and the status says what was found.

A signature names the repository it was made for: an image copied to a mirror under another name fails the check.

The [Images](/docs/storage/images) page's registry search shows `verified signature` or `unsigned / no matching ImagePolicy` for an image it inspects.

## Tasks

### How to add a policy

1. Make a key pair with `cosign generate-key-pair`, and sign your images with `cosign sign --key cosign.key IMAGE@DIGEST`.
2. Open [Apply YAML](/apply) and write the policy with the public key, `cosign.pub`.
3. Apply it. Start with `mode: warn` to see what would be held, then change it to `enforce`.

### How to change or remove a policy

- To change it, open its page, select **Edit YAML**, change it and apply.
- To remove it, select **Delete** on its page and confirm. Images it covered then run without the check.

## Permissions

Only the cluster admin may list, read, create, change or delete ImagePolicies. A user may not read them (`they are cluster-scoped`), but sees on their Service why an image is held.

## Troubleshooting

- **`"PATTERN" does not start with a registry (a host such as ghcr.io or registry.lab:5000)`.** Begin the pattern with the registry host.
- **bad segment ...** The message goes on: a repository's lowercase name, `*` or `**`; no tag or digest. Remove the tag or digest, and use lowercase.
- **`a policy names at least one pattern`** or **`a policy names at least one key`.** `images` and `keys` may not be empty.
- **`not a PEM public key (-----BEGIN PUBLIC KEY-----)`.** Paste the public key, not the private one.
- **`spdx, cyclonedx, slsaprovenance, slsaprovenance1, vuln or an https:// URI`.** An attestation type was not one of these.
- **A Service has no tasks after a policy was added.** Its image has no good signature by the policy's keys. Read the Service's status, sign the image, or set the policy to `warn` while you do.
