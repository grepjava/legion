---
title: Images
summary: Find, inspect, pull, load, scan, push, remove and prune the OCI images your jails and bhyve VMs run.
pages: /images
order: 50
related: storage/builds, storage/disk, create/deploy, create/builder, config/image-policies, config/secrets
---
The **Images** page works with the OCI images that Legion's jails and bhyve VMs run. It has four tabs:

- **Cluster Node Images**: the images each node holds. Pull them ahead, load them from a `.tar`, download, scan, push, remove or prune them.
- **Cluster Registry**: the built-in cluster OCI registry (`local://<namespace>/<name>:<tag>`), its endpoint, backend, stored repositories and tags, short-lived CLI/Docker login tokens, and mark-and-sweep garbage collection.
- **Search & OCI Inspector**: search the FreeBSD catalog, Docker Hub and ghcr.io, and inspect any image's manifest, platforms, tags and signatures.
- **Package & Push**: build an image from a Containerfile or a Git repository and push it to the built-in cluster registry (`local://...`), ghcr.io, or any OCI registry.

Legion runs FreeBSD images natively. Linux images run in a jail through FreeBSD's Linux ABI, only on nodes started with `--linux`, and not every Linux image works there.

## Opening it

- In the side bar, choose **Storage and images**, then **Images**.
- Press `g` then `i`.
- Open the command palette and type `Images`.

The tab you open is kept in the address (`?tab=nodes`, `?tab=registry`, `?tab=search`, `?tab=package`), so a link or a reload keeps it. Cluster admins start on **Cluster Node Images**. Other users start on **Search & OCI Inspector**, and do not see the first tab.

The page works in one namespace: the one chosen in the side bar, or the first you have. Registry login Secrets, Builds and pushes use that namespace.

## What it shows

### Cluster Node Images

Two forms are at the top:

- **Pre-pull image to cluster**: an image reference, a target node (**All ready nodes** by default), a registry login Secret (**Public (no login)** by default), and **Pull**.
- **Load OCI / Docker .tar archive**: a file field (you can drop the file on it), the node, an optional tag override, and **Upload .tar**.

Below them, **Cached node images (n)** lists the images the nodes hold. Above the table:

- A search box that matches the reference, the node and the digest.
- **Jails & VMs**, **Jails** and **bhyve VMs** filter by workload.
- A node list (**All nodes** by default) reads only one node's images.
- **Refresh** reads the list again.
- **Prune unused** prunes layers on the chosen node, or on all ready nodes.

| Column | What it shows |
|---|---|
| **Reference** | The image's name and tag. A **bhyve VM** tag marks a VM image. |
| **Node** | The node that holds this copy. |
| **Platform** | The OS and architecture, for example `freebsd/amd64`. |
| **Layers** | How many layers it has. |
| **Used by** | The objects that run it, one per line, or **nothing**. |
| **Digest** | The start of the manifest digest. Hover for all of it. |
| **Actions** | **Details**, **Deploy**, and a menu with **Scan**, **Download .tar**, **Push to GHCR** and **Remove**. |

The list is read when the tab opens and when you choose **Refresh**. It does not update on its own.

### Image details

**Details** opens **Image details**, read from the node's copy:

| Field | What it shows |
|---|---|
| **Runs on** | OS and architecture. |
| **Created** | When it was built. |
| **Size** | Its compressed size. |
| **Used by** | Links to the Services, Jobs and CronJobs that name it, or "nothing you can see". |
| **Entrypoint**, **Command**, **User**, **Directory**, **Ports**, **Environment**, **Labels** | How it runs, from its config. |
| **Attestations** | Each attestation's type and package count, and whether it is signed. "signed by key" means an image policy verified it. "not verified: …" says why it failed. "unverified: no image policy covers it" means no [image policy](/docs/config/image-policies) names the image. |

Below the fields, an attestation with packages opens as **SBOM: n packages**, a table of each **Package** and **Version**. **History** lists how the image was built: each **Step**, the size of its **Layer** (or "none") and when it was **Created**.

### Vulnerabilities

**Scan** opens **Vulnerabilities**. It checks the image's FreeBSD packages against FreeBSD's VuXML, as `pkg audit` does. It shows **n vulnerable** or **no known vulnerability**, and how many packages it checked. For each vulnerable package, it lists the issues with a link, their CVEs and the affected versions. **Every package (n)** opens the full list.

### Cluster Registry

When a manager runs with `--registry-listen`, Legion serves a built-in HTTPS OCI Distribution v2 registry authenticated automatically with the cluster CA and namespace RBAC:

- **Endpoint**, **Backend** (`fs:...` or `s3:...`), **Repositories**, **Blobs**, **Storage**, and **Last GC**.
- **Mint CLI / Docker token** issues a short-lived token and a `docker login` command for external pushes/pulls.
- **GC dry-run** and **Run GC** (cluster admins only) sweep unreferenced manifests and blobs past the grace window while preserving live tags, active Service digests, and OCI 1.1 referrers.
- **Stored images (n)** lists each repository and tag you may read, with **Copy** (`local://<namespace>/<name>:<tag>`), **Deploy**, and **Delete**.

### Search & OCI Inspector

The left card, **Search FreeBSD catalog, Docker Hub & ghcr.io**, has a search field, a **GHCR login Secret** list and **Search**. The first visit searches with nothing typed, which lists popular images. **All sources**, **FreeBSD catalog**, **ghcr.io** and **Docker Hub** filter the results.

Each result shows its name, its source (**catalog**, **ghcr.io** or **Docker Hub**), and what it runs as:

| Tag | Meaning |
|---|---|
| **FreeBSD jail** | A FreeBSD image. |
| **Linux: --linux nodes** | A Linux image. It runs only on nodes started with `--linux`. |
| **likely Linux** | A Docker Hub image whose OS the search does not know. Most are Linux. |
| **OS not known** | The search does not know. **Inspect OCI** tells. |

**official** and a star count appear where the source gives them. Each result has its suggested tag, **Inspect OCI**, **Pre-pull** (cluster admins only) and **Deploy**.

When a search finds no FreeBSD image, a box offers **Build from FreeBSD packages**, and a link **Find the package’s name on FreshPorts**.

The right card, **OCI / GHCR Image Inspector**, takes any reference and a registry login Secret (**Public** by default). **Inspect** shows:

- **Image** and **Digest**.
- **Cosign policy**: **verified signature**, or **unsigned / no matching ImagePolicy**.
- **Workload**: **bhyve VM**, **FreeBSD Jail**, **Linux image**, or **Not runnable** with the OS it was built for.
- **Platforms**: each OS and architecture, or "single-manifest image".
- The image details described above.
- **Deploy this image**.
- **Available tags (n)**: up to 60 tags. Choose one to inspect it.

### Package & Push to GHCR

The left card, **Package jail image & push to GHCR**, makes a Build:

- **Containerfile** or **Git repository**.
- For a Containerfile, three starters: **FreeBSD minimal**, **FreeBSD nginx pkg** and **App daemon**, and a text box. You can drop a file on it.
- For Git, **Git URL**, **Branch or tag** and **Subdirectory**.
- **Push destination (GHCR or OCI registry)**, such as `ghcr.io/your-org/jail-service:v1`.
- **Registry credentials Secret**, with **New GHCR Secret…**.
- **Auto-rollout Service after push**: a Service whose container then runs the image, or **Do not roll out a Service (package & push only)**.
- **Build & Push Image**.

The right card, **Recent Build runs in shop**, lists the namespace's Builds, 15 to a page: **Build** (linked to its log), **Target image**, **Phase**, and **Keep log open**. See [Builds](/docs/storage/builds).

The forms keep what you typed while you switch tabs.

## Tasks

### How to pull an image to the nodes ahead of time

1. On **Cluster Node Images**, type the reference in **Pre-pull image to cluster**, for example `ghcr.io/freebsd/freebsd-runtime:15.1`.
2. Choose a node, or leave **All ready nodes**.
3. For a private registry, choose its login Secret.
4. Choose **Pull**. The page says "Pulled image (digest)".

From a search result, **Pre-pull** pulls it onto every ready node.

### How to load an image from a .tar archive

1. Under **Load OCI / Docker .tar archive**, choose the file or drop it.
2. Choose the node.
3. Optionally type a tag override, the name to load it under.
4. Choose **Upload .tar**.

Load it on every node that may run it. Name such images `localhost/...`, or give their containers `pullPolicy: never`, so that Legion never asks a registry for them.

### How to download an image as a .tar

In the row's menu, choose **Download .tar**. The browser saves the node's copy as an archive.

### How to deploy an image

Choose **Deploy** on a row or a search result, or **Deploy this image** in the inspector. The [Deploy](/docs/create/deploy) page opens with the image filled in.

### How to scan an image for vulnerabilities

In the row's menu, choose **Scan**. The dialog says "Auditing its packages…" until the scan ends.

### How to push a cached image to a registry

1. In the row's menu, choose **Push to GHCR**.
2. In **Push cached image to GHCR / Registry**, check the **Destination reference**. It defaults to `ghcr.io/owner/<name:tag>`.
3. Choose the **Registry Secret in shop**, or make one with **New GHCR Secret…**.
4. Choose **Push**. The page says "Pushed target (digest)".

### How to save a registry login

1. Choose **Add GHCR / Registry Login** at the top of the page, or **New GHCR Secret…** in a form.
2. Type the **Secret name** (`ghcr-cred` by default), the **Registry server** (`ghcr.io` by default), the **Username** and the **Token or password**. For ghcr.io, use a personal access token with `write:packages`.
3. Choose **Save Secret**.

The console saves a Docker config Secret in the page's namespace, and chooses it in every form.

### How to inspect an image in a registry

1. On **Search & OCI Inspector**, type the reference in the inspector, or choose **Inspect OCI** on a search result.
2. For a private image, choose its login Secret.
3. Choose **Inspect**. While it reads, the card says "Querying registry manifest & tags…".

### How to build an image from FreeBSD packages

1. Search for the software, for example `redis`.
2. If no FreeBSD image is found, choose **Build from FreeBSD packages**.
3. The **Package & Push to GHCR** tab opens with a Containerfile that installs the package of that name. Check the package's name, for example on FreshPorts.
4. Set the push destination and Secret, and choose **Build & Push Image**.

### How to build and push an image

1. On **Package & Push to GHCR**, choose **Containerfile** or **Git repository**, and fill it in.
2. Set the **Push destination** and the **Registry credentials Secret**.
3. Optionally choose a Service in **Auto-rollout Service after push**.
4. Choose **Build & Push Image**. The page says "Started Build namespace/name → image", and the build's log opens in the workbench.

For a fuller form, use the [Builder](/docs/create/builder).

### How to remove an image from a node

1. In the row's menu, choose **Remove**.
2. Confirm "Remove cached image image from n1?".

### How to prune unused layers

1. Optionally choose a node in the node list.
2. Choose **Prune unused**.
3. Confirm "Prune unreferenced image layers on n1?" (or "on all ready nodes").
4. The page says how many layers it removed: `Removed {n} layers no image uses`. Images themselves are removed only with **Remove**.

Prune removes layers no image uses. Nodes also prune on their own: an image that no container has used for an hour is removed, but only if a registry serves it. Images named `localhost/...` are kept, because no registry could give them back.

## Permissions

| Action | Needs |
|---|---|
| See **Cluster Node Images**, pull, load, push, remove, prune, **Pre-pull** | Cluster admin. |
| Search and inspect | Any signed-in user. A login Secret must be in a namespace you may read. |
| Save a registry login, build and push | The `edit` or `admin` role in the page's namespace, or cluster admin. |

## Troubleshooting

**"No cached images reported on the selected nodes."** No ready node reported images, or none matches the workload filter. Choose **Jails & VMs** and **All nodes**, then **Refresh**.

**"No FreeBSD package database in this image: nothing to audit."** The image has no `pkg` database, so the scan has nothing to check.

**Inspect shows Not runnable.** The image is built for another OS. Legion runs FreeBSD images, and Linux ones on `--linux` nodes.

**A pull fails with an authentication error.** Choose the registry login Secret. The Secret must be in the page's namespace.

**"No Builds in this namespace yet. Label at least one FreeBSD node with legion.builder=true to execute jailer image builds."** No Build exists yet. Builds run only on nodes labelled `legion.builder=true`. A Build waits as `Pending` until one is free.
