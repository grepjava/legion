//! Storage backends for Legion's built-in cluster OCI registry (DESIGN.md §6.10):
//!
//! - [`FsStorage`]: local or ZFS directory storage with content-addressed blobs,
//!   repository-scoped manifests/tags, and atomic staging writes.
//! - [`S3Storage`]: stateless S3-compatible backend reusing a cluster
//!   `BackupTarget` (`spec.s3`) with AWS Signature Version 4 for multi-manager HA.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use legion_api::backup::{BackupTargetSpec, S3Target};
use legion_api::data::DataSpec;
use legion_api::{CLUSTER_SCOPE, Kind, ObjectKey};
use legion_store::Store;
use ring::{digest, hmac};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
const S3_RETRIES: u32 = 3;
const S3_MULTIPART_THRESHOLD: u64 = 16 << 20;
const S3_PART_SIZE: usize = 8 << 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BlobInfo {
    pub digest: String,
    pub size: u64,
    pub modified_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ManifestMeta {
    pub digest: String,
    pub media_type: String,
    pub size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_type: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub annotations: BTreeMap<String, String>,
    pub updated_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TagMeta {
    pub tag: String,
    pub digest: String,
    pub media_type: String,
    pub size: u64,
    pub updated_ms: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct StorageStats {
    pub repositories: u64,
    pub tags: u64,
    pub manifests: u64,
    pub blobs: u64,
    pub bytes: u64,
}

#[derive(Clone)]
pub(crate) enum Storage {
    Fs(FsStorage),
    S3(S3Storage),
}

impl Storage {
    pub(crate) fn fs(root: PathBuf) -> Result<Self, String> {
        Ok(Self::Fs(FsStorage::open(root)?))
    }

    pub(crate) fn s3(
        target_name: String,
        s3_prefix: String,
        uploads_dir: PathBuf,
        store: Store,
    ) -> Result<Self, String> {
        Ok(Self::S3(S3Storage::new(
            target_name,
            s3_prefix,
            uploads_dir,
            store,
        )?))
    }

    pub(crate) fn backend_label(&self) -> String {
        match self {
            Self::Fs(_) => "local".to_owned(),
            Self::S3(s) => format!("s3:{}", s.target_name),
        }
    }

    fn uploads_dir(&self) -> &Path {
        match self {
            Self::Fs(f) => &f.uploads_dir,
            Self::S3(s) => &s.uploads_dir,
        }
    }

    /// Creates a new upload staging file bound to `repo` and returns its UUID.
    pub(crate) async fn create_upload(&self, repo: &str) -> Result<String, String> {
        let dir = self.uploads_dir();
        tokio::fs::create_dir_all(dir)
            .await
            .map_err(|e| format!("creating uploads dir: {e}"))?;
        let uuid = legion_pki::random_secret();
        let data_path = dir.join(&uuid);
        let meta_path = dir.join(format!("{uuid}.repo"));
        tokio::fs::File::create(&data_path)
            .await
            .map_err(|e| format!("creating upload {uuid}: {e}"))?;
        tokio::fs::write(&meta_path, repo.as_bytes())
            .await
            .map_err(|e| format!("writing upload meta {uuid}: {e}"))?;
        Ok(uuid)
    }

    /// Validates that `uuid` belongs to `repo` and returns `(data_path, current_size)`.
    pub(crate) async fn upload_info(
        &self,
        repo: &str,
        uuid: &str,
    ) -> Result<Option<(PathBuf, u64)>, String> {
        if !valid_uuid(uuid) {
            return Ok(None);
        }
        let dir = self.uploads_dir();
        let meta_path = dir.join(format!("{uuid}.repo"));
        let Ok(owner) = tokio::fs::read_to_string(&meta_path).await else {
            return Ok(None);
        };
        if owner.trim() != repo {
            return Ok(None);
        }
        let data_path = dir.join(uuid);
        let Ok(meta) = tokio::fs::metadata(&data_path).await else {
            return Ok(None);
        };
        Ok(Some((data_path, meta.len())))
    }

    /// Appends `chunk` to upload `uuid` (optionally verifying `expected_start` offset).
    pub(crate) async fn append_upload(
        &self,
        repo: &str,
        uuid: &str,
        chunk: &[u8],
        expected_start: Option<u64>,
    ) -> Result<Option<u64>, String> {
        let Some((path, len)) = self.upload_info(repo, uuid).await? else {
            return Ok(None);
        };
        if let Some(start) = expected_start
            && start != len
        {
            return Err(format!("RANGE_INVALID: expected offset {len}, got {start}"));
        }
        let mut f = tokio::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .await
            .map_err(|e| format!("opening upload {uuid}: {e}"))?;
        f.write_all(chunk)
            .await
            .map_err(|e| format!("writing upload {uuid}: {e}"))?;
        f.flush()
            .await
            .map_err(|e| format!("flushing upload {uuid}: {e}"))?;
        Ok(Some(len + chunk.len() as u64))
    }

    /// Commits upload `uuid`, verifying its SHA-256 digest matches `expected_digest`.
    pub(crate) async fn commit_upload(
        &self,
        repo: &str,
        uuid: &str,
        expected_digest: &str,
    ) -> Result<u64, String> {
        if !valid_sha256(expected_digest) {
            return Err("DIGEST_INVALID: expected sha256:<64 hex>".to_owned());
        }
        let Some((path, _)) = self.upload_info(repo, uuid).await? else {
            return Err("BLOB_UPLOAD_UNKNOWN: upload not found".to_owned());
        };
        let (got, size) = hash_file(&path).await?;
        if got != expected_digest {
            return Err(format!(
                "DIGEST_INVALID: got {got}, expected {expected_digest}"
            ));
        }
        self.put_blob_from_file(expected_digest, &path, size)
            .await?;
        let _ = self.abort_upload(repo, uuid).await;
        Ok(size)
    }

    /// Removes upload staging files for `uuid`.
    pub(crate) async fn abort_upload(&self, repo: &str, uuid: &str) -> Result<bool, String> {
        let Some((data_path, _)) = self.upload_info(repo, uuid).await? else {
            return Ok(false);
        };
        let meta_path = self.uploads_dir().join(format!("{uuid}.repo"));
        let _ = tokio::fs::remove_file(&data_path).await;
        let _ = tokio::fs::remove_file(&meta_path).await;
        Ok(true)
    }

    /// Removes stale upload staging files older than `max_age`.
    pub(crate) async fn cleanup_stale_uploads(
        &self,
        max_age: Duration,
        dry_run: bool,
    ) -> Result<(u64, u64), String> {
        let dir = self.uploads_dir();
        let Ok(mut rd) = tokio::fs::read_dir(dir).await else {
            return Ok((0, 0));
        };
        let now = now_ms();
        let max_ms = max_age.as_millis() as u64;
        let mut removed = 0u64;
        let mut bytes = 0u64;
        while let Ok(Some(ent)) = rd.next_entry().await {
            let name = ent.file_name().to_string_lossy().into_owned();
            if name.ends_with(".repo") || !valid_uuid(&name) {
                continue;
            }
            let Ok(meta) = ent.metadata().await else {
                continue;
            };
            let mtime = modified_ms(&meta);
            if now.saturating_sub(mtime) >= max_ms {
                removed += 1;
                bytes += meta.len();
                if !dry_run {
                    let _ = tokio::fs::remove_file(ent.path()).await;
                    let _ = tokio::fs::remove_file(dir.join(format!("{name}.repo"))).await;
                }
            }
        }
        Ok((removed, bytes))
    }

    pub(crate) async fn head_blob(&self, digest: &str) -> Result<Option<BlobInfo>, String> {
        if !valid_sha256(digest) {
            return Ok(None);
        }
        match self {
            Self::Fs(f) => f.head_blob(digest).await,
            Self::S3(s) => s.head_blob(digest).await,
        }
    }

    pub(crate) async fn get_blob(
        &self,
        digest: &str,
        range: Option<(u64, Option<u64>)>,
    ) -> Result<Option<(Vec<u8>, u64)>, String> {
        if !valid_sha256(digest) {
            return Ok(None);
        }
        match self {
            Self::Fs(f) => f.get_blob(digest, range).await,
            Self::S3(s) => s.get_blob(digest, range).await,
        }
    }

    #[cfg(test)]
    pub(crate) async fn put_blob_bytes(&self, digest: &str, bytes: &[u8]) -> Result<(), String> {
        if !valid_sha256(digest) {
            return Err("DIGEST_INVALID: expected sha256:<64 hex>".to_owned());
        }
        let got = format!("sha256:{:x}", Sha256::digest(bytes));
        if got != digest {
            return Err(format!("DIGEST_INVALID: got {got}, expected {digest}"));
        }
        match self {
            Self::Fs(f) => f.put_blob_bytes(digest, bytes).await,
            Self::S3(s) => s.put_blob_bytes(digest, bytes).await,
        }
    }

    pub(crate) async fn put_blob_from_file(
        &self,
        digest: &str,
        path: &Path,
        size: u64,
    ) -> Result<(), String> {
        match self {
            Self::Fs(f) => f.put_blob_from_file(digest, path).await,
            Self::S3(s) => s.put_blob_from_file(digest, path, size).await,
        }
    }

    pub(crate) async fn delete_blob(&self, digest: &str) -> Result<bool, String> {
        if !valid_sha256(digest) {
            return Ok(false);
        }
        match self {
            Self::Fs(f) => f.delete_blob(digest).await,
            Self::S3(s) => s.delete_blob(digest).await,
        }
    }

    pub(crate) async fn list_blobs(&self) -> Result<Vec<BlobInfo>, String> {
        match self {
            Self::Fs(f) => f.list_blobs().await,
            Self::S3(s) => s.list_blobs().await,
        }
    }

    pub(crate) async fn put_manifest(
        &self,
        repo: &str,
        reference: &str,
        media_type: &str,
        body: &[u8],
    ) -> Result<ManifestMeta, String> {
        let digest = format!("sha256:{:x}", Sha256::digest(body));
        if reference.starts_with("sha256:") && reference != digest {
            return Err(format!(
                "DIGEST_INVALID: manifest digest {digest} does not match {reference}"
            ));
        }
        let (subject_digest, artifact_type, annotations) = parse_manifest_referrer_info(body);
        let now = now_ms();
        let meta = ManifestMeta {
            digest: digest.clone(),
            media_type: media_type.to_owned(),
            size: body.len() as u64,
            subject_digest,
            artifact_type,
            annotations,
            updated_ms: now,
        };
        let tag = if reference.starts_with("sha256:") {
            None
        } else {
            Some(TagMeta {
                tag: reference.to_owned(),
                digest: digest.clone(),
                media_type: media_type.to_owned(),
                size: body.len() as u64,
                updated_ms: now,
            })
        };
        match self {
            Self::Fs(f) => f.put_manifest(repo, &meta, body, tag.as_ref()).await?,
            Self::S3(s) => s.put_manifest(repo, &meta, body, tag.as_ref()).await?,
        }
        Ok(meta)
    }

    pub(crate) async fn get_manifest(
        &self,
        repo: &str,
        reference: &str,
    ) -> Result<Option<(ManifestMeta, Vec<u8>)>, String> {
        match self {
            Self::Fs(f) => f.get_manifest(repo, reference).await,
            Self::S3(s) => s.get_manifest(repo, reference).await,
        }
    }

    pub(crate) async fn head_manifest(
        &self,
        repo: &str,
        reference: &str,
    ) -> Result<Option<ManifestMeta>, String> {
        match self {
            Self::Fs(f) => f.head_manifest(repo, reference).await,
            Self::S3(s) => s.head_manifest(repo, reference).await,
        }
    }

    pub(crate) async fn delete_manifest(
        &self,
        repo: &str,
        reference: &str,
    ) -> Result<bool, String> {
        match self {
            Self::Fs(f) => f.delete_manifest(repo, reference).await,
            Self::S3(s) => s.delete_manifest(repo, reference).await,
        }
    }

    pub(crate) async fn list_tags(&self, repo: &str) -> Result<Vec<TagMeta>, String> {
        let mut tags = match self {
            Self::Fs(f) => f.list_tags(repo).await?,
            Self::S3(s) => s.list_tags(repo).await?,
        };
        tags.sort_by(|a, b| a.tag.cmp(&b.tag));
        Ok(tags)
    }

    pub(crate) async fn list_repos(&self) -> Result<Vec<String>, String> {
        let mut repos = match self {
            Self::Fs(f) => f.list_repos().await?,
            Self::S3(s) => s.list_repos().await?,
        };
        repos.sort();
        repos.dedup();
        Ok(repos)
    }

    pub(crate) async fn list_manifests(&self, repo: &str) -> Result<Vec<ManifestMeta>, String> {
        match self {
            Self::Fs(f) => f.list_manifests(repo).await,
            Self::S3(s) => s.list_manifests(repo).await,
        }
    }

    pub(crate) async fn list_referrers(
        &self,
        repo: &str,
        subject_digest: &str,
        artifact_type: Option<&str>,
    ) -> Result<Vec<ManifestMeta>, String> {
        let all = self.list_manifests(repo).await?;
        Ok(all
            .into_iter()
            .filter(|m| m.subject_digest.as_deref() == Some(subject_digest))
            .filter(|m| artifact_type.is_none_or(|t| m.artifact_type.as_deref() == Some(t)))
            .collect())
    }

    pub(crate) async fn stats(&self) -> Result<StorageStats, String> {
        let repos = self.list_repos().await?;
        let mut stats = StorageStats {
            repositories: repos.len() as u64,
            ..Default::default()
        };
        for repo in &repos {
            let tags = self.list_tags(repo).await?;
            let manifests = self.list_manifests(repo).await?;
            stats.tags += tags.len() as u64;
            stats.manifests += manifests.len() as u64;
            stats.bytes += manifests.iter().map(|m| m.size).sum::<u64>();
        }
        let blobs = self.list_blobs().await?;
        stats.blobs = blobs.len() as u64;
        stats.bytes += blobs.iter().map(|b| b.size).sum::<u64>();
        Ok(stats)
    }
}

// ---------------------------------------------------------------------------
// Local / ZFS filesystem backend
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(crate) struct FsStorage {
    blobs_dir: PathBuf,
    repos_dir: PathBuf,
    uploads_dir: PathBuf,
}

impl FsStorage {
    fn open(root: PathBuf) -> Result<Self, String> {
        let blobs_dir = root.join("blobs").join("sha256");
        let repos_dir = root.join("repositories");
        let uploads_dir = root.join("uploads");
        for d in [&root, &blobs_dir, &repos_dir, &uploads_dir] {
            std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
        }
        Ok(Self {
            blobs_dir,
            repos_dir,
            uploads_dir,
        })
    }

    fn blob_path(&self, digest: &str) -> PathBuf {
        let hex = digest.strip_prefix("sha256:").unwrap_or(digest);
        let prefix = &hex[..2.min(hex.len())];
        self.blobs_dir.join(prefix).join(hex)
    }

    fn repo_dir(&self, repo: &str) -> PathBuf {
        let mut p = self.repos_dir.clone();
        for seg in repo.split('/') {
            p.push(seg);
        }
        p
    }

    fn tag_path(&self, repo: &str, tag: &str) -> PathBuf {
        self.repo_dir(repo)
            .join("_tags")
            .join(format!("{tag}.json"))
    }

    fn manifest_meta_path(&self, repo: &str, digest: &str) -> PathBuf {
        let hex = digest.strip_prefix("sha256:").unwrap_or(digest);
        self.repo_dir(repo)
            .join("_manifests")
            .join(format!("{hex}.json"))
    }

    fn manifest_body_path(&self, repo: &str, digest: &str) -> PathBuf {
        let hex = digest.strip_prefix("sha256:").unwrap_or(digest);
        self.repo_dir(repo)
            .join("_manifests")
            .join(format!("{hex}.body"))
    }

    async fn head_blob(&self, digest: &str) -> Result<Option<BlobInfo>, String> {
        let path = self.blob_path(digest);
        match tokio::fs::metadata(&path).await {
            Ok(meta) => Ok(Some(BlobInfo {
                digest: digest.to_owned(),
                size: meta.len(),
                modified_ms: modified_ms(&meta),
            })),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("stat blob {digest}: {e}")),
        }
    }

    async fn get_blob(
        &self,
        digest: &str,
        range: Option<(u64, Option<u64>)>,
    ) -> Result<Option<(Vec<u8>, u64)>, String> {
        let path = self.blob_path(digest);
        let mut file = match tokio::fs::File::open(&path).await {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("open blob {digest}: {e}")),
        };
        let total = file
            .metadata()
            .await
            .map_err(|e| format!("metadata blob {digest}: {e}"))?
            .len();
        if let Some((start, end_opt)) = range {
            if start >= total && total > 0 {
                return Err("RANGE_INVALID: start past end of blob".to_owned());
            }
            let end = end_opt
                .unwrap_or(total.saturating_sub(1))
                .min(total.saturating_sub(1));
            if end < start {
                return Err("RANGE_INVALID: end before start".to_owned());
            }
            let len = if total == 0 {
                0
            } else {
                (end - start + 1) as usize
            };
            file.seek(std::io::SeekFrom::Start(start))
                .await
                .map_err(|e| format!("seek blob {digest}: {e}"))?;
            let mut buf = vec![0u8; len];
            if len > 0 {
                file.read_exact(&mut buf)
                    .await
                    .map_err(|e| format!("read blob {digest}: {e}"))?;
            }
            Ok(Some((buf, total)))
        } else {
            let mut buf = Vec::with_capacity(total as usize);
            file.read_to_end(&mut buf)
                .await
                .map_err(|e| format!("read blob {digest}: {e}"))?;
            Ok(Some((buf, total)))
        }
    }

    #[cfg(test)]
    async fn put_blob_bytes(&self, digest: &str, bytes: &[u8]) -> Result<(), String> {
        let dest = self.blob_path(digest);
        if let Some(parent) = dest.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|e| format!("creating blob dir: {e}"))?;
        }
        atomic_write(&dest, bytes).await
    }

    async fn put_blob_from_file(&self, digest: &str, src: &Path) -> Result<(), String> {
        let dest = self.blob_path(digest);
        if let Some(parent) = dest.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|e| format!("creating blob dir: {e}"))?;
        }
        if tokio::fs::metadata(&dest).await.is_ok() {
            return Ok(());
        }
        // Try atomic rename first (same filesystem); fall back to copy + rename.
        if tokio::fs::rename(src, &dest).await.is_ok() {
            return Ok(());
        }
        let tmp = dest.with_extension(format!("tmp.{}", legion_pki::random_secret()));
        tokio::fs::copy(src, &tmp)
            .await
            .map_err(|e| format!("copying blob {digest}: {e}"))?;
        tokio::fs::rename(&tmp, &dest)
            .await
            .map_err(|e| format!("committing blob {digest}: {e}"))?;
        Ok(())
    }

    async fn delete_blob(&self, digest: &str) -> Result<bool, String> {
        let path = self.blob_path(digest);
        match tokio::fs::remove_file(&path).await {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(format!("removing blob {digest}: {e}")),
        }
    }

    async fn list_blobs(&self) -> Result<Vec<BlobInfo>, String> {
        let mut out = Vec::new();
        let Ok(mut prefixes) = tokio::fs::read_dir(&self.blobs_dir).await else {
            return Ok(out);
        };
        while let Ok(Some(p)) = prefixes.next_entry().await {
            let Ok(mut files) = tokio::fs::read_dir(p.path()).await else {
                continue;
            };
            while let Ok(Some(f)) = files.next_entry().await {
                let name = f.file_name().to_string_lossy().into_owned();
                if name.len() != 64 || !name.bytes().all(|b| b.is_ascii_hexdigit()) {
                    continue;
                }
                if let Ok(meta) = f.metadata().await {
                    out.push(BlobInfo {
                        digest: format!("sha256:{name}"),
                        size: meta.len(),
                        modified_ms: modified_ms(&meta),
                    });
                }
            }
        }
        Ok(out)
    }

    async fn put_manifest(
        &self,
        repo: &str,
        meta: &ManifestMeta,
        body: &[u8],
        tag: Option<&TagMeta>,
    ) -> Result<(), String> {
        let body_path = self.manifest_body_path(repo, &meta.digest);
        let meta_path = self.manifest_meta_path(repo, &meta.digest);
        if let Some(parent) = body_path.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|e| format!("creating manifests dir: {e}"))?;
        }
        atomic_write(&body_path, body).await?;
        let meta_json = serde_json::to_vec(meta).map_err(|e| e.to_string())?;
        atomic_write(&meta_path, &meta_json).await?;
        if let Some(tag) = tag {
            let tag_path = self.tag_path(repo, &tag.tag);
            if let Some(parent) = tag_path.parent() {
                tokio::fs::create_dir_all(parent)
                    .await
                    .map_err(|e| format!("creating tags dir: {e}"))?;
            }
            let tag_json = serde_json::to_vec(tag).map_err(|e| e.to_string())?;
            atomic_write(&tag_path, &tag_json).await?;
        }
        Ok(())
    }

    async fn resolve_digest(&self, repo: &str, reference: &str) -> Result<Option<String>, String> {
        if reference.starts_with("sha256:") {
            return Ok(valid_sha256(reference).then(|| reference.to_owned()));
        }
        let path = self.tag_path(repo, reference);
        match tokio::fs::read(&path).await {
            Ok(bytes) => {
                let t: TagMeta = serde_json::from_slice(&bytes)
                    .map_err(|e| format!("reading tag {repo}:{reference}: {e}"))?;
                Ok(Some(t.digest))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("reading tag {repo}:{reference}: {e}")),
        }
    }

    async fn head_manifest(
        &self,
        repo: &str,
        reference: &str,
    ) -> Result<Option<ManifestMeta>, String> {
        let Some(digest) = self.resolve_digest(repo, reference).await? else {
            return Ok(None);
        };
        let meta_path = self.manifest_meta_path(repo, &digest);
        match tokio::fs::read(&meta_path).await {
            Ok(bytes) => {
                let meta: ManifestMeta = serde_json::from_slice(&bytes)
                    .map_err(|e| format!("reading manifest meta {repo}@{digest}: {e}"))?;
                Ok(Some(meta))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("reading manifest meta {repo}@{digest}: {e}")),
        }
    }

    async fn get_manifest(
        &self,
        repo: &str,
        reference: &str,
    ) -> Result<Option<(ManifestMeta, Vec<u8>)>, String> {
        let Some(meta) = self.head_manifest(repo, reference).await? else {
            return Ok(None);
        };
        let body_path = self.manifest_body_path(repo, &meta.digest);
        match tokio::fs::read(&body_path).await {
            Ok(body) => Ok(Some((meta, body))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("reading manifest body {repo}@{}: {e}", meta.digest)),
        }
    }

    async fn delete_manifest(&self, repo: &str, reference: &str) -> Result<bool, String> {
        if !reference.starts_with("sha256:") {
            let tag_path = self.tag_path(repo, reference);
            return match tokio::fs::remove_file(&tag_path).await {
                Ok(()) => Ok(true),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
                Err(e) => Err(format!("deleting tag {repo}:{reference}: {e}")),
            };
        }
        if !valid_sha256(reference) {
            return Ok(false);
        }
        // Remove any tags pointing to this digest as well.
        for t in self.list_tags(repo).await? {
            if t.digest == reference {
                let _ = tokio::fs::remove_file(self.tag_path(repo, &t.tag)).await;
            }
        }
        let meta_path = self.manifest_meta_path(repo, reference);
        let body_path = self.manifest_body_path(repo, reference);
        let m = tokio::fs::remove_file(&meta_path).await.is_ok();
        let b = tokio::fs::remove_file(&body_path).await.is_ok();
        Ok(m || b)
    }

    async fn list_tags(&self, repo: &str) -> Result<Vec<TagMeta>, String> {
        let dir = self.repo_dir(repo).join("_tags");
        let Ok(mut rd) = tokio::fs::read_dir(&dir).await else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        while let Ok(Some(ent)) = rd.next_entry().await {
            let path = ent.path();
            if path.extension().and_then(|s| s.to_str()) != Some("json") {
                continue;
            }
            if let Ok(bytes) = tokio::fs::read(&path).await
                && let Ok(meta) = serde_json::from_slice::<TagMeta>(&bytes)
            {
                out.push(meta);
            }
        }
        Ok(out)
    }

    async fn list_manifests(&self, repo: &str) -> Result<Vec<ManifestMeta>, String> {
        let dir = self.repo_dir(repo).join("_manifests");
        let Ok(mut rd) = tokio::fs::read_dir(&dir).await else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        while let Ok(Some(ent)) = rd.next_entry().await {
            let path = ent.path();
            if path.extension().and_then(|s| s.to_str()) != Some("json") {
                continue;
            }
            if let Ok(bytes) = tokio::fs::read(&path).await
                && let Ok(meta) = serde_json::from_slice::<ManifestMeta>(&bytes)
            {
                out.push(meta);
            }
        }
        Ok(out)
    }

    async fn list_repos(&self) -> Result<Vec<String>, String> {
        let root = self.repos_dir.clone();
        tokio::task::spawn_blocking(move || {
            let mut repos = Vec::new();
            walk_repos(&root, &[], &mut repos);
            repos
        })
        .await
        .map_err(|e| e.to_string())
    }
}

fn walk_repos(dir: &Path, parts: &[String], out: &mut Vec<String>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut has_data = false;
    let mut subdirs = Vec::new();
    for ent in rd.flatten() {
        let name = ent.file_name().to_string_lossy().into_owned();
        if name == "_tags" || name == "_manifests" {
            if std::fs::read_dir(ent.path())
                .ok()
                .is_some_and(|mut i| i.next().is_some())
            {
                has_data = true;
            }
        } else if ent.file_type().is_ok_and(|ft| ft.is_dir()) {
            subdirs.push((name, ent.path()));
        }
    }
    if has_data && parts.len() >= 2 {
        out.push(parts.join("/"));
    }
    for (name, path) in subdirs {
        let mut next = parts.to_vec();
        next.push(name);
        walk_repos(&path, &next, out);
    }
}

// ---------------------------------------------------------------------------
// S3 BackupTarget backend (stateless multi-manager HA)
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub(crate) struct S3Storage {
    pub(crate) target_name: String,
    s3_prefix: String,
    uploads_dir: PathBuf,
    store: Store,
    http: reqwest::Client,
}

struct ResolvedS3 {
    target: S3Target,
    secret: String,
    scheme: String,
    host: String,
    base_prefix: String,
}

impl S3Storage {
    fn new(
        target_name: String,
        s3_prefix: String,
        uploads_dir: PathBuf,
        store: Store,
    ) -> Result<Self, String> {
        std::fs::create_dir_all(&uploads_dir)
            .map_err(|e| format!("{}: {e}", uploads_dir.display()))?;
        let _ = tokio_rustls::rustls::crypto::ring::default_provider().install_default();
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .read_timeout(Duration::from_secs(120))
            .build()
            .map_err(|e| format!("making S3 HTTP client: {e}"))?;
        let clean = s3_prefix.trim_matches('/').to_owned();
        Ok(Self {
            target_name,
            s3_prefix: if clean.is_empty() {
                "registry".to_owned()
            } else {
                clean
            },
            uploads_dir,
            store,
            http,
        })
    }

    fn resolve(&self) -> Result<ResolvedS3, String> {
        let obj = self
            .store
            .get(&ObjectKey::new(
                Kind::BackupTarget,
                CLUSTER_SCOPE,
                &self.target_name,
            ))
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("BackupTarget {} not found", self.target_name))?;
        let spec: BackupTargetSpec = legion_api::parse(&obj.spec).map_err(|e| e.to_string())?;
        let target = spec.s3.ok_or_else(|| {
            format!(
                "BackupTarget {} is not an S3 target (registry requires spec.s3)",
                self.target_name
            )
        })?;
        let sec_obj = self
            .store
            .get(&ObjectKey::new(
                Kind::Secret,
                &target.secret_key_secret.namespace,
                &target.secret_key_secret.name,
            ))
            .map_err(|e| e.to_string())?
            .ok_or_else(|| {
                format!(
                    "Secret {}/{} for BackupTarget {} not found",
                    target.secret_key_secret.namespace,
                    target.secret_key_secret.name,
                    self.target_name
                )
            })?;
        let data: DataSpec = legion_api::parse(&sec_obj.spec).map_err(|e| e.to_string())?;
        let raw = data.bytes().map_err(|e| e.message)?;
        let secret = String::from_utf8(raw)
            .map_err(|_| "S3 secret key is not UTF-8 text".to_owned())?
            .trim()
            .to_owned();
        if secret.is_empty() {
            return Err("S3 secret key is empty".to_owned());
        }
        let url = reqwest::Url::parse(&target.endpoint)
            .map_err(|e| format!("S3 endpoint {}: {e}", target.endpoint))?;
        let mut host = url
            .host_str()
            .ok_or_else(|| format!("S3 endpoint {} has no host", target.endpoint))?
            .to_owned();
        if let Some(port) = url.port() {
            host = format!("{host}:{port}");
        }
        if target.virtual_hosted {
            host = format!("{}.{host}", target.bucket);
        }
        let base_prefix = if target.prefix.is_empty() {
            format!("{}/v2", self.s3_prefix)
        } else {
            format!("{}/{}/v2", target.prefix.trim_matches('/'), self.s3_prefix)
        };
        Ok(ResolvedS3 {
            target,
            secret,
            scheme: url.scheme().to_owned(),
            host,
            base_prefix,
        })
    }

    fn key(&self, r: &ResolvedS3, rel: &str) -> String {
        format!("{}/{}", r.base_prefix, rel.trim_start_matches('/'))
    }

    #[allow(clippy::too_many_arguments)]
    async fn call(
        &self,
        r: &ResolvedS3,
        method: reqwest::Method,
        key: &str,
        query: &[(&str, &str)],
        extra_headers: &[(&str, &str)],
        body: Vec<u8>,
        retryable: bool,
    ) -> Result<reqwest::Response, String> {
        let path = match (r.target.virtual_hosted, key.is_empty()) {
            (true, _) => format!("/{}", uri_encode(key, false)),
            (false, true) => format!("/{}", r.target.bucket),
            (false, false) => format!("/{}/{}", r.target.bucket, uri_encode(key, false)),
        };
        let q = canonical_query(query);
        let payload = if body.is_empty() {
            EMPTY_SHA256.to_owned()
        } else {
            hex_lower(digest::digest(&digest::SHA256, &body).as_ref())
        };
        let url = if q.is_empty() {
            format!("{}://{}{path}", r.scheme, r.host)
        } else {
            format!("{}://{}{path}?{q}", r.scheme, r.host)
        };
        let mut attempt = 0u32;
        loop {
            attempt += 1;
            let date = amz_date(SystemTime::now());
            let auth = s3_authorization(
                &r.target.access_key_id,
                &r.secret,
                &r.target.region,
                method.as_str(),
                &path,
                &q,
                &r.host,
                &date,
                &payload,
            );
            let mut req = self
                .http
                .request(method.clone(), &url)
                .header("x-amz-date", &date)
                .header("x-amz-content-sha256", &payload)
                .header("authorization", auth);
            for (k, v) in extra_headers {
                req = req.header(*k, *v);
            }
            if !body.is_empty() {
                req = req.body(body.clone());
            }
            match req.send().await {
                Ok(resp)
                    if resp.status().is_server_error() && retryable && attempt < S3_RETRIES =>
                {
                    tokio::time::sleep(Duration::from_millis(200 * u64::from(attempt))).await;
                }
                Ok(resp) => return Ok(resp),
                Err(_) if retryable && attempt < S3_RETRIES => {
                    tokio::time::sleep(Duration::from_millis(200 * u64::from(attempt))).await;
                }
                Err(e) => return Err(format!("S3 {method} {key}: {e}")),
            }
        }
    }

    async fn get_object(&self, r: &ResolvedS3, key: &str) -> Result<Option<Vec<u8>>, String> {
        let resp = self
            .call(r, reqwest::Method::GET, key, &[], &[], Vec::new(), true)
            .await?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !resp.status().is_success() {
            return Err(format!("S3 GET {key}: HTTP {}", resp.status()));
        }
        resp.bytes()
            .await
            .map(|b| Some(b.to_vec()))
            .map_err(|e| format!("S3 GET {key} body: {e}"))
    }

    async fn put_object(&self, r: &ResolvedS3, key: &str, body: Vec<u8>) -> Result<(), String> {
        let resp = self
            .call(r, reqwest::Method::PUT, key, &[], &[], body, true)
            .await?;
        if !resp.status().is_success() {
            let status = resp.status();
            let txt = resp.text().await.unwrap_or_default();
            return Err(format!("S3 PUT {key}: HTTP {status}: {txt}"));
        }
        Ok(())
    }

    async fn delete_object(&self, r: &ResolvedS3, key: &str) -> Result<bool, String> {
        let resp = self
            .call(r, reqwest::Method::DELETE, key, &[], &[], Vec::new(), true)
            .await?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(false);
        }
        if !resp.status().is_success() {
            return Err(format!("S3 DELETE {key}: HTTP {}", resp.status()));
        }
        Ok(true)
    }

    async fn list_objects(
        &self,
        r: &ResolvedS3,
        prefix: &str,
    ) -> Result<Vec<(String, u64, u64)>, String> {
        let mut out = Vec::new();
        let mut token: Option<String> = None;
        loop {
            let mut query = vec![("list-type", "2"), ("prefix", prefix)];
            if let Some(ref t) = token {
                query.push(("continuation-token", t.as_str()));
            }
            let resp = self
                .call(r, reqwest::Method::GET, "", &query, &[], Vec::new(), true)
                .await?;
            if !resp.status().is_success() {
                return Err(format!("S3 ListObjectsV2 {prefix}: HTTP {}", resp.status()));
            }
            let xml = resp.text().await.map_err(|e| e.to_string())?;
            let (entries, next) = parse_s3_list_xml(&xml);
            out.extend(entries);
            match next {
                Some(t) if !t.is_empty() => token = Some(t),
                _ => break,
            }
        }
        Ok(out)
    }

    async fn head_blob(&self, digest: &str) -> Result<Option<BlobInfo>, String> {
        let r = self.resolve()?;
        let hex = digest.strip_prefix("sha256:").unwrap_or(digest);
        let key = self.key(&r, &format!("blobs/sha256/{hex}"));
        let resp = self
            .call(&r, reqwest::Method::HEAD, &key, &[], &[], Vec::new(), true)
            .await?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !resp.status().is_success() {
            return Err(format!("S3 HEAD {key}: HTTP {}", resp.status()));
        }
        let size = resp
            .headers()
            .get(reqwest::header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0);
        let modified_ms = resp
            .headers()
            .get(reqwest::header::LAST_MODIFIED)
            .and_then(|v| v.to_str().ok())
            .and_then(parse_http_or_iso_date_ms)
            .unwrap_or_else(now_ms);
        Ok(Some(BlobInfo {
            digest: digest.to_owned(),
            size,
            modified_ms,
        }))
    }

    async fn get_blob(
        &self,
        digest: &str,
        range: Option<(u64, Option<u64>)>,
    ) -> Result<Option<(Vec<u8>, u64)>, String> {
        let r = self.resolve()?;
        let hex = digest.strip_prefix("sha256:").unwrap_or(digest);
        let key = self.key(&r, &format!("blobs/sha256/{hex}"));
        let range_hdr = range.map(|(start, end)| match end {
            Some(e) => format!("bytes={start}-{e}"),
            None => format!("bytes={start}-"),
        });
        let headers: Vec<(&str, &str)> = range_hdr
            .as_deref()
            .map(|h| vec![("range", h)])
            .unwrap_or_default();
        let resp = self
            .call(
                &r,
                reqwest::Method::GET,
                &key,
                &[],
                &headers,
                Vec::new(),
                true,
            )
            .await?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if resp.status() == reqwest::StatusCode::RANGE_NOT_SATISFIABLE {
            return Err("RANGE_INVALID: range not satisfiable".to_owned());
        }
        if !resp.status().is_success() {
            return Err(format!("S3 GET {key}: HTTP {}", resp.status()));
        }
        let total = resp
            .headers()
            .get(reqwest::header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.rsplit_once('/'))
            .and_then(|(_, tot)| tot.parse::<u64>().ok());
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| format!("S3 GET {key}: {e}"))?
            .to_vec();
        let total = total.unwrap_or(bytes.len() as u64);
        Ok(Some((bytes, total)))
    }

    #[cfg(test)]
    async fn put_blob_bytes(&self, digest: &str, bytes: &[u8]) -> Result<(), String> {
        let r = self.resolve()?;
        let hex = digest.strip_prefix("sha256:").unwrap_or(digest);
        let key = self.key(&r, &format!("blobs/sha256/{hex}"));
        self.put_object(&r, &key, bytes.to_vec()).await
    }

    async fn put_blob_from_file(&self, digest: &str, path: &Path, size: u64) -> Result<(), String> {
        let r = self.resolve()?;
        let hex = digest.strip_prefix("sha256:").unwrap_or(digest);
        let key = self.key(&r, &format!("blobs/sha256/{hex}"));
        if size <= S3_MULTIPART_THRESHOLD {
            let bytes = tokio::fs::read(path)
                .await
                .map_err(|e| format!("reading staged blob: {e}"))?;
            return self.put_object(&r, &key, bytes).await;
        }
        // Multipart upload for large layers.
        let init = self
            .call(
                &r,
                reqwest::Method::POST,
                &key,
                &[("uploads", "")],
                &[],
                Vec::new(),
                true,
            )
            .await?;
        if !init.status().is_success() {
            return Err(format!(
                "S3 CreateMultipartUpload {key}: HTTP {}",
                init.status()
            ));
        }
        let xml = init.text().await.map_err(|e| e.to_string())?;
        let upload_id = xml_tag(&xml, "UploadId")
            .ok_or_else(|| "S3 CreateMultipartUpload response missing UploadId".to_owned())?;
        let mut file = tokio::fs::File::open(path)
            .await
            .map_err(|e| format!("opening staged blob: {e}"))?;
        let mut parts: Vec<(u32, String)> = Vec::new();
        let mut part_no = 1u32;
        let mut buf = vec![0u8; S3_PART_SIZE];
        loop {
            let mut filled = 0usize;
            while filled < buf.len() {
                let n = file
                    .read(&mut buf[filled..])
                    .await
                    .map_err(|e| format!("reading staged blob: {e}"))?;
                if n == 0 {
                    break;
                }
                filled += n;
            }
            if filled == 0 {
                break;
            }
            let pn = part_no.to_string();
            let resp = self
                .call(
                    &r,
                    reqwest::Method::PUT,
                    &key,
                    &[
                        ("partNumber", pn.as_str()),
                        ("uploadId", upload_id.as_str()),
                    ],
                    &[],
                    buf[..filled].to_vec(),
                    true,
                )
                .await;
            let resp = match resp {
                Ok(resp) if resp.status().is_success() => resp,
                other => {
                    let _ = self
                        .call(
                            &r,
                            reqwest::Method::DELETE,
                            &key,
                            &[("uploadId", upload_id.as_str())],
                            &[],
                            Vec::new(),
                            false,
                        )
                        .await;
                    return Err(match other {
                        Ok(resp) => format!("S3 UploadPart {part_no}: HTTP {}", resp.status()),
                        Err(e) => e,
                    });
                }
            };
            let etag = resp
                .headers()
                .get(reqwest::header::ETAG)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("\"\"")
                .to_owned();
            parts.push((part_no, etag));
            part_no += 1;
        }
        let mut complete_xml = String::from("<CompleteMultipartUpload>");
        for (n, etag) in parts {
            complete_xml.push_str(&format!(
                "<Part><PartNumber>{n}</PartNumber><ETag>{etag}</ETag></Part>"
            ));
        }
        complete_xml.push_str("</CompleteMultipartUpload>");
        let done = self
            .call(
                &r,
                reqwest::Method::POST,
                &key,
                &[("uploadId", upload_id.as_str())],
                &[],
                complete_xml.into_bytes(),
                true,
            )
            .await?;
        if !done.status().is_success() {
            return Err(format!(
                "S3 CompleteMultipartUpload {key}: HTTP {}",
                done.status()
            ));
        }
        Ok(())
    }

    async fn delete_blob(&self, digest: &str) -> Result<bool, String> {
        let r = self.resolve()?;
        let hex = digest.strip_prefix("sha256:").unwrap_or(digest);
        let key = self.key(&r, &format!("blobs/sha256/{hex}"));
        self.delete_object(&r, &key).await
    }

    async fn list_blobs(&self) -> Result<Vec<BlobInfo>, String> {
        let r = self.resolve()?;
        let prefix = self.key(&r, "blobs/sha256/");
        let items = self.list_objects(&r, &prefix).await?;
        let mut out = Vec::new();
        for (k, size, modified_ms) in items {
            if let Some(hex) = k.strip_prefix(&prefix)
                && hex.len() == 64
                && hex.bytes().all(|b| b.is_ascii_hexdigit())
            {
                out.push(BlobInfo {
                    digest: format!("sha256:{hex}"),
                    size,
                    modified_ms,
                });
            }
        }
        Ok(out)
    }

    async fn put_manifest(
        &self,
        repo: &str,
        meta: &ManifestMeta,
        body: &[u8],
        tag: Option<&TagMeta>,
    ) -> Result<(), String> {
        let r = self.resolve()?;
        let hex = meta.digest.strip_prefix("sha256:").unwrap_or(&meta.digest);
        let body_key = self.key(&r, &format!("repositories/{repo}/_manifests/{hex}.body"));
        let meta_key = self.key(&r, &format!("repositories/{repo}/_manifests/{hex}.json"));
        self.put_object(&r, &body_key, body.to_vec()).await?;
        let meta_json = serde_json::to_vec(meta).map_err(|e| e.to_string())?;
        self.put_object(&r, &meta_key, meta_json).await?;
        if let Some(tag) = tag {
            let tag_key = self.key(&r, &format!("repositories/{repo}/_tags/{}.json", tag.tag));
            let tag_json = serde_json::to_vec(tag).map_err(|e| e.to_string())?;
            self.put_object(&r, &tag_key, tag_json).await?;
        }
        Ok(())
    }

    async fn resolve_digest(
        &self,
        r: &ResolvedS3,
        repo: &str,
        reference: &str,
    ) -> Result<Option<String>, String> {
        if reference.starts_with("sha256:") {
            return Ok(valid_sha256(reference).then(|| reference.to_owned()));
        }
        let tag_key = self.key(r, &format!("repositories/{repo}/_tags/{reference}.json"));
        let Some(bytes) = self.get_object(r, &tag_key).await? else {
            return Ok(None);
        };
        let tag: TagMeta = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        Ok(Some(tag.digest))
    }

    async fn head_manifest(
        &self,
        repo: &str,
        reference: &str,
    ) -> Result<Option<ManifestMeta>, String> {
        let r = self.resolve()?;
        let Some(digest) = self.resolve_digest(&r, repo, reference).await? else {
            return Ok(None);
        };
        let hex = digest.strip_prefix("sha256:").unwrap_or(&digest);
        let meta_key = self.key(&r, &format!("repositories/{repo}/_manifests/{hex}.json"));
        let Some(bytes) = self.get_object(&r, &meta_key).await? else {
            return Ok(None);
        };
        let meta: ManifestMeta = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        Ok(Some(meta))
    }

    async fn get_manifest(
        &self,
        repo: &str,
        reference: &str,
    ) -> Result<Option<(ManifestMeta, Vec<u8>)>, String> {
        let r = self.resolve()?;
        let Some(digest) = self.resolve_digest(&r, repo, reference).await? else {
            return Ok(None);
        };
        let hex = digest.strip_prefix("sha256:").unwrap_or(&digest);
        let meta_key = self.key(&r, &format!("repositories/{repo}/_manifests/{hex}.json"));
        let body_key = self.key(&r, &format!("repositories/{repo}/_manifests/{hex}.body"));
        let Some(meta_bytes) = self.get_object(&r, &meta_key).await? else {
            return Ok(None);
        };
        let Some(body_bytes) = self.get_object(&r, &body_key).await? else {
            return Ok(None);
        };
        let meta: ManifestMeta = serde_json::from_slice(&meta_bytes).map_err(|e| e.to_string())?;
        Ok(Some((meta, body_bytes)))
    }

    async fn delete_manifest(&self, repo: &str, reference: &str) -> Result<bool, String> {
        let r = self.resolve()?;
        if !reference.starts_with("sha256:") {
            let tag_key = self.key(&r, &format!("repositories/{repo}/_tags/{reference}.json"));
            if self.get_object(&r, &tag_key).await?.is_none() {
                return Ok(false);
            }
            return self.delete_object(&r, &tag_key).await;
        }
        if !valid_sha256(reference) {
            return Ok(false);
        }
        for t in self.list_tags(repo).await? {
            if t.digest == reference {
                let tk = self.key(&r, &format!("repositories/{repo}/_tags/{}.json", t.tag));
                let _ = self.delete_object(&r, &tk).await;
            }
        }
        let hex = reference.strip_prefix("sha256:").unwrap_or(reference);
        let meta_key = self.key(&r, &format!("repositories/{repo}/_manifests/{hex}.json"));
        let body_key = self.key(&r, &format!("repositories/{repo}/_manifests/{hex}.body"));
        let existed = self.get_object(&r, &meta_key).await?.is_some();
        if existed {
            let _ = self.delete_object(&r, &meta_key).await;
            let _ = self.delete_object(&r, &body_key).await;
        }
        Ok(existed)
    }

    async fn list_tags(&self, repo: &str) -> Result<Vec<TagMeta>, String> {
        let r = self.resolve()?;
        let prefix = self.key(&r, &format!("repositories/{repo}/_tags/"));
        let items = self.list_objects(&r, &prefix).await?;
        let mut out = Vec::new();
        for (k, _, _) in items {
            if !k.ends_with(".json") {
                continue;
            }
            if let Ok(Some(bytes)) = self.get_object(&r, &k).await
                && let Ok(meta) = serde_json::from_slice::<TagMeta>(&bytes)
            {
                out.push(meta);
            }
        }
        Ok(out)
    }

    async fn list_manifests(&self, repo: &str) -> Result<Vec<ManifestMeta>, String> {
        let r = self.resolve()?;
        let prefix = self.key(&r, &format!("repositories/{repo}/_manifests/"));
        let items = self.list_objects(&r, &prefix).await?;
        let mut out = Vec::new();
        for (k, _, _) in items {
            if !k.ends_with(".json") {
                continue;
            }
            if let Ok(Some(bytes)) = self.get_object(&r, &k).await
                && let Ok(meta) = serde_json::from_slice::<ManifestMeta>(&bytes)
            {
                out.push(meta);
            }
        }
        Ok(out)
    }

    async fn list_repos(&self) -> Result<Vec<String>, String> {
        let r = self.resolve()?;
        let prefix = self.key(&r, "repositories/");
        let items = self.list_objects(&r, &prefix).await?;
        let mut repos = std::collections::BTreeSet::new();
        for (k, _, _) in items {
            let Some(rest) = k.strip_prefix(&prefix) else {
                continue;
            };
            if let Some((repo, _)) = rest
                .split_once("/_tags/")
                .or_else(|| rest.split_once("/_manifests/"))
                && repo.contains('/')
            {
                repos.insert(repo.to_owned());
            }
        }
        Ok(repos.into_iter().collect())
    }
}

// ---------------------------------------------------------------------------
// Helpers: validation, hashing, atomic writes, manifest referrer parsing, S3 SigV4
// ---------------------------------------------------------------------------

pub(crate) fn valid_sha256(d: &str) -> bool {
    d.strip_prefix("sha256:")
        .is_some_and(|hex| hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
}

pub(crate) fn valid_uuid(u: &str) -> bool {
    !u.is_empty() && u.len() <= 128 && u.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn modified_ms(meta: &std::fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_millis() as u64)
}

async fn atomic_write(dest: &Path, bytes: &[u8]) -> Result<(), String> {
    let tmp = dest.with_extension(format!("tmp.{}", legion_pki::random_secret()));
    let mut f = tokio::fs::File::create(&tmp)
        .await
        .map_err(|e| format!("{}: {e}", tmp.display()))?;
    f.write_all(bytes)
        .await
        .map_err(|e| format!("{}: {e}", tmp.display()))?;
    f.flush()
        .await
        .map_err(|e| format!("{}: {e}", tmp.display()))?;
    drop(f);
    tokio::fs::rename(&tmp, dest)
        .await
        .map_err(|e| format!("renaming {}: {e}", dest.display()))
}

async fn hash_file(path: &Path) -> Result<(String, u64), String> {
    let mut f = tokio::fs::File::open(path)
        .await
        .map_err(|e| format!("opening {}: {e}", path.display()))?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = f
            .read(&mut buf)
            .await
            .map_err(|e| format!("reading {}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        total += n as u64;
    }
    Ok((format!("sha256:{:x}", h.finalize()), total))
}

fn parse_manifest_referrer_info(
    body: &[u8],
) -> (Option<String>, Option<String>, BTreeMap<String, String>) {
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(body) else {
        return (None, None, BTreeMap::new());
    };
    let subject_digest = v
        .get("subject")
        .and_then(|s| s.get("digest"))
        .and_then(|d| d.as_str())
        .map(str::to_owned);
    let artifact_type = v
        .get("artifactType")
        .and_then(|s| s.as_str())
        .or_else(|| {
            v.get("config")
                .and_then(|c| c.get("mediaType"))
                .and_then(|m| m.as_str())
        })
        .map(str::to_owned);
    let annotations = v
        .get("annotations")
        .and_then(|a| a.as_object())
        .map(|obj| {
            obj.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
                .collect()
        })
        .unwrap_or_default();
    (subject_digest, artifact_type, annotations)
}

fn hex_lower(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn uri_encode(s: &str, encode_slash: bool) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        let keep = b.is_ascii_alphanumeric()
            || matches!(b, b'-' | b'_' | b'.' | b'~')
            || (!encode_slash && b == b'/');
        if keep {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn canonical_query(params: &[(&str, &str)]) -> String {
    let mut pairs: Vec<(String, String)> = params
        .iter()
        .map(|(k, v)| (uri_encode(k, true), uri_encode(v, true)))
        .collect();
    pairs.sort();
    pairs
        .into_iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&")
}

fn amz_date(t: SystemTime) -> String {
    let dt = time::OffsetDateTime::from(t);
    format!(
        "{:04}{:02}{:02}T{:02}{:02}{:02}Z",
        dt.year(),
        dt.month() as u8,
        dt.day(),
        dt.hour(),
        dt.minute(),
        dt.second()
    )
}

#[allow(clippy::too_many_arguments)]
fn s3_authorization(
    access_key: &str,
    secret: &str,
    region: &str,
    method: &str,
    path: &str,
    query: &str,
    host: &str,
    date: &str,
    payload_sha256: &str,
) -> String {
    let day = &date[..8];
    let scope = format!("{day}/{region}/s3/aws4_request");
    let canonical_headers =
        format!("host:{host}\nx-amz-content-sha256:{payload_sha256}\nx-amz-date:{date}\n");
    let signed_headers = "host;x-amz-content-sha256;x-amz-date";
    let canonical_request = format!(
        "{method}\n{path}\n{query}\n{canonical_headers}\n{signed_headers}\n{payload_sha256}"
    );
    let req_hash =
        hex_lower(digest::digest(&digest::SHA256, canonical_request.as_bytes()).as_ref());
    let string_to_sign = format!("AWS4-HMAC-SHA256\n{date}\n{scope}\n{req_hash}");
    let k_date = hmac_sha256(format!("AWS4{secret}").as_bytes(), day.as_bytes());
    let k_region = hmac_sha256(&k_date, region.as_bytes());
    let k_service = hmac_sha256(&k_region, b"s3");
    let k_signing = hmac_sha256(&k_service, b"aws4_request");
    let sig = hex_lower(&hmac_sha256(&k_signing, string_to_sign.as_bytes()));
    format!(
        "AWS4-HMAC-SHA256 Credential={access_key}/{scope}, SignedHeaders={signed_headers}, Signature={sig}"
    )
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    let k = hmac::Key::new(hmac::HMAC_SHA256, key);
    hmac::sign(&k, data).as_ref().to_vec()
}

fn xml_tag(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&close)?;
    Some(xml_unescape(&xml[start..start + end]))
}

fn xml_unescape(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
}

fn parse_s3_list_xml(xml: &str) -> (Vec<(String, u64, u64)>, Option<String>) {
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find("<Contents>") {
        let after = &rest[start + "<Contents>".len()..];
        let Some(end) = after.find("</Contents>") else {
            break;
        };
        let block = &after[..end];
        if let Some(key) = xml_tag(block, "Key") {
            let size = xml_tag(block, "Size")
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0);
            let mtime = xml_tag(block, "LastModified")
                .and_then(|s| parse_http_or_iso_date_ms(&s))
                .unwrap_or(0);
            out.push((key, size, mtime));
        }
        rest = &after[end + "</Contents>".len()..];
    }
    let next = if xml_tag(xml, "IsTruncated").as_deref() == Some("true") {
        xml_tag(xml, "NextContinuationToken")
    } else {
        None
    };
    (out, next)
}

fn parse_http_or_iso_date_ms(s: &str) -> Option<u64> {
    if let Ok(dt) = time::OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339) {
        let ms = dt.unix_timestamp_nanos() / 1_000_000;
        return u64::try_from(ms).ok();
    }
    if let Ok(dt) = time::OffsetDateTime::parse(s, &time::format_description::well_known::Rfc2822) {
        let ms = dt.unix_timestamp_nanos() / 1_000_000;
        return u64::try_from(ms).ok();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Router;
    use axum::body::Bytes;
    use axum::extract::{Path as AxumPath, Query as AxumQuery, State};
    use axum::http::{HeaderMap, StatusCode};
    use axum::routing::any;
    use legion_api::Object;
    use legion_api::backup::{BackupTargetSpec, S3Target, SecretRef};
    use legion_api::data::DataSpec;
    use std::sync::{Arc, Mutex};

    async fn exercise_storage(storage: &Storage) {
        // 1. Direct blob put + head + full/range get
        let payload = b"hello built-in cluster registry blob!";
        let digest = format!("sha256:{:x}", Sha256::digest(payload));
        storage.put_blob_bytes(&digest, payload).await.unwrap();
        let info = storage.head_blob(&digest).await.unwrap().unwrap();
        assert_eq!(info.size, payload.len() as u64);
        let (full, total) = storage.get_blob(&digest, None).await.unwrap().unwrap();
        assert_eq!(full, payload);
        assert_eq!(total, payload.len() as u64);
        let (slice, total2) = storage
            .get_blob(&digest, Some((6, Some(13))))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(slice, &payload[6..=13]);
        assert_eq!(total2, payload.len() as u64);

        // 2. Chunked upload session -> complete_upload -> verify blob
        let uuid = storage.create_upload("default/app").await.unwrap();
        let chunk_a = b"chunk-one-";
        let chunk_b = b"chunk-two";
        let n1 = storage
            .append_upload("default/app", &uuid, chunk_a, Some(0))
            .await
            .unwrap();
        assert_eq!(n1, Some(chunk_a.len() as u64));
        let n2 = storage
            .append_upload("default/app", &uuid, chunk_b, n1)
            .await
            .unwrap();
        assert_eq!(n2, Some((chunk_a.len() + chunk_b.len()) as u64));
        let combined = [chunk_a.as_slice(), chunk_b.as_slice()].concat();
        let combined_digest = format!("sha256:{:x}", Sha256::digest(&combined));
        let final_size = storage
            .commit_upload("default/app", &uuid, &combined_digest)
            .await
            .unwrap();
        assert_eq!(final_size, combined.len() as u64);
        let (got, _) = storage
            .get_blob(&combined_digest, None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(got, combined);

        // 3. Manifest + tag + OCI 1.1 referrer
        let manifest_body = serde_json::json!({
            "schemaVersion": 2,
            "mediaType": "application/vnd.oci.image.manifest.v1+json",
            "config": { "mediaType": "application/vnd.oci.image.config.v1+json", "digest": digest, "size": payload.len() },
            "layers": [{ "mediaType": "application/vnd.oci.image.layer.v1.tar", "digest": combined_digest, "size": combined.len() }]
        })
        .to_string();
        let m = storage
            .put_manifest(
                "default/app",
                "v1",
                "application/vnd.oci.image.manifest.v1+json",
                manifest_body.as_bytes(),
            )
            .await
            .unwrap();
        assert_eq!(storage.list_repos().await.unwrap(), vec!["default/app"]);
        let tags = storage.list_tags("default/app").await.unwrap();
        assert_eq!(tags.len(), 1);
        assert_eq!(tags[0].tag, "v1");
        assert_eq!(tags[0].digest, m.digest);

        let referrer_body = serde_json::json!({
            "schemaVersion": 2,
            "mediaType": "application/vnd.oci.image.manifest.v1+json",
            "artifactType": "application/vnd.example.sbom+json",
            "subject": { "mediaType": "application/vnd.oci.image.manifest.v1+json", "digest": m.digest, "size": m.size },
            "config": { "mediaType": "application/vnd.oci.empty.v1+json", "digest": digest, "size": payload.len() },
            "layers": []
        })
        .to_string();
        let r_meta = storage
            .put_manifest(
                "default/app",
                &format!("sha256:{:x}", Sha256::digest(referrer_body.as_bytes())),
                "application/vnd.oci.image.manifest.v1+json",
                referrer_body.as_bytes(),
            )
            .await
            .unwrap();
        let refs = storage
            .list_referrers(
                "default/app",
                &m.digest,
                Some("application/vnd.example.sbom+json"),
            )
            .await
            .unwrap();
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].digest, r_meta.digest);

        // 4. Stats + delete
        let blobs = storage.list_blobs().await.unwrap();
        assert_eq!(blobs.len(), 2);
        assert!(storage.delete_manifest("default/app", "v1").await.unwrap());
        assert!(storage.list_tags("default/app").await.unwrap().is_empty());
        assert!(
            storage
                .delete_manifest("default/app", &r_meta.digest)
                .await
                .unwrap()
        );
        assert!(
            storage
                .delete_manifest("default/app", &m.digest)
                .await
                .unwrap()
        );
        assert!(storage.delete_blob(&digest).await.unwrap());
        assert!(storage.delete_blob(&combined_digest).await.unwrap());
        assert!(storage.head_blob(&digest).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn fs_storage_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::fs(dir.path().to_path_buf()).unwrap();
        exercise_storage(&storage).await;
    }

    #[derive(Default)]
    struct MockS3 {
        objects: Mutex<BTreeMap<String, Vec<u8>>>,
        signed_requests: Mutex<usize>,
    }

    async fn mock_s3_bucket(
        State(s3): State<Arc<MockS3>>,
        headers: HeaderMap,
        AxumQuery(q): AxumQuery<BTreeMap<String, String>>,
    ) -> (StatusCode, String) {
        let auth = headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert!(
            auth.starts_with("AWS4-HMAC-SHA256 Credential=test-access/"),
            "missing SigV4 auth header: {auth}"
        );
        assert!(headers.contains_key("x-amz-date"));
        assert!(headers.contains_key("x-amz-content-sha256"));
        *s3.signed_requests.lock().unwrap() += 1;

        let prefix = q.get("prefix").cloned().unwrap_or_default();
        let objs = s3.objects.lock().unwrap();
        let mut xml = String::from(
            r#"<?xml version="1.0" encoding="UTF-8"?><ListBucketResult><IsTruncated>false</IsTruncated>"#,
        );
        for (k, v) in objs.iter() {
            if k.starts_with(&prefix) {
                xml.push_str(&format!(
                    "<Contents><Key>{k}</Key><Size>{}</Size><LastModified>2026-01-01T00:00:00Z</LastModified></Contents>",
                    v.len()
                ));
            }
        }
        xml.push_str("</ListBucketResult>");
        (StatusCode::OK, xml)
    }

    async fn mock_s3_object(
        State(s3): State<Arc<MockS3>>,
        method: axum::http::Method,
        AxumPath((_bucket, key)): AxumPath<(String, String)>,
        headers: HeaderMap,
        body: Bytes,
    ) -> (StatusCode, HeaderMap, Vec<u8>) {
        let auth = headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert!(
            auth.starts_with("AWS4-HMAC-SHA256 Credential=test-access/"),
            "missing SigV4 auth header on {method} {key}: {auth}"
        );
        assert!(headers.contains_key("x-amz-date"));
        assert!(headers.contains_key("x-amz-content-sha256"));
        *s3.signed_requests.lock().unwrap() += 1;

        let mut out_headers = HeaderMap::new();
        match method {
            axum::http::Method::PUT => {
                s3.objects.lock().unwrap().insert(key, body.to_vec());
                (StatusCode::OK, out_headers, Vec::new())
            }
            axum::http::Method::HEAD => {
                let objs = s3.objects.lock().unwrap();
                match objs.get(&key) {
                    Some(v) => {
                        out_headers.insert("content-length", v.len().to_string().parse().unwrap());
                        (StatusCode::OK, out_headers, Vec::new())
                    }
                    None => (StatusCode::NOT_FOUND, out_headers, Vec::new()),
                }
            }
            axum::http::Method::GET => {
                let objs = s3.objects.lock().unwrap();
                match objs.get(&key) {
                    Some(v) => {
                        if let Some(range) = headers.get("range").and_then(|r| r.to_str().ok())
                            && let Some(spec) = range.strip_prefix("bytes=")
                            && let Some((a, b)) = spec.split_once('-')
                        {
                            let start: usize = a.parse().unwrap_or(0);
                            let end: usize = if b.is_empty() {
                                v.len().saturating_sub(1)
                            } else {
                                b.parse()
                                    .unwrap_or(v.len().saturating_sub(1))
                                    .min(v.len() - 1)
                            };
                            let slice = v[start..=end].to_vec();
                            out_headers.insert(
                                "content-range",
                                format!("bytes {start}-{end}/{}", v.len()).parse().unwrap(),
                            );
                            out_headers
                                .insert("content-length", slice.len().to_string().parse().unwrap());
                            return (StatusCode::PARTIAL_CONTENT, out_headers, slice);
                        }
                        out_headers.insert("content-length", v.len().to_string().parse().unwrap());
                        (StatusCode::OK, out_headers, v.clone())
                    }
                    None => (StatusCode::NOT_FOUND, out_headers, Vec::new()),
                }
            }
            axum::http::Method::DELETE => {
                s3.objects.lock().unwrap().remove(&key);
                (StatusCode::NO_CONTENT, out_headers, Vec::new())
            }
            _ => (StatusCode::METHOD_NOT_ALLOWED, out_headers, Vec::new()),
        }
    }

    #[tokio::test]
    async fn s3_storage_round_trip_against_mock_s3() {
        let mock = Arc::new(MockS3::default());
        let app = Router::new()
            .route("/{bucket}", any(mock_s3_bucket))
            .route("/{bucket}/{*key}", any(mock_s3_object))
            .with_state(mock.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let dir = tempfile::tempdir().unwrap();
        let speaking = crate::upgrade::Speaking::new(legion_api::protocol::Protocol::current());
        let network = crate::GrpcNetwork::new(None, speaking, Default::default());
        let store_dir = dir.path().join("store");
        std::fs::create_dir_all(&store_dir).unwrap();
        let store = Store::open(1, &store_dir, crate::default_raft_config(), network)
            .await
            .unwrap();
        store
            .raft
            .initialize(BTreeMap::from([(
                1,
                openraft::BasicNode::new("127.0.0.1:0"),
            )]))
            .await
            .unwrap();
        let mut metrics = store.raft.metrics();
        let _ = metrics.wait_for(|m| m.current_leader == Some(1)).await;

        // Seed S3 Secret + BackupTarget in Raft store.
        let secret = Object::new(
            Kind::Secret,
            "legion-system",
            "s3-creds",
            serde_json::to_value(DataSpec {
                text: Some("super-secret-s3-key".into()),
                data: None,
                external: None,
            })
            .unwrap(),
        );
        store
            .raft
            .client_write(legion_store::Command::Put {
                object: secret,
                precondition: legion_store::Precondition::None,
            })
            .await
            .unwrap();
        let target = Object::new(
            Kind::BackupTarget,
            CLUSTER_SCOPE,
            "registry-s3",
            serde_json::to_value(BackupTargetSpec {
                s3: Some(S3Target {
                    endpoint: format!("http://{addr}"),
                    bucket: "legion-bucket".into(),
                    region: "us-east-1".into(),
                    access_key_id: "test-access".into(),
                    secret_key_secret: SecretRef {
                        namespace: "legion-system".into(),
                        name: "s3-creds".into(),
                    },
                    prefix: "cluster-a".into(),
                    virtual_hosted: false,
                }),
                ..Default::default()
            })
            .unwrap(),
        );
        store
            .raft
            .client_write(legion_store::Command::Put {
                object: target,
                precondition: legion_store::Precondition::None,
            })
            .await
            .unwrap();

        let storage = Storage::s3(
            "registry-s3".into(),
            "oci".into(),
            dir.path().join("uploads"),
            store.clone(),
        )
        .unwrap();
        exercise_storage(&storage).await;
        assert!(
            *mock.signed_requests.lock().unwrap() > 10,
            "expected SigV4 signed S3 calls"
        );
        let _ = store.shutdown().await;
        server.abort();
    }
}
