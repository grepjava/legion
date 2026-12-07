//! Built-in GitOps reconciliation (`GitRepo`, DESIGN.md §3.3, TODO.MD item 11).
//!
//! While this manager leads, [`run`] watches `Kind::GitRepo` objects and
//! reconciles each repository on its configured `intervalSeconds`, on spec
//! changes, and on manual or webhook triggers (`spec.syncRequestedAt`).
//!
//! Security boundaries:
//! - Every `GitRepo` is namespaced and can only manage allowed kinds
//!   ([`legion_api::git_repo::MANAGED_KINDS`]) within its own namespace.
//! - Cluster-scoped kinds, cross-namespace manifests, `RoleBinding`, `Task`,
//!   and nested `GitRepo` objects are refused before anything is applied.
//! - Credentials are read from namespace `Secret`s and never placed in argv,
//!   logs, status, or diffs; `Secret` values are redacted from `status.diff`.
//! - Pruning runs only after a clean fetch, parse, and apply, and only removes
//!   objects still labelled with `legion.gitops = <repo-name>`.

use std::collections::{BTreeSet, HashMap};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use legion_api::audit::{Actor, Target};
use legion_api::data::DataSpec;
use legion_api::git_repo::{
    GITOPS_REPO_LABEL, GitRepoPhase, GitRepoSpec, GitRepoStatus, MAX_HISTORY, ManagedObject,
    SyncRecord, apply_order, is_managed_kind, is_ssh_url, prune_order, short_commit, truncate_diff,
};
use legion_api::{Kind, Object, ObjectKey};
use legion_proto::v1::{ApplyRequest, ApplyResult};
use legion_store::{Command, Outcome, Precondition};
use ring::hmac;
use similar::TextDiff;
use tokio::process::Command as TokioCommand;
use tokio::sync::watch;

use crate::api::ApiService;
use crate::join::SYSTEM_NAMESPACE;

/// Maximum time allowed for a single `git` invocation (`ls-remote`, `clone`, `fetch`).
const GIT_TIMEOUT: Duration = Duration::from_secs(120);
/// Maximum number of `.yaml`/`.yml` files read from one repository path.
const MAX_MANIFEST_FILES: usize = 200;
/// Maximum total bytes of YAML manifests read from one repository path.
const MAX_MANIFEST_TOTAL_BYTES: usize = 4 * 1024 * 1024;
/// How often the leader loop wakes to check due intervals if no watch event fired.
const LOOP_TICK: Duration = Duration::from_secs(2);

/// Credentials resolved from `spec.authSecret` for one fetch.
#[derive(Debug, Clone)]
pub(crate) enum ResolvedAuth {
    None,
    Http { username: String, password: String },
    Ssh { private_key: Vec<u8> },
}

/// Parameters for fetching a Git repository.
#[derive(Debug, Clone)]
pub(crate) struct FetchConfig {
    pub url: String,
    pub r#ref: Option<String>,
    pub path: Option<String>,
    pub host_key: Option<String>,
    pub auth: ResolvedAuth,
}

/// Result of a full repository checkout: resolved commit SHA and sorted
/// `(relative_path, yaml_content)` files under `spec.path`.
#[derive(Debug, Clone)]
pub(crate) struct FetchedRepo {
    pub commit: String,
    pub files: Vec<(String, String)>,
}

/// Abstraction over Git transport so unit and API tests can supply fake
/// repositories without network access while production uses [`CliGitFetcher`].
pub(crate) trait GitFetcher: Send + Sync {
    fn ls_remote<'a>(
        &'a self,
        cfg: &'a FetchConfig,
    ) -> Pin<Box<dyn Future<Output = Result<Option<String>, String>> + Send + 'a>>;

    fn fetch<'a>(
        &'a self,
        cfg: &'a FetchConfig,
    ) -> Pin<Box<dyn Future<Output = Result<FetchedRepo, String>> + Send + 'a>>;
}

/// Production Git fetcher backed by the system `git` binary.
#[derive(Default)]
pub(crate) struct CliGitFetcher;

/// Removes its directory on drop so temporary keys and clones never linger.
struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Result<Self, String> {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let pid = std::process::id();
        let dir = std::env::temp_dir().join(format!("legion-gitops-{prefix}-{pid}-{seq}"));
        std::fs::create_dir_all(&dir).map_err(|e| format!("creating temp dir: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
        }
        Ok(TempDir(dir))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn looks_like_commit_sha(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Extract `(host, port)` from an SSH URL (`ssh://[user@]host[:port]/...` or `user@host:path`).
fn ssh_host_port(url: &str) -> Option<(String, u16)> {
    if let Some(rest) = url.strip_prefix("ssh://") {
        let authority = rest.split('/').next()?;
        let host_port = authority.rsplit('@').next().unwrap_or(authority);
        if let Some(bracketed) = host_port.strip_prefix('[') {
            let (host, tail) = bracketed.split_once(']')?;
            let port = tail
                .strip_prefix(':')
                .and_then(|p| p.parse().ok())
                .unwrap_or(22);
            return Some((host.to_owned(), port));
        }
        if let Some((host, port_str)) = host_port.rsplit_once(':')
            && let Ok(port) = port_str.parse::<u16>()
        {
            return Some((host.to_owned(), port));
        }
        return Some((host_port.to_owned(), 22));
    }
    let (user_host, _) = url.split_once(':')?;
    let (_, host) = user_host.split_once('@')?;
    Some((host.to_owned(), 22))
}

/// Configure `cmd` with isolated environment, SSH pinned host key, or HTTP askpass.
fn configure_git_cmd(
    cmd: &mut TokioCommand,
    cfg: &FetchConfig,
    auth_dir: &Path,
) -> Result<(), String> {
    cmd.kill_on_drop(true)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("LC_ALL", "C");

    if is_ssh_url(&cfg.url) {
        let host_key = cfg
            .host_key
            .as_deref()
            .ok_or_else(|| "SSH URL requires `hostKey`".to_owned())?;
        let (host, port) = ssh_host_port(&cfg.url)
            .ok_or_else(|| format!("cannot parse SSH host from {}", cfg.url))?;
        let known_hosts = auth_dir.join("known_hosts");
        let host_entry = if port == 22 {
            host
        } else {
            format!("[{host}]:{port}")
        };
        std::fs::write(&known_hosts, format!("{host_entry} {host_key}\n"))
            .map_err(|e| format!("writing known_hosts: {e}"))?;

        let mut ssh_cmd = format!(
            "ssh -o BatchMode=yes -o IdentitiesOnly=yes -o StrictHostKeyChecking=yes -o UserKnownHostsFile={}",
            shell_quote(&known_hosts.to_string_lossy())
        );
        if let ResolvedAuth::Ssh { private_key } = &cfg.auth {
            let key_path = auth_dir.join("id_key");
            std::fs::write(&key_path, private_key)
                .map_err(|e| format!("writing SSH private key: {e}"))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600))
                    .map_err(|e| format!("chmod SSH key: {e}"))?;
            }
            ssh_cmd.push_str(" -i ");
            ssh_cmd.push_str(&shell_quote(&key_path.to_string_lossy()));
        }
        cmd.env("GIT_SSH_COMMAND", ssh_cmd);
    } else if let ResolvedAuth::Http { username, password } = &cfg.auth {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let askpass = auth_dir.join("askpass.sh");
            std::fs::write(
                &askpass,
                "#!/bin/sh\ncase \"$1\" in\n  *Username*|*username*) printf '%s\\n' \"$LEGION_GIT_USER\" ;;\n  *) printf '%s\\n' \"$LEGION_GIT_PASS\" ;;\nesac\n",
            )
            .map_err(|e| format!("writing GIT_ASKPASS helper: {e}"))?;
            std::fs::set_permissions(&askpass, std::fs::Permissions::from_mode(0o700))
                .map_err(|e| format!("chmod GIT_ASKPASS: {e}"))?;
            cmd.env("GIT_ASKPASS", &askpass);
        }
        #[cfg(windows)]
        {
            let askpass = auth_dir.join("askpass.cmd");
            std::fs::write(
                &askpass,
                "@echo off\r\necho %~1 | findstr /i \"username\" >nul\r\nif %errorlevel%==0 (\r\n  echo %LEGION_GIT_USER%\r\n) else (\r\n  echo %LEGION_GIT_PASS%\r\n)\r\n",
            )
            .map_err(|e| format!("writing GIT_ASKPASS helper: {e}"))?;
            cmd.env("GIT_ASKPASS", &askpass);
        }
        cmd.env("LEGION_GIT_USER", username)
            .env("LEGION_GIT_PASS", password);
    }

    Ok(())
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\"'\"'"))
}

async fn run_git(
    args: &[&str],
    cwd: Option<&Path>,
    cfg: &FetchConfig,
    auth_dir: &Path,
) -> Result<String, String> {
    let mut cmd = TokioCommand::new("git");
    cmd.args(args);
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    configure_git_cmd(&mut cmd, cfg, auth_dir)?;
    let out = tokio::time::timeout(GIT_TIMEOUT, cmd.output())
        .await
        .map_err(|_| {
            format!(
                "git {} timed out after {}s",
                args.first().copied().unwrap_or(""),
                GIT_TIMEOUT.as_secs()
            )
        })?
        .map_err(|e| format!("running git: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        let detail = if stderr.is_empty() {
            format!("exit {}", out.status)
        } else {
            stderr.lines().take(5).collect::<Vec<_>>().join("; ")
        };
        return Err(format!(
            "git {} failed: {detail}",
            args.first().copied().unwrap_or("")
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Resolve `rel` inside `repo_root`, rejecting any `..` or symlink that escapes `repo_root`.
fn confined_path(repo_root: &Path, rel: Option<&str>) -> Result<PathBuf, String> {
    let root =
        std::fs::canonicalize(repo_root).map_err(|e| format!("canonicalizing repo root: {e}"))?;
    let target = match rel {
        Some(p) if !p.is_empty() => root.join(p),
        _ => return Ok(root),
    };
    let canonical = std::fs::canonicalize(&target)
        .map_err(|e| format!("path {:?} not found in repository: {e}", rel.unwrap_or(".")))?;
    if !canonical.starts_with(&root) {
        return Err(format!(
            "path {:?} escapes repository root via symlink",
            rel.unwrap_or(".")
        ));
    }
    Ok(canonical)
}

/// Walk YAML files under `target` (confined within `repo_root`), sorted deterministically.
fn collect_yaml_files(
    repo_root: &Path,
    rel: Option<&str>,
) -> Result<Vec<(String, String)>, String> {
    let root =
        std::fs::canonicalize(repo_root).map_err(|e| format!("canonicalizing repo root: {e}"))?;
    let target = confined_path(repo_root, rel)?;
    let mut files = Vec::new();
    let mut total_bytes: usize = 0;

    if target.is_file() {
        let meta = std::fs::metadata(&target).map_err(|e| format!("stat manifest: {e}"))?;
        if meta.len() as usize > MAX_MANIFEST_TOTAL_BYTES {
            return Err(format!(
                "manifest file exceeds {MAX_MANIFEST_TOTAL_BYTES}-byte limit"
            ));
        }
        let rel_name = target
            .strip_prefix(&root)
            .unwrap_or(&target)
            .to_string_lossy()
            .replace('\\', "/");
        let text =
            std::fs::read_to_string(&target).map_err(|e| format!("reading {rel_name}: {e}"))?;
        files.push((rel_name, text));
        return Ok(files);
    }

    let mut stack = vec![target];
    while let Some(dir) = stack.pop() {
        let mut entries: Vec<_> = std::fs::read_dir(&dir)
            .map_err(|e| format!("reading directory: {e}"))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("listing directory: {e}"))?;
        entries.sort_by_key(|e| e.file_name());

        for entry in entries {
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if name_str == ".git" || name_str.starts_with('.') {
                continue;
            }
            let path = entry.path();
            let canonical =
                std::fs::canonicalize(&path).map_err(|e| format!("resolving {}: {e}", name_str))?;
            if !canonical.starts_with(&root) {
                return Err(format!("symlink {} escapes repository root", name_str));
            }
            if canonical.is_dir() {
                stack.push(canonical);
            } else if canonical.is_file() {
                let is_yaml = canonical
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| {
                        e.eq_ignore_ascii_case("yaml") || e.eq_ignore_ascii_case("yml")
                    });
                if !is_yaml {
                    continue;
                }
                if files.len() >= MAX_MANIFEST_FILES {
                    return Err(format!(
                        "repository path has more than {MAX_MANIFEST_FILES} YAML files"
                    ));
                }
                let meta =
                    std::fs::metadata(&canonical).map_err(|e| format!("stat {}: {e}", name_str))?;
                total_bytes = total_bytes.saturating_add(meta.len() as usize);
                if total_bytes > MAX_MANIFEST_TOTAL_BYTES {
                    return Err(format!(
                        "manifests exceed {MAX_MANIFEST_TOTAL_BYTES}-byte limit"
                    ));
                }
                let rel_name = canonical
                    .strip_prefix(&root)
                    .unwrap_or(&canonical)
                    .to_string_lossy()
                    .replace('\\', "/");
                let text = std::fs::read_to_string(&canonical)
                    .map_err(|e| format!("reading {rel_name}: {e}"))?;
                files.push((rel_name, text));
            }
        }
    }

    files.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(files)
}

impl GitFetcher for CliGitFetcher {
    fn ls_remote<'a>(
        &'a self,
        cfg: &'a FetchConfig,
    ) -> Pin<Box<dyn Future<Output = Result<Option<String>, String>> + Send + 'a>> {
        Box::pin(async move {
            if let Some(r) = &cfg.r#ref
                && looks_like_commit_sha(r)
            {
                return Ok(Some(r.to_ascii_lowercase()));
            }
            let tmp = TempDir::new("ls")?;
            let target_ref = cfg.r#ref.as_deref().unwrap_or("HEAD");
            let stdout = run_git(
                &["ls-remote", "--", &cfg.url, target_ref],
                None,
                cfg,
                tmp.path(),
            )
            .await?;
            // Prefer exact ref match (or HEAD), falling back to the first returned SHA.
            let mut first = None;
            let heads = format!("refs/heads/{target_ref}");
            let tags = format!("refs/tags/{target_ref}");
            let peeled = format!("refs/tags/{target_ref}^{{}}");
            let mut exact = None;
            for line in stdout.lines() {
                let mut parts = line.split_whitespace();
                let (Some(sha), Some(refname)) = (parts.next(), parts.next()) else {
                    continue;
                };
                if first.is_none() {
                    first = Some(sha.to_owned());
                }
                if refname == peeled || refname == heads || refname == tags || refname == target_ref
                {
                    exact = Some(sha.to_owned());
                }
            }
            Ok(exact.or(first))
        })
    }

    fn fetch<'a>(
        &'a self,
        cfg: &'a FetchConfig,
    ) -> Pin<Box<dyn Future<Output = Result<FetchedRepo, String>> + Send + 'a>> {
        Box::pin(async move {
            let tmp = TempDir::new("fetch")?;
            let auth_dir = tmp.path().join("auth");
            let work_dir = tmp.path().join("repo");
            std::fs::create_dir_all(&auth_dir).map_err(|e| format!("mkdir auth: {e}"))?;
            std::fs::create_dir_all(&work_dir).map_err(|e| format!("mkdir repo: {e}"))?;
            let work_str = work_dir.to_string_lossy().into_owned();

            let mut cloned = false;
            if let Some(r) = &cfg.r#ref {
                if !looks_like_commit_sha(r)
                    && run_git(
                        &[
                            "clone",
                            "--depth",
                            "1",
                            "--single-branch",
                            "--branch",
                            r,
                            "--",
                            &cfg.url,
                            &work_str,
                        ],
                        None,
                        cfg,
                        &auth_dir,
                    )
                    .await
                    .is_ok()
                {
                    cloned = true;
                }
                if !cloned {
                    // Fallback for raw commit SHAs, custom refs, or dumb HTTP servers
                    // that do not support `--depth 1`.
                    let _ = std::fs::remove_dir_all(&work_dir);
                    std::fs::create_dir_all(&work_dir).map_err(|e| format!("mkdir repo: {e}"))?;
                    run_git(&["init", "--quiet"], Some(&work_dir), cfg, &auth_dir).await?;
                    run_git(
                        &["remote", "add", "origin", "--", &cfg.url],
                        Some(&work_dir),
                        cfg,
                        &auth_dir,
                    )
                    .await?;
                    if run_git(
                        &["fetch", "--depth", "1", "origin", r],
                        Some(&work_dir),
                        cfg,
                        &auth_dir,
                    )
                    .await
                    .is_ok()
                    {
                        run_git(
                            &["checkout", "--quiet", "--detach", "FETCH_HEAD"],
                            Some(&work_dir),
                            cfg,
                            &auth_dir,
                        )
                        .await?;
                    } else {
                        // Full fetch fallback (dumb HTTP or unadvertised commit SHA).
                        if run_git(
                            &["fetch", "--no-tags", "origin", r],
                            Some(&work_dir),
                            cfg,
                            &auth_dir,
                        )
                        .await
                        .is_ok()
                        {
                            run_git(
                                &["checkout", "--quiet", "--detach", "FETCH_HEAD"],
                                Some(&work_dir),
                                cfg,
                                &auth_dir,
                            )
                            .await?;
                        } else {
                            run_git(&["fetch", "origin"], Some(&work_dir), cfg, &auth_dir).await?;
                            run_git(
                                &["checkout", "--quiet", "--detach", r],
                                Some(&work_dir),
                                cfg,
                                &auth_dir,
                            )
                            .await?;
                        }
                    }
                }
            } else if run_git(
                &[
                    "clone",
                    "--depth",
                    "1",
                    "--single-branch",
                    "--",
                    &cfg.url,
                    &work_str,
                ],
                None,
                cfg,
                &auth_dir,
            )
            .await
            .is_err()
            {
                let _ = std::fs::remove_dir_all(&work_dir);
                std::fs::create_dir_all(&work_dir).map_err(|e| format!("mkdir repo: {e}"))?;
                run_git(&["clone", "--", &cfg.url, &work_str], None, cfg, &auth_dir).await?;
            }

            let commit = run_git(&["rev-parse", "HEAD"], Some(&work_dir), cfg, &auth_dir)
                .await?
                .trim()
                .to_owned();
            let files = collect_yaml_files(&work_dir, cfg.path.as_deref())?;
            Ok(FetchedRepo { commit, files })
        })
    }
}

/// Parse all YAML files from a fetched repository, enforce namespace and kind
/// containment, stamp `legion.gitops = <repo>`, admit every object, and sort
/// in dependency apply order.
pub(crate) fn parse_and_validate_manifests(
    files: &[(String, String)],
    repo_ns: &str,
    repo_name: &str,
) -> Result<Vec<Object>, String> {
    let mut objects = Vec::new();
    let mut seen: BTreeSet<(Kind, String)> = BTreeSet::new();

    for (rel_path, content) in files {
        let parsed =
            legion_api::manifest::parse(content).map_err(|e| format!("{rel_path}: {e}"))?;
        for mut obj in parsed {
            if obj.kind.is_cluster_scoped() {
                return Err(format!(
                    "{rel_path}: {} {:?} is cluster-scoped and cannot be managed by GitRepo {repo_ns}/{repo_name}",
                    obj.kind, obj.metadata.name
                ));
            }
            if !is_managed_kind(obj.kind) {
                return Err(format!(
                    "{rel_path}: {} {:?} cannot be managed by GitRepo (disallowed kind)",
                    obj.kind, obj.metadata.name
                ));
            }
            if obj.metadata.namespace.is_empty() {
                obj.metadata.namespace = repo_ns.to_owned();
            } else if obj.metadata.namespace != repo_ns {
                return Err(format!(
                    "{rel_path}: {}/{}/{} is in namespace {:?}, but GitRepo {repo_ns}/{repo_name} may only manage namespace {:?}",
                    obj.kind,
                    obj.metadata.namespace,
                    obj.metadata.name,
                    obj.metadata.namespace,
                    repo_ns
                ));
            }
            if obj.metadata.namespace == SYSTEM_NAMESPACE {
                return Err(format!(
                    "{rel_path}: cannot manage objects in {SYSTEM_NAMESPACE}"
                ));
            }
            if !seen.insert((obj.kind, obj.metadata.name.clone())) {
                return Err(format!(
                    "{rel_path}: duplicate object {}/{}/{}",
                    obj.kind, obj.metadata.namespace, obj.metadata.name
                ));
            }
            obj.metadata
                .labels
                .insert(GITOPS_REPO_LABEL.to_owned(), repo_name.to_owned());
            legion_api::admit(&mut obj)
                .map_err(|e| format!("{rel_path}: {}/{}: {e}", obj.kind, obj.metadata.name))?;
            objects.push(obj);
        }
    }

    objects.sort_by(|a, b| {
        (apply_order(a.kind), &a.metadata.name).cmp(&(apply_order(b.kind), &b.metadata.name))
    });
    Ok(objects)
}

/// Resolve `spec.authSecret` in the GitRepo's own namespace.
fn resolve_auth(api: &ApiService, ns: &str, spec: &GitRepoSpec) -> Result<ResolvedAuth, String> {
    let Some(secret_name) = &spec.auth_secret else {
        return Ok(ResolvedAuth::None);
    };
    let key = ObjectKey::new(Kind::Secret, ns, secret_name);
    let obj = api
        .store
        .get(&key)
        .map_err(|e| format!("reading authSecret {secret_name}: {e}"))?
        .ok_or_else(|| format!("authSecret {ns}/{secret_name} not found"))?;
    let data: DataSpec = serde_json::from_value(obj.spec)
        .map_err(|e| format!("decoding authSecret {secret_name}: {e}"))?;
    let bytes = data
        .bytes()
        .map_err(|e| format!("decoding authSecret {secret_name}: {e}"))?;
    if is_ssh_url(&spec.url) {
        return Ok(ResolvedAuth::Ssh { private_key: bytes });
    }
    let text = String::from_utf8(bytes)
        .map_err(|_| format!("authSecret {secret_name} must be UTF-8 for HTTP(S) auth"))?;
    let trimmed = text.trim_end_matches(&['\r', '\n'][..]);
    if trimmed.is_empty() {
        return Err(format!("authSecret {secret_name} is empty"));
    }
    let (username, password) = match trimmed.split_once(':') {
        Some((u, p)) => (u.to_owned(), p.to_owned()),
        None => ("x-access-token".to_owned(), trimmed.to_owned()),
    };
    Ok(ResolvedAuth::Http { username, password })
}

/// Render an object for unified diff display, redacting `Secret` payloads so no
/// secret values ever enter `GitRepoStatus.diff`.
fn diff_yaml(o: &Object) -> String {
    if o.kind == Kind::Secret {
        let mut redacted = o.clone();
        let mut spec = serde_json::Map::new();
        spec.insert("data".to_owned(), serde_json::json!("<redacted>"));
        if let Some(ext) = o.spec.get("external") {
            spec.insert("external".to_owned(), ext.clone());
        }
        redacted.spec = serde_json::Value::Object(spec);
        return legion_api::manifest::yaml(&redacted);
    }
    legion_api::manifest::yaml(o)
}

fn unified_diff(label: &str, before: &str, after: &str) -> String {
    let diff = TextDiff::from_lines(before, after);
    let mut out = String::new();
    for hunk in diff
        .unified_diff()
        .context_radius(2)
        .header(&format!("a/{label}"), &format!("b/{label}"))
        .to_string()
        .lines()
    {
        out.push_str(hunk);
        out.push('\n');
    }
    out
}

/// Cached last-fetched desired state for one `GitRepo` so unchanged commits can
/// detect and heal out-of-band drift without re-cloning on every poll.
struct CachedSync {
    generation: u64,
    commit: String,
    desired: Vec<Object>,
}

/// Reconciler state kept in memory on the leader.
#[derive(Default)]
pub(crate) struct ReconcilerState {
    cache: HashMap<ObjectKey, CachedSync>,
    next_poll: HashMap<ObjectKey, Instant>,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// Write `status` to `GitRepo` via CAS (preserving any concurrent spec edits).
async fn write_status(
    api: &ApiService,
    key: &ObjectKey,
    status: &GitRepoStatus,
) -> Result<(), String> {
    let status_val = serde_json::to_value(status).map_err(|e| e.to_string())?;
    for _ in 0..5 {
        let Some(mut cur) = api.store.get(key).map_err(|e| e.to_string())? else {
            return Ok(());
        };
        if cur.status == status_val {
            return Ok(());
        }
        let ver = cur.metadata.version;
        cur.status = status_val.clone();
        match api
            .write(Command::Put {
                object: cur,
                precondition: Precondition::Version(ver),
            })
            .await
        {
            Ok(Outcome::Written(_)) => return Ok(()),
            Ok(Outcome::Conflict { .. }) => continue,
            Ok(other) => return Err(format!("unexpected store outcome {other:?}")),
            Err(e) => return Err(e.message().to_owned()),
        }
    }
    Err(format!("{key}: status update conflicted"))
}

fn push_history(history: &mut Vec<SyncRecord>, record: SyncRecord) {
    history.insert(0, record);
    history.truncate(MAX_HISTORY);
}

/// Reconcile one `GitRepo` object using `fetcher`.
pub(crate) async fn reconcile_one(
    api: &ApiService,
    fetcher: &dyn GitFetcher,
    state: &mut ReconcilerState,
    repo_obj: &Object,
) -> Result<(), String> {
    let key = repo_obj.key();
    let ns = &repo_obj.metadata.namespace;
    let name = &repo_obj.metadata.name;
    let generation = repo_obj.metadata.generation;
    let spec: GitRepoSpec = serde_json::from_value(repo_obj.spec.clone())
        .map_err(|e| format!("bad GitRepo spec: {e}"))?;
    let prev: GitRepoStatus = serde_json::from_value(repo_obj.status.clone()).unwrap_or_default();
    let poll_interval = Duration::from_secs(spec.interval_seconds);

    if spec.suspend {
        state.next_poll.remove(&key);
        if prev.phase != GitRepoPhase::Suspended {
            let mut next = prev;
            next.phase = GitRepoPhase::Suspended;
            next.message = "reconciliation suspended".to_owned();
            write_status(api, &key, &next).await?;
        }
        return Ok(());
    }

    let forced = spec.sync_requested_at != prev.observed_sync_request
        || generation != prev.observed_generation;

    let auth = match resolve_auth(api, ns, &spec) {
        Ok(a) => a,
        Err(msg) => {
            state
                .next_poll
                .insert(key.clone(), Instant::now() + poll_interval);
            return record_failure(api, &key, prev, generation, &spec, "", msg).await;
        }
    };
    let cfg = FetchConfig {
        url: spec.url.clone(),
        r#ref: spec.r#ref.clone(),
        path: spec.path.clone(),
        host_key: spec.host_key.clone(),
        auth,
    };

    // Fast path: if we already have cached desired objects for this generation and
    // commit, check remote HEAD with `ls-remote` first. If unchanged, skip full
    // checkout and just verify/heal any out-of-band drift in the store.
    let cached_hit = state.cache.get(&key).filter(|c| {
        c.generation == generation && c.commit == prev.commit && !prev.commit.is_empty()
    });

    let (commit, desired, from_cache) = if let Some(cached) = cached_hit
        && !forced
        && prev.phase == GitRepoPhase::Synced
    {
        match fetcher.ls_remote(&cfg).await {
            Ok(Some(remote_sha)) if remote_sha == cached.commit => {
                (cached.commit.clone(), cached.desired.clone(), true)
            }
            Ok(_) => match fetch_and_parse(fetcher, &cfg, ns, name).await {
                Ok((c, objs)) => (c, objs, false),
                Err((attempted, msg)) => {
                    state
                        .next_poll
                        .insert(key.clone(), Instant::now() + poll_interval);
                    return record_failure(api, &key, prev, generation, &spec, &attempted, msg)
                        .await;
                }
            },
            Err(msg) => {
                state
                    .next_poll
                    .insert(key.clone(), Instant::now() + poll_interval);
                let last_commit = prev.commit.clone();
                return record_failure(api, &key, prev, generation, &spec, &last_commit, msg).await;
            }
        }
    } else {
        // Show Syncing briefly when doing a full fetch.
        if prev.phase != GitRepoPhase::Syncing {
            let mut syncing = prev.clone();
            syncing.phase = GitRepoPhase::Syncing;
            syncing.message = "fetching repository".to_owned();
            let _ = write_status(api, &key, &syncing).await;
        }
        match fetch_and_parse(fetcher, &cfg, ns, name).await {
            Ok((c, objs)) => (c, objs, false),
            Err((attempted, msg)) => {
                state
                    .next_poll
                    .insert(key.clone(), Instant::now() + poll_interval);
                return record_failure(api, &key, prev, generation, &spec, &attempted, msg).await;
            }
        }
    };

    // Apply desired objects and track diffs / errors.
    let actor = Actor {
        kind: "gitrepo".to_owned(),
        name: format!("{ns}/{name}"),
    };
    let mut managed = Vec::with_capacity(desired.len());
    let mut desired_set: BTreeSet<(Kind, String)> = BTreeSet::new();
    let mut created: u32 = 0;
    let mut updated: u32 = 0;
    let mut diff_buf = String::new();
    let mut errors = Vec::new();

    for obj in &desired {
        desired_set.insert((obj.kind, obj.metadata.name.clone()));
        let obj_key = obj.key();
        let before = match api.store.get(&obj_key) {
            Ok(b) => b,
            Err(e) => {
                let msg = format!("{obj_key}: store error: {e}");
                errors.push(msg.clone());
                managed.push(ManagedObject {
                    kind: obj.kind,
                    name: obj.metadata.name.clone(),
                    state: "failed".to_owned(),
                    message: msg,
                });
                continue;
            }
        };

        // Conflict guard: never overwrite an object owned by another GitRepo.
        if let Some(cur) = &before
            && let Some(owner) = cur.metadata.labels.get(GITOPS_REPO_LABEL)
            && owner != name
        {
            let msg = format!("{obj_key}: already managed by GitRepo {owner:?}");
            errors.push(msg.clone());
            managed.push(ManagedObject {
                kind: obj.kind,
                name: obj.metadata.name.clone(),
                state: "failed".to_owned(),
                message: msg,
            });
            continue;
        }

        let res = api
            .apply_local(ApplyRequest {
                object: Some(obj.into()),
                dry_run: false,
                expected_version: None,
            })
            .await;

        match res {
            Ok(resp) => {
                let outcome = ApplyResult::try_from(resp.result).unwrap_or(ApplyResult::Unchanged);
                let st = match outcome {
                    ApplyResult::Created => {
                        created += 1;
                        let label = format!("{}/{}", obj.kind, obj.metadata.name);
                        diff_buf.push_str(&unified_diff(&label, "", &diff_yaml(obj)));
                        api.audit.record(
                            actor.clone(),
                            "apply",
                            Target {
                                kind: obj.kind.to_string(),
                                namespace: ns.clone(),
                                name: obj.metadata.name.clone(),
                            },
                            &Ok(()),
                        );
                        "created"
                    }
                    ApplyResult::Updated => {
                        updated += 1;
                        let before_y = before.as_ref().map(diff_yaml).unwrap_or_default();
                        let label = format!("{}/{}", obj.kind, obj.metadata.name);
                        diff_buf.push_str(&unified_diff(&label, &before_y, &diff_yaml(obj)));
                        api.audit.record(
                            actor.clone(),
                            "apply",
                            Target {
                                kind: obj.kind.to_string(),
                                namespace: ns.clone(),
                                name: obj.metadata.name.clone(),
                            },
                            &Ok(()),
                        );
                        "updated"
                    }
                    ApplyResult::Unchanged | ApplyResult::Unspecified => "unchanged",
                };
                managed.push(ManagedObject {
                    kind: obj.kind,
                    name: obj.metadata.name.clone(),
                    state: st.to_owned(),
                    message: String::new(),
                });
            }
            Err(status) => {
                api.audit.record::<()>(
                    actor.clone(),
                    "apply",
                    Target {
                        kind: obj.kind.to_string(),
                        namespace: ns.clone(),
                        name: obj.metadata.name.clone(),
                    },
                    &Err(status.clone()),
                );
                let msg = format!("{obj_key}: {}", status.message());
                errors.push(msg.clone());
                managed.push(ManagedObject {
                    kind: obj.kind,
                    name: obj.metadata.name.clone(),
                    state: "failed".to_owned(),
                    message: status.message().to_owned(),
                });
            }
        }
    }

    // Safe pruning: only when prune=true and every desired manifest applied cleanly.
    let mut pruned: u32 = 0;
    if spec.prune && errors.is_empty() {
        let mut stale: Vec<(Kind, String)> = prev
            .managed
            .iter()
            .filter(|m| !desired_set.contains(&(m.kind, m.name.clone())))
            .map(|m| (m.kind, m.name.clone()))
            .collect();
        stale.sort_by(|a, b| (prune_order(a.0), &a.1).cmp(&(prune_order(b.0), &b.1)));

        for (kind, obj_name) in stale {
            let obj_key = ObjectKey::new(kind, ns, &obj_name);
            let Ok(Some(cur)) = api.store.get(&obj_key) else {
                continue;
            };
            // Only prune if still owned by this GitRepo.
            if cur
                .metadata
                .labels
                .get(GITOPS_REPO_LABEL)
                .map(String::as_str)
                != Some(name.as_str())
            {
                continue;
            }
            let del = api.delete_key(&obj_key, Some(cur.metadata.version)).await;
            api.audit.record(
                actor.clone(),
                "delete",
                Target {
                    kind: kind.to_string(),
                    namespace: ns.clone(),
                    name: obj_name.clone(),
                },
                &del,
            );
            match del {
                Ok(_) => {
                    pruned += 1;
                    let label = format!("{kind}/{obj_name}");
                    diff_buf.push_str(&unified_diff(&label, &diff_yaml(&cur), ""));
                }
                Err(status) if status.code() == tonic::Code::NotFound => {}
                Err(status) => {
                    let msg = format!("pruning {obj_key}: {}", status.message());
                    errors.push(msg.clone());
                    // Keep it in managed so the next reconcile retries pruning.
                    managed.push(ManagedObject {
                        kind,
                        name: obj_name,
                        state: "failed".to_owned(),
                        message: msg,
                    });
                }
            }
        }
    }

    state.cache.insert(
        key.clone(),
        CachedSync {
            generation,
            commit: commit.clone(),
            desired,
        },
    );
    state
        .next_poll
        .insert(key.clone(), Instant::now() + poll_interval);

    let ts = now_ms();
    let changed_any = created > 0 || updated > 0 || pruned > 0;
    let commit_changed = commit != prev.commit;
    let healed = from_cache && changed_any;

    // Fast-path no-op: commit unchanged, no drift, no error, and no forced request.
    if from_cache
        && !changed_any
        && errors.is_empty()
        && !forced
        && prev.phase == GitRepoPhase::Synced
    {
        let mut next = prev;
        next.last_sync_ms = Some(ts);
        return write_status(api, &key, &next).await;
    }

    let mut next = prev;
    next.attempted_commit = commit.clone();
    next.last_sync_ms = Some(ts);
    next.observed_sync_request = spec.sync_requested_at.clone();
    next.observed_generation = generation;
    next.managed = managed;

    if errors.is_empty() {
        next.phase = GitRepoPhase::Synced;
        next.commit = commit.clone();
        next.last_success_ms = Some(ts);
        let summary = if healed {
            format!(
                "healed drift at {} (+{created} ~{updated} -{pruned})",
                short_commit(&commit)
            )
        } else if changed_any {
            format!(
                "synced {} (+{created} ~{updated} -{pruned})",
                short_commit(&commit)
            )
        } else {
            format!(
                "in sync at {} ({} object{})",
                short_commit(&commit),
                next.managed.len(),
                if next.managed.len() == 1 { "" } else { "s" }
            )
        };
        next.message = summary.clone();
        if !diff_buf.is_empty() {
            next.diff = truncate_diff(&diff_buf);
        } else if commit_changed || forced {
            next.diff.clear();
        }
        if changed_any || commit_changed || forced || next.history.is_empty() {
            push_history(
                &mut next.history,
                SyncRecord {
                    at_ms: ts,
                    commit,
                    outcome: if healed {
                        "healed".to_owned()
                    } else if changed_any {
                        "synced".to_owned()
                    } else {
                        "unchanged".to_owned()
                    },
                    created,
                    updated,
                    pruned,
                    message: summary,
                },
            );
        }
    } else {
        let err_msg = errors.join("; ");
        next.phase = GitRepoPhase::Failed;
        next.message = err_msg.clone();
        if !diff_buf.is_empty() {
            next.diff = truncate_diff(&diff_buf);
        }
        push_history(
            &mut next.history,
            SyncRecord {
                at_ms: ts,
                commit,
                outcome: "failed".to_owned(),
                created,
                updated,
                pruned,
                message: err_msg,
            },
        );
    }

    write_status(api, &key, &next).await
}

async fn fetch_and_parse(
    fetcher: &dyn GitFetcher,
    cfg: &FetchConfig,
    ns: &str,
    name: &str,
) -> Result<(String, Vec<Object>), (String, String)> {
    let fetched = fetcher.fetch(cfg).await.map_err(|e| (String::new(), e))?;
    let objects = parse_and_validate_manifests(&fetched.files, ns, name)
        .map_err(|e| (fetched.commit.clone(), e))?;
    Ok((fetched.commit, objects))
}

async fn record_failure(
    api: &ApiService,
    key: &ObjectKey,
    mut status: GitRepoStatus,
    generation: u64,
    spec: &GitRepoSpec,
    attempted_commit: &str,
    msg: String,
) -> Result<(), String> {
    let ts = now_ms();
    status.phase = GitRepoPhase::Failed;
    if !attempted_commit.is_empty() {
        status.attempted_commit = attempted_commit.to_owned();
    }
    status.last_sync_ms = Some(ts);
    status.observed_sync_request = spec.sync_requested_at.clone();
    status.observed_generation = generation;
    status.message = msg.clone();
    push_history(
        &mut status.history,
        SyncRecord {
            at_ms: ts,
            commit: attempted_commit.to_owned(),
            outcome: "failed".to_owned(),
            created: 0,
            updated: 0,
            pruned: 0,
            message: msg,
        },
    );
    write_status(api, key, &status).await
}

/// Leader-only GitOps reconciliation loop, supervised by `Manager::serve`.
pub(crate) async fn run(api: ApiService, closing: watch::Receiver<bool>) {
    let fetcher: Arc<dyn GitFetcher> = Arc::new(CliGitFetcher);
    crate::controller::while_leading(&api.store, api.id, closing, "gitops", || {
        let api = api.clone();
        let fetcher = fetcher.clone();
        async move { lead(api, fetcher).await }
    })
    .await;
}

async fn lead(api: ApiService, fetcher: Arc<dyn GitFetcher>) {
    let mut state = ReconcilerState::default();
    loop {
        let from = match api.store.applied_version() {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!("gitops: reading store version: {e}");
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
        };
        reconcile_due(&api, fetcher.as_ref(), &mut state).await;

        let mut watcher = match api.store.watch(from, Some(Kind::GitRepo)) {
            Ok(w) => w,
            Err(_) => {
                tokio::time::sleep(LOOP_TICK).await;
                continue;
            }
        };
        tokio::select! {
            ev = watcher.next() => {
                if ev.is_ok() {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
            _ = tokio::time::sleep(LOOP_TICK) => {}
        }
    }
}

async fn reconcile_due(api: &ApiService, fetcher: &dyn GitFetcher, state: &mut ReconcilerState) {
    let repos = match api.store.list(Kind::GitRepo, None) {
        Ok(list) => list.objects,
        Err(e) => {
            tracing::warn!("gitops: listing GitRepos: {e}");
            return;
        }
    };

    // Prune in-memory cache entries for deleted GitRepos.
    let live: BTreeSet<ObjectKey> = repos.iter().map(Object::key).collect();
    state.cache.retain(|k, _| live.contains(k));
    state.next_poll.retain(|k, _| live.contains(k));

    let now = Instant::now();
    for repo in repos {
        let key = repo.key();
        let spec: GitRepoSpec = match serde_json::from_value(repo.spec.clone()) {
            Ok(s) => s,
            Err(_) => continue,
        };
        let status: GitRepoStatus = serde_json::from_value(repo.status.clone()).unwrap_or_default();

        let due = if spec.suspend {
            status.phase != GitRepoPhase::Suspended
        } else {
            spec.sync_requested_at != status.observed_sync_request
                || repo.metadata.generation != status.observed_generation
                || state.next_poll.get(&key).is_none_or(|t| now >= *t)
        };
        if !due {
            continue;
        }
        if let Err(e) = reconcile_one(api, fetcher, state, &repo).await {
            tracing::warn!(repo = %key, "gitops reconcile error: {e}");
        }
    }
}

/// Verify an incoming Git webhook request against `secret`:
/// - `X-Hub-Signature-256: sha256=<hex>` (GitHub, Forgejo, Gitea)
/// - `X-Gitea-Signature: <hex>` (Gitea)
/// - `X-Gitlab-Token: <secret>` (GitLab)
pub(crate) fn verify_webhook(
    secret: &[u8],
    body: &[u8],
    hub_sig_256: Option<&str>,
    gitea_sig: Option<&str>,
    gitlab_token: Option<&str>,
) -> bool {
    let trimmed = trim_secret_newlines(secret);
    if trimmed.is_empty() {
        return false;
    }
    if let Some(sig) = hub_sig_256
        && let Some(hex_sig) = sig.strip_prefix("sha256=")
        && let Some(mac_bytes) = decode_hex(hex_sig)
    {
        let key = hmac::Key::new(hmac::HMAC_SHA256, trimmed);
        return hmac::verify(&key, body, &mac_bytes).is_ok();
    }
    if let Some(sig) = gitea_sig
        && let Some(mac_bytes) = decode_hex(sig.trim())
    {
        let key = hmac::Key::new(hmac::HMAC_SHA256, trimmed);
        return hmac::verify(&key, body, &mac_bytes).is_ok();
    }
    if let Some(tok) = gitlab_token {
        return ct_eq(trimmed, tok.as_bytes());
    }
    false
}

fn trim_secret_newlines(bytes: &[u8]) -> &[u8] {
    let mut end = bytes.len();
    while end > 0 && matches!(bytes[end - 1], b'\n' | b'\r') {
        end -= 1;
    }
    &bytes[..end]
}

fn decode_hex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(s.len() / 2);
    let bytes = s.as_bytes();
    for i in (0..bytes.len()).step_by(2) {
        let hi = hex_val(bytes[i])?;
        let lo = hex_val(bytes[i + 1])?;
        out.push((hi << 4) | lo);
    }
    Some(out)
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Resolve `webhookSecret` for a `GitRepo` in `ns` and verify the request headers.
pub(crate) fn check_webhook_request(
    api: &ApiService,
    ns: &str,
    name: &str,
    body: &[u8],
    hub_sig_256: Option<&str>,
    gitea_sig: Option<&str>,
    gitlab_token: Option<&str>,
) -> Result<(), (http::StatusCode, &'static str)> {
    let key = ObjectKey::new(Kind::GitRepo, ns, name);
    let repo = api
        .store
        .get(&key)
        .map_err(|_| (http::StatusCode::INTERNAL_SERVER_ERROR, "store error"))?
        .ok_or((http::StatusCode::NOT_FOUND, "GitRepo not found"))?;
    let spec: GitRepoSpec = serde_json::from_value(repo.spec).map_err(|_| {
        (
            http::StatusCode::INTERNAL_SERVER_ERROR,
            "invalid GitRepo spec",
        )
    })?;
    let Some(secret_name) = spec.webhook_secret else {
        return Err((
            http::StatusCode::FORBIDDEN,
            "webhookSecret is not configured on this GitRepo",
        ));
    };
    let secret_key = ObjectKey::new(Kind::Secret, ns, &secret_name);
    let secret_obj = api
        .store
        .get(&secret_key)
        .map_err(|_| (http::StatusCode::INTERNAL_SERVER_ERROR, "store error"))?
        .ok_or((http::StatusCode::FORBIDDEN, "webhookSecret not found"))?;
    let data: DataSpec = serde_json::from_value(secret_obj.spec)
        .map_err(|_| (http::StatusCode::INTERNAL_SERVER_ERROR, "invalid Secret"))?;
    let bytes = data
        .bytes()
        .map_err(|_| (http::StatusCode::INTERNAL_SERVER_ERROR, "invalid Secret"))?;
    if !verify_webhook(&bytes, body, hub_sig_256, gitea_sig, gitlab_token) {
        return Err((http::StatusCode::UNAUTHORIZED, "invalid webhook signature"));
    }
    Ok(())
}

/// Helper used by tests and diagnostics to convert a `BTreeMap` of files into sorted pairs.
#[cfg(test)]
pub(crate) fn files_from(map: std::collections::BTreeMap<&str, &str>) -> Vec<(String, String)> {
    map.into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect()
}

#[cfg(test)]
mod tests {
    use axum::response::IntoResponse;
    use std::collections::BTreeMap;

    use super::*;
    use std::sync::Mutex;

    struct FakeFetcher {
        state: Mutex<(String, Vec<(String, String)>)>,
        fetches: std::sync::atomic::AtomicUsize,
    }

    impl FakeFetcher {
        fn new(commit: &str, files: Vec<(String, String)>) -> Self {
            FakeFetcher {
                state: Mutex::new((commit.to_owned(), files)),
                fetches: Default::default(),
            }
        }

        fn set(&self, commit: &str, files: Vec<(String, String)>) {
            *self.state.lock().unwrap() = (commit.to_owned(), files);
        }

        fn fetch_count(&self) -> usize {
            self.fetches.load(std::sync::atomic::Ordering::Relaxed)
        }
    }

    impl GitFetcher for FakeFetcher {
        fn ls_remote<'a>(
            &'a self,
            _cfg: &'a FetchConfig,
        ) -> Pin<Box<dyn Future<Output = Result<Option<String>, String>> + Send + 'a>> {
            Box::pin(async move { Ok(Some(self.state.lock().unwrap().0.clone())) })
        }

        fn fetch<'a>(
            &'a self,
            _cfg: &'a FetchConfig,
        ) -> Pin<Box<dyn Future<Output = Result<FetchedRepo, String>> + Send + 'a>> {
            Box::pin(async move {
                self.fetches
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let (commit, files) = self.state.lock().unwrap().clone();
                Ok(FetchedRepo { commit, files })
            })
        }
    }

    async fn make_api() -> (ApiService, tempfile::TempDir, watch::Sender<bool>) {
        let dir = tempfile::tempdir().unwrap();
        let speaking = crate::upgrade::Speaking::new(legion_api::protocol::Protocol::current());
        let network = crate::GrpcNetwork::new(None, speaking.clone(), Default::default());
        let store = legion_store::Store::open(1, dir.path(), crate::default_raft_config(), network)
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
        let raft = store.raft.clone();
        let (audit, _rx) = crate::audit::Audit::new("m1");
        let (close_tx, closing) = watch::channel(false);
        let api = ApiService {
            id: 1,
            audit,
            history: Arc::new(Mutex::new(crate::history::Archive::open(
                &dir.path().join("history.bin"),
                0,
            ))),
            name: "m1".into(),
            advertise: "127.0.0.1:0".into(),
            console_url: None,
            store,
            closing,
            peer_tls: None,
            issuer: None,
            quota_lock: Default::default(),
            sessions: Default::default(),
            usage: Default::default(),
            protocol: legion_api::protocol::Protocol::current(),
            speaking,
            seen: Default::default(),
            ca_seen: Default::default(),
            balancers: Default::default(),
            events: Default::default(),
            activity: Default::default(),
            alerts: Default::default(),
            builds: Default::default(),
            registry_loopback: false,
            insecure_registries: Default::default(),
            registry: None,
            witness: false,
            handing_over: Default::default(),
            elections: crate::elections::Elections::new(raft, false),
            leaving: Default::default(),
            trust_domain: legion_pki::DEFAULT_TRUST_DOMAIN.to_owned(),
        };
        (api, dir, close_tx)
    }

    #[test]
    fn webhook_signature_verification_covers_github_gitea_and_gitlab() {
        let secret = b"top-secret\n";
        let body = br#"{"ref":"refs/heads/main"}"#;
        let key = hmac::Key::new(hmac::HMAC_SHA256, b"top-secret");
        let tag = hmac::sign(&key, body);
        let hex: String = tag.as_ref().iter().map(|b| format!("{b:02x}")).collect();

        assert!(verify_webhook(
            secret,
            body,
            Some(&format!("sha256={hex}")),
            None,
            None
        ));
        assert!(verify_webhook(secret, body, None, Some(&hex), None));
        assert!(verify_webhook(secret, body, None, None, Some("top-secret")));
        assert!(!verify_webhook(
            secret,
            body,
            Some("sha256=0000"),
            None,
            None
        ));
        assert!(!verify_webhook(secret, body, None, None, Some("wrong")));
        assert!(!verify_webhook(b"", body, None, None, Some("")));
    }

    #[test]
    fn manifest_validation_enforces_namespace_and_kind_boundaries() {
        let ok = files_from(BTreeMap::from([(
            "app.yaml",
            "apiVersion: legion/v1\nkind: Config\nmetadata: { name: cfg }\nspec: { text: hello }\n",
        )]));
        let objs = parse_and_validate_manifests(&ok, "shop", "repo1").unwrap();
        assert_eq!(objs.len(), 1);
        assert_eq!(objs[0].metadata.namespace, "shop");
        assert_eq!(
            objs[0]
                .metadata
                .labels
                .get(GITOPS_REPO_LABEL)
                .map(String::as_str),
            Some("repo1")
        );

        // Cross-namespace rejected
        let cross_ns = files_from(BTreeMap::from([(
            "bad.yaml",
            "apiVersion: legion/v1\nkind: Config\nmetadata: { name: cfg, namespace: other }\nspec: { text: x }\n",
        )]));
        assert!(parse_and_validate_manifests(&cross_ns, "shop", "repo1").is_err());

        // RoleBinding rejected (prevents edit -> admin escalation)
        let rb = files_from(BTreeMap::from([(
            "rb.yaml",
            "apiVersion: legion/v1\nkind: RoleBinding\nmetadata: { name: esc }\nspec: { user: bob, role: admin }\n",
        )]));
        assert!(parse_and_validate_manifests(&rb, "shop", "repo1").is_err());

        // Cluster-scoped rejected
        let ns = files_from(BTreeMap::from([(
            "ns.yaml",
            "apiVersion: legion/v1\nkind: Namespace\nmetadata: { name: other }\nspec: {}\n",
        )]));
        assert!(parse_and_validate_manifests(&ns, "shop", "repo1").is_err());

        // Nested GitRepo rejected
        let nested = files_from(BTreeMap::from([(
            "gr.yaml",
            "apiVersion: legion/v1\nkind: GitRepo\nmetadata: { name: inner }\nspec: { url: https://example.com/a.git }\n",
        )]));
        assert!(parse_and_validate_manifests(&nested, "shop", "repo1").is_err());
    }

    #[tokio::test]
    async fn reconciler_applies_heals_drift_prunes_and_guards_conflicts() {
        let (api, _dir, _close) = make_api().await;

        let repo_obj = Object::new(
            Kind::GitRepo,
            "shop",
            "app",
            serde_json::json!({
                "url": "https://example.com/shop.git",
                "prune": true,
                "intervalSeconds": 10
            }),
        );
        api.apply_local(ApplyRequest {
            object: Some((&repo_obj).into()),
            ..Default::default()
        })
        .await
        .unwrap();

        let fetcher = FakeFetcher::new(
            "1111111111111111111111111111111111111111",
            files_from(BTreeMap::from([
                (
                    "01-cfg.yaml",
                    "apiVersion: legion/v1\nkind: Config\nmetadata: { name: app-cfg }\nspec: { text: v1 }\n",
                ),
                (
                    "02-sec.yaml",
                    "apiVersion: legion/v1\nkind: Secret\nmetadata: { name: app-sec }\nspec: { text: super-secret }\n",
                ),
            ])),
        );
        let mut state = ReconcilerState::default();

        // 1. Initial sync creates both objects and redacts Secret from status.diff.
        let repo = api
            .store
            .get(&ObjectKey::new(Kind::GitRepo, "shop", "app"))
            .unwrap()
            .unwrap();
        reconcile_one(&api, &fetcher, &mut state, &repo)
            .await
            .unwrap();
        let repo = api
            .store
            .get(&ObjectKey::new(Kind::GitRepo, "shop", "app"))
            .unwrap()
            .unwrap();
        let st: GitRepoStatus = serde_json::from_value(repo.status.clone()).unwrap();
        assert_eq!(st.phase, GitRepoPhase::Synced);
        assert_eq!(st.commit, "1111111111111111111111111111111111111111");
        assert_eq!(st.managed.len(), 2);
        assert!(
            !st.diff.contains("super-secret"),
            "Secret leaked in diff: {}",
            st.diff
        );
        assert!(
            st.diff.contains("<redacted>"),
            "expected redacted marker in diff"
        );
        assert_eq!(fetcher.fetch_count(), 1);

        // 2. Out-of-band edit causes drift; next poll heals without re-cloning!
        let mut drifted_cfg = api
            .store
            .get(&ObjectKey::new(Kind::Config, "shop", "app-cfg"))
            .unwrap()
            .unwrap();
        drifted_cfg.spec = serde_json::json!({ "text": "tampered" });
        api.apply_local(ApplyRequest {
            object: Some((&drifted_cfg).into()),
            ..Default::default()
        })
        .await
        .unwrap();

        reconcile_one(&api, &fetcher, &mut state, &repo)
            .await
            .unwrap();
        assert_eq!(
            fetcher.fetch_count(),
            1,
            "should heal via ls-remote fast path"
        );
        let healed_cfg = api
            .store
            .get(&ObjectKey::new(Kind::Config, "shop", "app-cfg"))
            .unwrap()
            .unwrap();
        let data: DataSpec = serde_json::from_value(healed_cfg.spec).unwrap();
        assert_eq!(data.bytes().unwrap(), b"v1");
        let repo = api
            .store
            .get(&ObjectKey::new(Kind::GitRepo, "shop", "app"))
            .unwrap()
            .unwrap();
        let st: GitRepoStatus = serde_json::from_value(repo.status.clone()).unwrap();
        assert_eq!(st.history[0].outcome, "healed");

        // 3. New commit removes app-sec -> pruned cleanly!
        fetcher.set(
            "2222222222222222222222222222222222222222",
            files_from(BTreeMap::from([(
                "01-cfg.yaml",
                "apiVersion: legion/v1\nkind: Config\nmetadata: { name: app-cfg }\nspec: { text: v2 }\n",
            )])),
        );
        reconcile_one(&api, &fetcher, &mut state, &repo)
            .await
            .unwrap();
        assert_eq!(fetcher.fetch_count(), 2);
        assert!(
            api.store
                .get(&ObjectKey::new(Kind::Secret, "shop", "app-sec"))
                .unwrap()
                .is_none(),
            "app-sec should have been pruned"
        );
        let cfg_v2 = api
            .store
            .get(&ObjectKey::new(Kind::Config, "shop", "app-cfg"))
            .unwrap()
            .unwrap();
        let data: DataSpec = serde_json::from_value(cfg_v2.spec).unwrap();
        assert_eq!(data.bytes().unwrap(), b"v2");

        // 4. Second GitRepo targeting the same object hits ownership conflict.
        let repo2_obj = Object::new(
            Kind::GitRepo,
            "shop",
            "other",
            serde_json::json!({ "url": "https://example.com/other.git" }),
        );
        api.apply_local(ApplyRequest {
            object: Some((&repo2_obj).into()),
            ..Default::default()
        })
        .await
        .unwrap();
        let repo2 = api
            .store
            .get(&ObjectKey::new(Kind::GitRepo, "shop", "other"))
            .unwrap()
            .unwrap();
        reconcile_one(&api, &fetcher, &mut state, &repo2)
            .await
            .unwrap();
        let repo2 = api
            .store
            .get(&ObjectKey::new(Kind::GitRepo, "shop", "other"))
            .unwrap()
            .unwrap();
        let st2: GitRepoStatus = serde_json::from_value(repo2.status.clone()).unwrap();
        assert_eq!(st2.phase, GitRepoPhase::Failed);
        assert!(
            st2.message.contains("already managed by GitRepo"),
            "{}",
            st2.message
        );
    }

    fn git_cmd(dir: &Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "Legion Test")
            .env("GIT_AUTHOR_EMAIL", "test@legion.local")
            .env("GIT_COMMITTER_NAME", "Legion Test")
            .env("GIT_COMMITTER_EMAIL", "test@legion.local")
            .output()
            .expect("git must be installed to run gitops HTTP test");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[tokio::test]
    async fn cli_git_fetcher_syncs_heals_and_prunes_over_http() {
        let (api, _dir, _close) = make_api().await;

        // Build a real bare Git repository served via dumb HTTP (`git update-server-info`).
        let repo_root = tempfile::tempdir().unwrap();
        let bare = repo_root.path().join("app.git");
        let work = repo_root.path().join("work");
        std::fs::create_dir_all(&bare).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        git_cmd(&bare, &["init", "--bare", "-b", "main"]);
        git_cmd(&work, &["init", "-b", "main"]);
        git_cmd(&work, &["remote", "add", "origin", bare.to_str().unwrap()]);
        std::fs::create_dir_all(work.join("deploy")).unwrap();
        std::fs::write(
            work.join("deploy/cfg1.yaml"),
            "apiVersion: legion/v1
kind: Config
metadata:
  name: one
spec:
  text: first
",
        )
        .unwrap();
        std::fs::write(
            work.join("deploy/cfg2.yaml"),
            "apiVersion: legion/v1
kind: Config
metadata:
  name: two
spec:
  text: second
",
        )
        .unwrap();
        git_cmd(&work, &["add", "."]);
        git_cmd(&work, &["commit", "-m", "initial"]);
        git_cmd(&work, &["push", "-u", "origin", "main"]);
        git_cmd(&bare, &["update-server-info"]);

        // Serve `bare` over 127.0.0.1:0 with a minimal static GET handler.
        let bare_dir = Arc::new(bare.clone());
        let app = axum::Router::new().route(
            "/app.git/{*path}",
            axum::routing::get({
                let bare_dir = bare_dir.clone();
                move |axum::extract::Path(rel): axum::extract::Path<String>| {
                    let bare_dir = bare_dir.clone();
                    async move {
                        let target = bare_dir.join(&rel);
                        match tokio::fs::read(&target).await {
                            Ok(bytes) => (axum::http::StatusCode::OK, bytes).into_response(),
                            Err(_) => axum::http::StatusCode::NOT_FOUND.into_response(),
                        }
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let url = format!("http://{addr}/app.git");
        let gr = Object::new(
            Kind::GitRepo,
            "demo",
            "live",
            serde_json::json!({
                "url": url,
                "ref": "main",
                "path": "deploy",
                "prune": true,
                "intervalSeconds": 10
            }),
        );
        api.apply_local(ApplyRequest {
            object: Some((&gr).into()),
            dry_run: false,
            expected_version: None,
        })
        .await
        .unwrap();

        let fetcher = CliGitFetcher;
        let mut state = ReconcilerState::default();
        let stored = api.store.get(&gr.key()).unwrap().unwrap();
        reconcile_one(&api, &fetcher, &mut state, &stored)
            .await
            .unwrap();

        let after1 = api.store.get(&gr.key()).unwrap().unwrap();
        let st1: GitRepoStatus = serde_json::from_value(after1.status.clone()).unwrap();
        assert_eq!(st1.phase, GitRepoPhase::Synced, "msg: {}", st1.message);
        assert_eq!(st1.managed.len(), 2);
        assert!(
            api.store
                .get(&ObjectKey::new(Kind::Config, "demo", "one"))
                .unwrap()
                .is_some()
        );
        assert!(
            api.store
                .get(&ObjectKey::new(Kind::Config, "demo", "two"))
                .unwrap()
                .is_some()
        );

        // Commit 2: remove cfg2.yaml, update cfg1.yaml, push & update-server-info.
        std::fs::remove_file(work.join("deploy/cfg2.yaml")).unwrap();
        std::fs::write(
            work.join("deploy/cfg1.yaml"),
            "apiVersion: legion/v1
kind: Config
metadata:
  name: one
spec:
  text: updated
",
        )
        .unwrap();
        git_cmd(&work, &["add", "-A"]);
        git_cmd(&work, &["commit", "-m", "update and prune"]);
        git_cmd(&work, &["push", "origin", "main"]);
        git_cmd(&bare, &["update-server-info"]);

        reconcile_one(&api, &fetcher, &mut state, &after1)
            .await
            .unwrap();
        let after2 = api.store.get(&gr.key()).unwrap().unwrap();
        let st2: GitRepoStatus = serde_json::from_value(after2.status.clone()).unwrap();
        assert_eq!(st2.phase, GitRepoPhase::Synced, "msg: {}", st2.message);
        assert_ne!(st2.commit, st1.commit);
        assert_eq!(st2.managed.len(), 1);
        let one = api
            .store
            .get(&ObjectKey::new(Kind::Config, "demo", "one"))
            .unwrap()
            .unwrap();
        let decoded = serde_json::from_value::<DataSpec>(one.spec)
            .unwrap()
            .bytes()
            .unwrap();
        assert_eq!(decoded, b"updated");
        assert!(
            api.store
                .get(&ObjectKey::new(Kind::Config, "demo", "two"))
                .unwrap()
                .is_none(),
            "removed manifest must be pruned"
        );

        server.abort();
    }
}
