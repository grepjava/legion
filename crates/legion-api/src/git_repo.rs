//! `GitRepo`: built-in GitOps reconciliation (DESIGN.md §3.3, TODO.MD item 11).
//!
//! A namespaced `GitRepo` watches a Git repository (branch, tag, or commit) and
//! reconciles declarative `legion/v1` YAML manifests inside its own namespace
//! through the leader's admission, quota, security, and server-side apply path.
//! A `GitRepo` may never cross namespaces, write cluster-scoped objects, or
//! manage `RoleBinding`, `Task`, or nested `GitRepo` objects.

use serde::{Deserialize, Serialize};

use crate::Kind;
use crate::admit::{Invalid, Spec, check_name};

/// Label automatically placed on every object applied by a `GitRepo`, naming
/// the `GitRepo` within the same namespace. Used for conflict detection and
/// safe pruning.
pub const GITOPS_REPO_LABEL: &str = "legion.gitops";

/// Default poll interval in seconds.
pub const DEFAULT_INTERVAL_SECONDS: u64 = 60;
/// Shortest allowed poll interval in seconds.
pub const MIN_INTERVAL_SECONDS: u64 = 10;
/// Longest allowed poll interval in seconds (24 hours).
pub const MAX_INTERVAL_SECONDS: u64 = 86_400;
/// Maximum recent sync history entries retained in status.
pub const MAX_HISTORY: usize = 10;
/// Maximum diff text retained in status (bytes).
pub const MAX_DIFF_BYTES: usize = 16 * 1024;

/// Namespaced kinds a `GitRepo` is allowed to manage, in apply order
/// (configuration and storage before workloads and routes).
///
/// Cluster-scoped kinds, `RoleBinding` (prevents `edit` → `admin` escalation),
/// `Task` (controller-owned), and `GitRepo` (prevents recursive reconciliation)
/// are intentionally excluded.
pub const MANAGED_KINDS: [Kind; 9] = [
    Kind::Config,
    Kind::Secret,
    Kind::Volume,
    Kind::NetworkPolicy,
    Kind::Build,
    Kind::Service,
    Kind::Job,
    Kind::CronJob,
    Kind::Route,
];

/// Reverse of [`MANAGED_KINDS`] for safe pruning (routes and workloads before
/// configuration and storage).
pub const PRUNE_KINDS: [Kind; 9] = [
    Kind::Route,
    Kind::CronJob,
    Kind::Job,
    Kind::Service,
    Kind::Build,
    Kind::NetworkPolicy,
    Kind::Secret,
    Kind::Config,
    Kind::Volume,
];

/// Whether `kind` may be managed by a `GitRepo`.
pub fn is_managed_kind(kind: Kind) -> bool {
    MANAGED_KINDS.contains(&kind)
}

/// Apply priority index for `kind` (smaller is applied first).
pub fn apply_order(kind: Kind) -> usize {
    MANAGED_KINDS
        .iter()
        .position(|k| *k == kind)
        .unwrap_or(MANAGED_KINDS.len())
}

/// Prune priority index for `kind` (smaller is pruned first).
pub fn prune_order(kind: Kind) -> usize {
    PRUNE_KINDS
        .iter()
        .position(|k| *k == kind)
        .unwrap_or(PRUNE_KINDS.len())
}

fn default_interval() -> u64 {
    DEFAULT_INTERVAL_SECONDS
}

fn is_zero_u32(n: &u32) -> bool {
    *n == 0
}

fn is_zero_u64(n: &u64) -> bool {
    *n == 0
}

/// Whether `url` uses SSH transport (`ssh://` or SCP-style `user@host:path`).
pub fn is_ssh_url(url: &str) -> bool {
    url.starts_with("ssh://") || is_scp_ssh_url(url)
}

/// SCP-style SSH URL: `<user>@<host>:<path>` (no `://`, no whitespace).
pub fn is_scp_ssh_url(url: &str) -> bool {
    if url.contains("://") || url.starts_with('-') {
        return false;
    }
    let Some((user_host, path)) = url.split_once(':') else {
        return false;
    };
    let Some((user, host)) = user_host.split_once('@') else {
        return false;
    };
    !user.is_empty()
        && !host.is_empty()
        && !path.is_empty()
        && user
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.'))
        && !host.starts_with('-')
        && !path.starts_with('-')
}

/// Short 8-character form of a commit SHA for display.
pub fn short_commit(commit: &str) -> &str {
    if commit.len() > 8 && commit.is_char_boundary(8) {
        &commit[..8]
    } else {
        commit
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GitRepoSpec {
    /// Repository address: `https://`, `http://`, `ssh://`, `git://`, or
    /// SCP-style `git@host:org/repo.git`. Local `file://` URLs are refused.
    pub url: String,
    /// Branch, tag, or commit SHA to reconcile. The repository's default branch
    /// is used when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub r#ref: Option<String>,
    /// Relative directory (or single `.yaml`/`.yml` file) inside the repository.
    /// Defaults to the repository root when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// How often the leader checks the repository, in seconds
    /// (`10..=86400`, default `60`).
    #[serde(default = "default_interval")]
    pub interval_seconds: u64,
    /// Optional Secret in the same namespace holding Git credentials:
    /// - For SSH URLs: PEM private key (as `id_ed25519` holds it).
    /// - For HTTP(S) URLs: access token, or `username:password` on one line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_secret: Option<String>,
    /// Pinned SSH host public key (`ssh-ed25519 AAAA…`, as `ssh-keyscan` prints
    /// without the host name). Required when `url` uses SSH so no unknown host
    /// is ever trusted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_key: Option<String>,
    /// Optional Secret in the same namespace holding a shared webhook secret
    /// enabling `POST /api/gitops/webhook/<namespace>/<name>` push triggers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webhook_secret: Option<String>,
    /// When true, objects previously managed by this `GitRepo` that are removed
    /// from the repository are deleted automatically (in reverse dependency
    /// order) once a clean sync succeeds. Default: `false`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub prune: bool,
    /// Pause reconciliation without modifying existing managed objects.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub suspend: bool,
    /// Imperative sync marker bumped by `legion gitrepo sync`, the web console
    /// `Sync now` action, or a verified webhook to trigger immediate
    /// reconciliation. Preserved across manifest re-applies by `keep_markers`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_requested_at: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GitRepoPhase {
    #[default]
    Pending,
    Syncing,
    Synced,
    Drifted,
    Failed,
    Suspended,
}

impl GitRepoPhase {
    pub fn as_str(self) -> &'static str {
        match self {
            GitRepoPhase::Pending => "pending",
            GitRepoPhase::Syncing => "syncing",
            GitRepoPhase::Synced => "synced",
            GitRepoPhase::Drifted => "drifted",
            GitRepoPhase::Failed => "failed",
            GitRepoPhase::Suspended => "suspended",
        }
    }
}

/// One object tracked by this `GitRepo` within its namespace.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagedObject {
    pub kind: Kind,
    pub name: String,
    /// Outcome of the last sync for this object (`created`, `updated`,
    /// `unchanged`, `drifted`, `failed`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub state: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub message: String,
}

/// Summary of one reconciliation run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncRecord {
    pub at_ms: i64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub commit: String,
    /// `synced`, `healed`, `unchanged`, or `failed`.
    pub outcome: String,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub created: u32,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub updated: u32,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub pruned: u32,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub message: String,
}

/// Written by the leader's GitOps reconciler.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitRepoStatus {
    #[serde(default)]
    pub phase: GitRepoPhase,
    /// Commit SHA last successfully reconciled.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub commit: String,
    /// Commit SHA last attempted (differs from `commit` when a newer commit failed).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub attempted_commit: String,
    /// When the last sync attempt finished, in milliseconds since the epoch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_sync_ms: Option<i64>,
    /// When the last successful sync finished, in milliseconds since the epoch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_success_ms: Option<i64>,
    /// Last `spec.syncRequestedAt` value reconciled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_sync_request: Option<String>,
    /// Last `metadata.generation` reconciled.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub observed_generation: u64,
    /// Human-readable summary or error message.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub message: String,
    /// Objects currently managed by this `GitRepo` in its namespace.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub managed: Vec<ManagedObject>,
    /// Compact diff summary of the last change or drift healed (capped at [`MAX_DIFF_BYTES`]).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub diff: String,
    /// Most recent sync attempts, newest first (at most [`MAX_HISTORY`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub history: Vec<SyncRecord>,
}

/// Truncate `diff` cleanly to at most [`MAX_DIFF_BYTES`].
pub fn truncate_diff(diff: &str) -> String {
    if diff.len() <= MAX_DIFF_BYTES {
        return diff.to_owned();
    }
    let mut end = MAX_DIFF_BYTES;
    while end > 0 && !diff.is_char_boundary(end) {
        end -= 1;
    }
    let cut = diff[..end].rfind('\n').unwrap_or(end);
    format!("{}\n… (truncated)", &diff[..cut])
}

fn check_host_key(key: &str) -> Result<String, Invalid> {
    let trimmed = key.trim();
    if trimmed.is_empty() || trimmed.len() > 4096 || trimmed.chars().any(char::is_control) {
        return Err(Invalid::new(
            "hostKey",
            "must be a single-line SSH host public key, as `ssh-keyscan` prints without the host name",
        ));
    }
    let mut parts = trimmed.split_whitespace();
    let (Some(algo), Some(body), None) = (parts.next(), parts.next(), parts.next()) else {
        return Err(Invalid::new(
            "hostKey",
            "must be `<algorithm> <base64-key>` (for example `ssh-ed25519 AAAA...`)",
        ));
    };
    let algo_ok = !algo.is_empty()
        && algo
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'@' | b'.'));
    let body_ok = !body.is_empty()
        && body
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='));
    if !algo_ok || !body_ok {
        return Err(Invalid::new(
            "hostKey",
            "must be `<algorithm> <base64-key>` (for example `ssh-ed25519 AAAA...`)",
        ));
    }
    Ok(format!("{algo} {body}"))
}

impl Spec for GitRepoSpec {
    fn admit(&mut self) -> Result<(), Invalid> {
        let url = self.url.trim();
        let scheme_ok = ["https://", "http://", "ssh://", "git://"]
            .iter()
            .any(|s| url.starts_with(s))
            || is_scp_ssh_url(url);
        if !scheme_ok
            || url.len() > 2000
            || url.starts_with('-')
            || url.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(Invalid::new(
                "url",
                "must be an https://, http://, ssh://, git:// or user@host:path repository URL",
            ));
        }
        self.url = url.to_owned();

        if let Some(r) = &mut self.r#ref {
            let trimmed = r.trim();
            if trimmed.is_empty()
                || trimmed.starts_with('-')
                || trimmed.len() > 255
                || !trimmed.chars().all(|c| c.is_ascii_graphic())
                || trimmed.contains("..")
            {
                return Err(Invalid::new(
                    "ref",
                    "must be a branch, tag, or commit SHA (no whitespace or `..`)",
                ));
            }
            *r = trimmed.to_owned();
        }

        if let Some(p) = &mut self.path {
            let trimmed = p.trim().trim_end_matches('/');
            if trimmed.is_empty() || trimmed == "." {
                self.path = None;
            } else if trimmed.starts_with('/')
                || trimmed.starts_with('-')
                || trimmed.split('/').any(|s| s == ".." || s == "." || s.is_empty())
                || trimmed.chars().any(char::is_control)
                || trimmed.len() > 512
            {
                return Err(Invalid::new(
                    "path",
                    "must be a relative path inside the repository, with no `..`",
                ));
            } else {
                *p = trimmed.to_owned();
            }
        }

        if self.interval_seconds < MIN_INTERVAL_SECONDS
            || self.interval_seconds > MAX_INTERVAL_SECONDS
        {
            return Err(Invalid::new(
                "intervalSeconds",
                format!(
                    "must be between {MIN_INTERVAL_SECONDS} and {MAX_INTERVAL_SECONDS} seconds"
                ),
            ));
        }

        if let Some(s) = &self.auth_secret {
            check_name("authSecret", s)?;
        }
        if let Some(s) = &self.webhook_secret {
            check_name("webhookSecret", s)?;
        }

        if let Some(hk) = &self.host_key {
            self.host_key = Some(check_host_key(hk)?);
        } else if is_ssh_url(&self.url) {
            return Err(Invalid::new(
                "hostKey",
                "SSH repository URLs require a pinned `hostKey` (for example `ssh-ed25519 AAAA...`)",
            ));
        }

        if let Some(req) = &mut self.sync_requested_at {
            let trimmed = req.trim();
            if trimmed.is_empty()
                || trimmed.len() > 128
                || trimmed.chars().any(char::is_control)
            {
                return Err(Invalid::new(
                    "syncRequestedAt",
                    "must be a non-empty single-line marker of at most 128 characters",
                ));
            }
            *req = trimmed.to_owned();
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Object, admit};

    fn git_repo(spec: serde_json::Value) -> Object {
        Object::new(Kind::GitRepo, "shop", "app", spec)
    }

    #[test]
    fn minimal_https_repo_admits_with_defaults() {
        let mut obj = git_repo(serde_json::json!({
            "url": "https://github.com/example/manifests.git"
        }));
        admit(&mut obj).unwrap();
        let spec: GitRepoSpec = serde_json::from_value(obj.spec).unwrap();
        assert_eq!(spec.interval_seconds, DEFAULT_INTERVAL_SECONDS);
        assert!(!spec.prune);
        assert!(!spec.suspend);
        assert_eq!(spec.path, None);
    }

    #[test]
    fn rejects_file_urls_and_path_traversal() {
        let mut file_url = git_repo(serde_json::json!({ "url": "file:///etc/passwd" }));
        assert!(admit(&mut file_url).is_err());

        let mut flag_url = git_repo(serde_json::json!({ "url": "--upload-pack=sh" }));
        assert!(admit(&mut flag_url).is_err());

        let mut bad_path = git_repo(serde_json::json!({
            "url": "https://example.com/repo.git",
            "path": "../secrets"
        }));
        assert!(admit(&mut bad_path).is_err());

        let mut bad_ref = git_repo(serde_json::json!({
            "url": "https://example.com/repo.git",
            "ref": "-malicious"
        }));
        assert!(admit(&mut bad_ref).is_err());
    }

    #[test]
    fn ssh_urls_require_pinned_host_key() {
        let mut no_key = git_repo(serde_json::json!({
            "url": "git@github.com:org/repo.git",
            "authSecret": "deploy-key"
        }));
        assert!(admit(&mut no_key).is_err());

        let mut with_key = git_repo(serde_json::json!({
            "url": "git@github.com:org/repo.git",
            "authSecret": "deploy-key",
            "hostKey": "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl"
        }));
        admit(&mut with_key).unwrap();
    }

    #[test]
    fn interval_bounds_and_path_normalisation() {
        let mut too_fast = git_repo(serde_json::json!({
            "url": "https://example.com/repo.git",
            "intervalSeconds": 5
        }));
        assert!(admit(&mut too_fast).is_err());

        let mut dot_path = git_repo(serde_json::json!({
            "url": "https://example.com/repo.git",
            "path": "deploy/prod/"
        }));
        admit(&mut dot_path).unwrap();
        let spec: GitRepoSpec = serde_json::from_value(dot_path.spec).unwrap();
        assert_eq!(spec.path.as_deref(), Some("deploy/prod"));

        let mut root_dot = git_repo(serde_json::json!({
            "url": "https://example.com/repo.git",
            "path": "."
        }));
        admit(&mut root_dot).unwrap();
        let spec: GitRepoSpec = serde_json::from_value(root_dot.spec).unwrap();
        assert_eq!(spec.path, None);
    }

    #[test]
    fn managed_kinds_exclude_cluster_and_privilege_escalation_kinds() {
        assert!(is_managed_kind(Kind::Service));
        assert!(is_managed_kind(Kind::Route));
        assert!(is_managed_kind(Kind::Config));
        assert!(is_managed_kind(Kind::Secret));
        assert!(!is_managed_kind(Kind::RoleBinding));
        assert!(!is_managed_kind(Kind::Namespace));
        assert!(!is_managed_kind(Kind::Node));
        assert!(!is_managed_kind(Kind::Task));
        assert!(!is_managed_kind(Kind::GitRepo));
        assert!(apply_order(Kind::Config) < apply_order(Kind::Service));
        assert!(apply_order(Kind::Service) < apply_order(Kind::Route));
        assert!(prune_order(Kind::Route) < prune_order(Kind::Service));
        assert!(prune_order(Kind::Service) < prune_order(Kind::Volume));
    }
}
