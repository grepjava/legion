//! Mark-and-sweep garbage collection for Legion's built-in cluster OCI registry
//! (DESIGN.md §6.10).
//!
//! Marks:
//! 1. Every manifest referenced by a live tag in every repository.
//! 2. Every `local://<repo>@sha256:<hex>` digest referenced by any `Service`,
//!    `Job`, `CronJob`, or non-terminal `Task` in the cluster store (including
//!    `status.images.resolved` and `status.update.previousImages` for rollback).
//! 3. Transitive closure: OCI index child manifests, config & layer blobs, and
//!    OCI 1.1 referrer manifests whose `subject.digest` is marked.
//!
//! Sweeps unmarked manifests and blobs older than the grace window so
//! concurrent in-flight pushes are never pruned.

use std::collections::{BTreeSet, VecDeque};
use std::time::Duration;

use legion_api::job::{CronJobSpec, JobSpec, JobStatus};
use legion_api::registry::RegistryGcReport;
use legion_api::service::{ServiceSpec, ServiceStatus};
use legion_api::task::TaskSpec;
use legion_api::{Kind, Object};
use legion_store::Store;

use super::storage::{Storage, now_ms};

/// Default grace period before sweeping an unreferenced manifest or blob (15m).
pub(crate) const DEFAULT_GRACE: Duration = Duration::from_secs(15 * 60);

/// Default age after which abandoned upload staging files are removed (2h).
const UPLOAD_STALE: Duration = Duration::from_secs(2 * 3600);

/// Runs a full mark-and-sweep garbage collection pass.
pub(crate) async fn run_gc(
    storage: &Storage,
    store: &Store,
    dry_run: bool,
    grace: Duration,
) -> Result<RegistryGcReport, String> {
    let now = now_ms();
    let grace_ms = grace.as_millis() as u64;

    let mut marked_manifests: BTreeSet<(String, String)> = BTreeSet::new();
    let mut marked_blobs: BTreeSet<String> = BTreeSet::new();
    let mut queue: VecDeque<(String, String)> = VecDeque::new();

    // 1. Mark all manifests referenced by live tags in every repository.
    let repos = storage.list_repos().await?;
    for repo in &repos {
        let tags = storage.list_tags(repo).await?;
        for t in tags {
            if marked_manifests.insert((repo.clone(), t.digest.clone())) {
                queue.push_back((repo.clone(), t.digest));
            }
        }
    }

    // 2. Mark all `local://` digests referenced by live cluster objects
    //    (Services, Jobs, CronJobs, non-terminal Tasks, plus rollback images).
    for (repo, digest) in referenced_by_cluster(store)? {
        if marked_manifests.insert((repo.clone(), digest.clone())) {
            queue.push_back((repo, digest));
        }
    }

    // Build an index of OCI 1.1 referrers per repo so any marked manifest
    // also retains its attached referrer manifests (signatures/SBOMs/attestations).
    let mut all_manifests: Vec<(String, super::storage::ManifestMeta)> = Vec::new();
    for repo in &repos {
        for m in storage.list_manifests(repo).await? {
            all_manifests.push((repo.clone(), m));
        }
    }

    // 3. Transitive closure over marked manifests.
    while let Some((repo, digest)) = queue.pop_front() {
        // Also mark any OCI 1.1 referrers in `repo` whose subject is `digest`.
        for (r, m) in &all_manifests {
            if r == &repo
                && m.subject_digest.as_deref() == Some(digest.as_str())
                && marked_manifests.insert((repo.clone(), m.digest.clone()))
            {
                queue.push_back((repo.clone(), m.digest.clone()));
            }
        }

        let Some((_, body)) = storage.get_manifest(&repo, &digest).await? else {
            continue;
        };
        let Ok(doc) = serde_json::from_slice::<serde_json::Value>(&body) else {
            continue;
        };

        // OCI image index / Docker manifest list: child manifests.
        if let Some(children) = doc.get("manifests").and_then(|v| v.as_array()) {
            for child in children {
                if let Some(d) = child.get("digest").and_then(|v| v.as_str())
                    && marked_manifests.insert((repo.clone(), d.to_owned()))
                {
                    queue.push_back((repo.clone(), d.to_owned()));
                }
            }
        }
        // Single image manifest: config + layers blobs.
        if let Some(d) = doc
            .get("config")
            .and_then(|c| c.get("digest"))
            .and_then(|v| v.as_str())
        {
            marked_blobs.insert(d.to_owned());
        }
        if let Some(layers) = doc.get("layers").and_then(|v| v.as_array()) {
            for layer in layers {
                if let Some(d) = layer.get("digest").and_then(|v| v.as_str()) {
                    marked_blobs.insert(d.to_owned());
                }
            }
        }
    }

    // 4. Sweep unmarked manifests past the grace window.
    let mut manifests_removed = 0u64;
    let mut manifests_kept = 0u64;
    let mut bytes_reclaimed = 0u64;

    for (repo, meta) in &all_manifests {
        let key = (repo.clone(), meta.digest.clone());
        if marked_manifests.contains(&key) {
            manifests_kept += 1;
            continue;
        }
        if now.saturating_sub(meta.updated_ms) < grace_ms {
            manifests_kept += 1;
            continue;
        }
        if dry_run || storage.delete_manifest(repo, &meta.digest).await? {
            manifests_removed += 1;
            bytes_reclaimed += meta.size;
        }
    }

    // 5. Sweep unmarked blobs past the grace window.
    let mut blobs_removed = 0u64;
    let mut blobs_kept = 0u64;
    for blob in storage.list_blobs().await? {
        if marked_blobs.contains(&blob.digest) {
            blobs_kept += 1;
            continue;
        }
        if now.saturating_sub(blob.modified_ms) < grace_ms {
            blobs_kept += 1;
            continue;
        }
        if dry_run || storage.delete_blob(&blob.digest).await? {
            blobs_removed += 1;
            bytes_reclaimed += blob.size;
        }
    }

    // 6. Clean up abandoned upload staging files.
    let upload_age = if grace.is_zero() {
        Duration::ZERO
    } else {
        UPLOAD_STALE
    };
    let (uploads_removed, upload_bytes) =
        storage.cleanup_stale_uploads(upload_age, dry_run).await?;
    bytes_reclaimed += upload_bytes;

    Ok(RegistryGcReport {
        dry_run,
        manifests_removed,
        blobs_removed,
        uploads_removed,
        bytes_reclaimed,
        manifests_kept,
        blobs_kept,
        ran_at_ms: now,
    })
}

/// Scans `Service`, `Job`, `CronJob`, and non-terminal `Task` objects in the
/// store for any `local://<repo>@sha256:<hex>` image references.
fn referenced_by_cluster(store: &Store) -> Result<Vec<(String, String)>, String> {
    let mut out = Vec::new();
    let mut push_ref = |image: &str| {
        if let Ok(parsed) = legion_api::registry::parse_local_ref(image)
            && let Some(d) = parsed.digest
        {
            out.push((parsed.repository.to_owned(), d.to_ascii_lowercase()));
        }
    };

    let list = |kind: Kind| -> Result<Vec<Object>, String> {
        store
            .list(kind, None)
            .map(|l| l.objects)
            .map_err(|e| e.to_string())
    };

    for obj in list(Kind::Service)? {
        if let Ok(spec) = legion_api::parse::<ServiceSpec>(&obj.spec) {
            for c in spec.pod.containers() {
                push_ref(&c.image);
            }
        }
        if let Ok(status) = serde_json::from_value::<ServiceStatus>(obj.status) {
            for pinned in status.images.iter().flat_map(|i| i.resolved.values()) {
                push_ref(pinned);
            }
            if let Some(upd) = status.update {
                for pinned in upd.previous_images.values() {
                    push_ref(pinned);
                }
            }
        }
    }

    for obj in list(Kind::Job)? {
        if let Ok(spec) = legion_api::parse::<JobSpec>(&obj.spec) {
            for c in spec.pod.containers() {
                push_ref(&c.image);
            }
        }
        if let Ok(status) = serde_json::from_value::<JobStatus>(obj.status) {
            for pinned in status.images.iter().flat_map(|i| i.resolved.values()) {
                push_ref(pinned);
            }
        }
    }

    for obj in list(Kind::CronJob)? {
        if let Ok(spec) = legion_api::parse::<CronJobSpec>(&obj.spec) {
            for c in spec.job.pod.containers() {
                push_ref(&c.image);
            }
        }
    }

    for obj in list(Kind::Task)? {
        if let Ok(spec) = legion_api::parse::<TaskSpec>(&obj.spec) {
            for c in spec.pod.containers() {
                push_ref(&c.image);
            }
            for pinned in spec.images.values() {
                push_ref(pinned);
            }
        }
    }

    Ok(out)
}
