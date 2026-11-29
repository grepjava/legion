---
title: Builder
summary: Build a jail or VM image on a builder node from Git or a Containerfile, push it, sign it, roll it out, or launch a bhyve VM Service.
pages: /build
order: 60
related: storage/builds, storage/images, apps/services, config/secrets, config/image-policies
---
The Builder is a four-step wizard. It makes a `Build` object: an image built with `legion local` on a builder node, pushed to a registry, optionally signed, and, if you choose a Service, rolled out to it pinned to the digest pushed. A Build runs once; building again is another Build. The wizard can also launch a bhyve VM Service from a VM image that is there.

Builds run only on nodes the operator labels `legion.builder`. See [Builds](/docs/storage/builds) for the list of builds.

## Opening it

- In the side bar, choose **Create** > **Builder**. The address is `/build`. The heading is **Builder Wizard**.
- On a Service's page, choose **Build a new image**. The wizard opens for that Service (`/build?namespace=<ns>&service=<name>`), with the heading **Build a new image for {service}**. The push destination starts as the Service's image repository, and the image is rolled out to the Service once pushed.

## What it shows

The steps are buttons at the top. You can go back to any step; a later step opens only once the earlier ones are filled in.

### Step 1: Workload type

| Choice | What it is |
|---|---|
| **FreeBSD Jail Image** | Build an OCI jail image from Git source or a Containerfile, push it, and optionally roll out a Service. |
| **bhyve Virtual Machine** | Build a VM OCI image (`/disk.img`), or deploy a bhyve VM Service from one. |

### Step 2: Source

For a VM, first choose **Build VM OCI image** or **Deploy existing VM image**. Opened for a Service (its **Build a new image** button), the wizard only builds: it makes that Service a new image, and offers no deploy of another.

To build, choose the source type:

| Source | Fields |
|---|---|
| **Build from source (Git)** | **Git repository URL** (required), **Branch or tag** (empty: the default branch), **Subdirectory** (empty: the repository root). It is built from the Containerfile in that directory, which holds what it COPYs. |
| **Containerfile** | A Containerfile written in the box. It is built with nothing beside it. **Templates:** fill the box with a start: **Minimal runtime**, **FreeBSD pkg** (nginx from packages) and **Rust multi-stage** for a jail, **VM disk.img** for a VM. Drop a file on the box to read it in. |

To deploy a VM image, give the **Service name** and the **VM OCI image** (containing `/disk.img`). The page shows the CLI command that packages a local disk or root directory into such an image:

```
legion build vm -t localhost/myvm:1 --rootfs ./guest-root --size 512m
```

### Step 3: Destination & signing

For a build:

| Field | What it is |
|---|---|
| **Namespace** | Where the Build is made. Not shown when the wizard was opened for a Service. |
| **Push to** | Where to push, `registry/repository:tag`. Required. |
| **The registry's login** | A Secret of the namespace with the registry's login (a Docker config, or a GHCR token). **none** for a registry that needs none. |
| **Signing key** | A Secret of the namespace with a P-256 private key. The image is signed with it (cosign), with SLSA provenance and an SPDX SBOM attested, as an [image policy](/docs/config/image-policies) can require. **none** to leave it unsigned. |
| **Roll out to Service** | A Service of the namespace to run the image once pushed, or **none (build and push only)**. Not shown when the wizard was opened for a Service. |
| **Container** | Which of the Service's containers runs the image, when it has more than one. |

For a VM Service: **Namespace**, **vCPUs** (1 to 64), **Memory** (such as `512Mi`) and **Boot loader**: **FreeBSD loader (bhyveload)** or **UEFI (cloud-init)**. FreeBSD's cloud-init disk images need UEFI; the **VM disk.img** template chooses it.

### Step 4: Review & launch

A summary of the choices: **Workload**, **Namespace**, and **Source**, **Push to** and **Rollout Service** for a build, or **Service**, **Image** and **Resources** for a VM. Then **Start Build** or **Deploy VM**.

## Tasks

### How to build an image from Git

1. Open **Create** > **Builder**.
2. Choose **FreeBSD Jail Image** and **Next: Source**.
3. Choose **Build from source (Git)**. Type the **Git repository URL**, and the branch and subdirectory if needed.
4. Choose **Next**.
5. Choose the **Namespace**. Type **Push to**, for example `ghcr.io/owner/app:1`. Choose **The registry's login** and, to sign it, a **Signing key**.
6. To run it at once, choose a Service in **Roll out to Service**.
7. Choose **Next: Review**, check the summary, and choose **Start Build**.

The console makes the Build, named after the Service (or `build`) and a time stamp, and opens its page on the **Log** tab.

### How to build from a Containerfile

1. On step 2, choose **Containerfile**.
2. Write it, or choose a template and change it.
3. Continue as for Git.

An inline Containerfile has no build context. If it COPYs or ADDs files from beside it, the page says so and will not go on: fetch them in a `RUN`, copy them from an earlier stage (`COPY --from=`), or build from a Git repository that holds them. `ADD` of an `http://`, `https://` or `git://` URL and heredocs are allowed.

### How to build a new image for a Service

1. On the Service's page, choose **Build a new image**.
2. Choose the source and fill in step 3. **Push to** starts with the Service's image repository; add the tag.
3. Choose **Start Build**.

Once the image is pushed, the Service's container runs it, pinned to the digest pushed. Follow the update on the Service's **Rollout** tab.

### How to build a VM image

1. On step 1, choose **bhyve Virtual Machine**. The Containerfile box gets the **VM disk.img** template: it fetches FreeBSD's cloud-init disk image, checks its SHA-256, and copies it to `/disk.img` in an image labelled `legion.vm.image=true`.
2. On step 2, keep **Build VM OCI image** and the source.
3. Fill in step 3 and choose **Start Build**.

### How to launch a VM Service

1. On step 1, choose **bhyve Virtual Machine**.
2. On step 2, choose **Deploy existing VM image**. Type the **Service name** and the **VM OCI image**.
3. On step 3, choose the **Namespace**, **vCPUs**, **Memory** and **Boot loader**.
4. Choose **Deploy VM**.

The console applies a Service of one replica with one container named `vm`, and opens the Service's page.

### How to follow a build

The Build's page opens on its **Log** tab after **Start Build**. The log is followed while the build runs.

| Line over the log | Meaning |
|---|---|
| `Waiting for a builder node.` | The Build is `Pending`: no builder node has taken it yet. |
| `following` | The build is running; new output shows as it comes. |
| `The build succeeded.` | It ended and the image was pushed. |
| `The build failed: {message}` | It ended with an error. |

Once a build has ended, the end of its log (the last 32 KiB) is kept in its status. To keep the log open while you go to other pages, choose **Keep build log open**.

## Permissions

To start a build or deploy a VM, you need the `edit` or `admin` role in the namespace, or to be the cluster admin. Without it, **Start Build** and **Deploy VM** are disabled and the reason shows beside them. The Secrets lists show the Secrets of the namespace chosen; you need to be able to list them.

## Troubleshooting

| What you see | What it means |
|---|---|
| **Next** disabled on step 2 | A required field is empty, or the Containerfile COPYs from a build context it does not have. |
| `Choose a namespace` beside the launch button | No namespace is chosen. Go back to step 3. |
| `Waiting for a builder node.` for long | No node is labelled `legion.builder`, or none is ready. Ask the operator to label one. |
| The build fails on push | **Push to** names a repository the login cannot write, or no login was chosen for a registry that needs one. |
| The Secrets lists are empty | The namespace has no Secrets, or you may not list them. Make one on [Secrets](/docs/config/secrets). |
| The VM does not get an address | A cloud-init disk needs **UEFI (cloud-init)**, which gives the guest its address. |
