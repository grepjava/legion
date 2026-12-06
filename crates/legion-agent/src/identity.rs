//! Short-lived workload identities for running pods (DESIGN.md §6.11).
//!
//! Each pod that opts in via `PodSpec.identity` receives a private keypair
//! generated inside the node agent, a manager-signed SPIFFE X.509 certificate
//! (and optional ES256 OIDC JWT), and the cluster CA trust bundle written into
//! `<files dir>/<task uid>/identity` on the task's private `0700` `tmpfs`.
//!
//! Files live inside versioned subdirectories (`..data_<generation>/`) behind a
//! single `..data` symlink and static top-level symlinks (`cert.pem ->
//! ..data/cert.pem`, etc.). Rotating the identity writes the next generation,
//! atomically swaps `..data` via `rename(..data_tmp, ..data)`, and cleans up
//! older generations. Because containers mount `<task uid>/identity` as a
//! read-only nullfs directory, running processes immediately observe rotated
//! credentials with zero restart and zero gap.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use legion_sys::Sys;

use crate::control::{Assignment, Control, IssuedWorkloadIdentity};

/// Directory name inside `<files dir>/<task uid>` mounted read-only into
/// every container of a pod with workload identity enabled.
pub(crate) const DIR_NAME: &str = "identity";

#[cfg(unix)]
const DATA_LINK: &str = "..data";
#[cfg(unix)]
const DATA_TMP_LINK: &str = "..data_tmp";

/// Initial retry delay when a scheduled rotation fails.
pub(crate) const INITIAL_BACKOFF: Duration = Duration::from_secs(5);

/// Maximum retry delay when a scheduled rotation keeps failing.
pub(crate) const MAX_BACKOFF: Duration = Duration::from_secs(30);

/// All files maintained inside the identity directory.
const CORE_FILES: [&str; 5] = ["cert.pem", "key.pem", "ca.pem", "bundle.pem", "spiffe-id"];

/// Current state of a running task's workload identity, tracked by its worker
/// to schedule auto-rotation at 2/3 TTL and on cluster CA rotation.
#[derive(Debug, Clone)]
pub(crate) struct State {
    pub spiffe_id: String,
    pub expires_ms: i64,
    pub issuer: String,
    pub ttl: Duration,
    pub generation: u64,
}

/// Host path to a task's identity directory on its private `tmpfs`.
pub(crate) fn identity_dir(root: &Path, uid: &str) -> PathBuf {
    crate::files::task_dir(root, uid).join(DIR_NAME)
}

/// How long to wait before rotating a certificate that expires at `expires_ms`
/// with configured `ttl`: targets renewal at 2/3 of the TTL (1/3 remaining).
pub(crate) fn next_rotation_delay(expires_ms: i64, ttl: Duration) -> Duration {
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64);
    let lead_ms = (ttl.as_millis() as i64 / 3).max(1_000);
    let due_ms = expires_ms.saturating_sub(lead_ms);
    if due_ms <= now_ms {
        Duration::ZERO
    } else {
        Duration::from_millis((due_ms - now_ms) as u64)
    }
}

/// Generates a fresh P-256 keypair + CSR, asks the manager to sign it for
/// task `a`, and atomically writes the resulting files into the task's
/// `tmpfs` identity directory at generation `generation`.
pub(crate) async fn issue_and_write<C: Control>(
    control: &C,
    sys: &Arc<dyn Sys>,
    root: &Path,
    a: &Assignment,
    generation: u64,
) -> Result<State, String> {
    let id_cfg = a
        .spec
        .pod
        .workload_identity()
        .ok_or_else(|| "workload identity is not enabled for this pod".to_owned())?;
    let (key_pem, csr_pem) =
        legion_pki::request().map_err(|e| format!("generating workload identity keypair: {e}"))?;
    let issued = control
        .issue_workload_identity(&a.key.namespace, &a.key.name, &a.uid, csr_pem)
        .await
        .map_err(|e| format!("issuing workload identity: {e}"))?;
    let dir = identity_dir(root, &a.uid);
    let issued_for_write = issued.clone();
    crate::task::blocking(sys, move |_| {
        write_atomic(&dir, generation, &issued_for_write, &key_pem)
    })
    .await?;
    Ok(State {
        spiffe_id: issued.spiffe_id,
        expires_ms: issued.expires_ms,
        issuer: issued.issuer,
        ttl: id_cfg.ttl.as_std(),
        generation,
    })
}

/// Inspects an already-populated identity directory for a pod adopted after an
/// agent restart, so rotation resumes seamlessly without restarting the pod.
pub(crate) fn inspect_existing(root: &Path, uid: &str, ttl: Duration) -> Option<State> {
    let dir = identity_dir(root, uid);
    let cert_pem = std::fs::read_to_string(dir.join("cert.pem")).ok()?;
    let ca_pem = std::fs::read_to_string(dir.join("ca.pem")).ok()?;
    let spiffe_id = std::fs::read_to_string(dir.join("spiffe-id"))
        .ok()?
        .trim()
        .to_owned();
    let (not_after, _) = legion_pki::validity(&cert_pem).ok()?;
    let expires_ms = not_after
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64);
    let issuer = legion_pki::issuer(&cert_pem, &ca_pem).unwrap_or_default();
    let generation = current_gen(&dir).unwrap_or(1);
    Some(State {
        spiffe_id,
        expires_ms,
        issuer,
        ttl,
        generation,
    })
}

fn current_gen(dir: &Path) -> Option<u64> {
    #[cfg(unix)]
    {
        let target = std::fs::read_link(dir.join(DATA_LINK)).ok()?;
        let name = target.file_name()?.to_str()?;
        name.strip_prefix("..data_")?.parse().ok()
    }
    #[cfg(not(unix))]
    {
        std::fs::read_to_string(dir.join(".gen"))
            .ok()?
            .trim()
            .parse()
            .ok()
    }
}

/// Writes generation `generation` into `dir` and atomically flips the active view.
pub(crate) fn write_atomic(
    dir: &Path,
    generation: u64,
    issued: &IssuedWorkloadIdentity,
    key_pem: &str,
) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
    set_dir_mode(dir, 0o755)?;

    let gen_name = format!("..data_{generation}");
    let gen_dir = dir.join(&gen_name);
    if gen_dir.exists() {
        let _ = std::fs::remove_dir_all(&gen_dir);
    }
    std::fs::create_dir_all(&gen_dir)
        .map_err(|e| format!("creating {}: {e}", gen_dir.display()))?;
    set_dir_mode(&gen_dir, 0o755)?;

    let bundle_pem = legion_pki::Bundle {
        cert_pem: issued.cert_pem.clone(),
        key_pem: key_pem.to_owned(),
        ca_pem: issued.ca_pem.clone(),
    }
    .to_pem();

    let mut entries: Vec<(&str, Vec<u8>)> = vec![
        ("cert.pem", issued.cert_pem.as_bytes().to_vec()),
        ("key.pem", key_pem.as_bytes().to_vec()),
        ("ca.pem", issued.ca_pem.as_bytes().to_vec()),
        ("bundle.pem", bundle_pem.into_bytes()),
        ("spiffe-id", format!("{}\n", issued.spiffe_id).into_bytes()),
    ];
    let has_token = !issued.token.is_empty();
    if has_token {
        entries.push(("token", issued.token.as_bytes().to_vec()));
    }

    for (name, bytes) in &entries {
        write_ro_file(&gen_dir.join(name), bytes)?;
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;

        // Swap `..data` atomically BEFORE or alongside ensuring top-level links.
        // Putting the `..data` swap first on initial creation means static
        // symlinks never point to a dangling target once created, and on
        // subsequent rotations `rename` swaps all files simultaneously.
        let tmp_link = dir.join(DATA_TMP_LINK);
        let data_link = dir.join(DATA_LINK);
        let _ = std::fs::remove_file(&tmp_link);
        symlink(&gen_name, &tmp_link)
            .map_err(|e| format!("creating symlink {}: {e}", tmp_link.display()))?;
        std::fs::rename(&tmp_link, &data_link)
            .map_err(|e| format!("swapping {}: {e}", data_link.display()))?;

        for name in CORE_FILES {
            let link = dir.join(name);
            if std::fs::symlink_metadata(&link).is_err() {
                symlink(format!("{DATA_LINK}/{name}"), &link)
                    .map_err(|e| format!("creating symlink {}: {e}", link.display()))?;
            }
        }
        let token_link = dir.join("token");
        if has_token {
            if std::fs::symlink_metadata(&token_link).is_err() {
                symlink(format!("{DATA_LINK}/token"), &token_link)
                    .map_err(|e| format!("creating symlink {}: {e}", token_link.display()))?;
            }
        } else if std::fs::symlink_metadata(&token_link).is_ok() {
            let _ = std::fs::remove_file(&token_link);
        }
    }

    #[cfg(not(unix))]
    {
        // Windows dev/test fallback: symlinks require elevated privileges on
        // Windows, so update top-level files via atomic rename and record `.gen`.
        let _ = CORE_FILES;
        for (name, bytes) in &entries {
            write_ro_file(&dir.join(name), bytes)?;
        }
        if !has_token {
            let _ = std::fs::remove_file(dir.join("token"));
        }
        write_ro_file(&dir.join(".gen"), format!("{generation}\n").as_bytes())?;
    }

    // Prune older `..data_*` directories so tmpfs stays bounded.
    if let Ok(rd) = std::fs::read_dir(dir) {
        for entry in rd.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if name.starts_with("..data_") && name != gen_name && name != "..data_tmp" {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
    }
    Ok(())
}

fn write_ro_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let name = path.file_name().expect("file name").to_string_lossy();
    let tmp = path.with_file_name(format!(".{name}.new"));
    std::fs::write(&tmp, bytes).map_err(|e| format!("writing {}: {e}", tmp.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o444))
            .map_err(|e| format!("chmod {}: {e}", tmp.display()))?;
    }
    std::fs::rename(&tmp, path).map_err(|e| format!("renaming {}: {e}", path.display()))
}

fn set_dir_mode(_path: &Path, _mode: u32) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(_path, std::fs::Permissions::from_mode(_mode))
            .map_err(|e| format!("chmod {}: {e}", _path.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_issued(
        ca: &legion_pki::Ca,
        spiffe: &str,
        token: &str,
    ) -> (IssuedWorkloadIdentity, String) {
        let (key, csr) = legion_pki::request().unwrap();
        let id = legion_pki::Identity::new("service:shop/api", legion_pki::Role::Workload);
        let cert_pem = ca
            .sign_workload(
                &csr,
                &id,
                spiffe,
                &["api.shop.legion".into()],
                Duration::from_secs(300),
            )
            .unwrap();
        let (not_after, _) = legion_pki::validity(&cert_pem).unwrap();
        let expires_ms = not_after.duration_since(UNIX_EPOCH).unwrap().as_millis() as i64;
        (
            IssuedWorkloadIdentity {
                cert_pem,
                ca_pem: ca.cert_pem().to_owned(),
                spiffe_id: spiffe.to_owned(),
                expires_ms,
                token: token.to_owned(),
                issuer: ca.digest(),
            },
            key,
        )
    }

    #[test]
    fn atomic_swap_rotates_cleanly_and_inspect_recovers_state() {
        let root = tempfile::tempdir().unwrap();
        let uid = "task-uid-99";
        let dir = identity_dir(root.path(), uid);
        let ca = legion_pki::Ca::generate().unwrap();
        let spiffe = "spiffe://legion.local/ns/shop/svc/api";

        let (issued1, key1) = sample_issued(&ca, spiffe, "jwt.one.sig");
        write_atomic(&dir, 1, &issued1, &key1).unwrap();

        assert_eq!(
            std::fs::read_to_string(dir.join("cert.pem")).unwrap(),
            issued1.cert_pem
        );
        assert_eq!(std::fs::read_to_string(dir.join("key.pem")).unwrap(), key1);
        assert_eq!(
            std::fs::read_to_string(dir.join("ca.pem")).unwrap(),
            issued1.ca_pem
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("spiffe-id"))
                .unwrap()
                .trim(),
            spiffe
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("token")).unwrap(),
            "jwt.one.sig"
        );
        let parsed =
            legion_pki::Bundle::parse(&std::fs::read_to_string(dir.join("bundle.pem")).unwrap())
                .unwrap();
        assert_eq!(parsed.cert_pem, issued1.cert_pem);
        assert_eq!(parsed.key_pem, key1);

        let inspected = inspect_existing(root.path(), uid, Duration::from_secs(300)).unwrap();
        assert_eq!(inspected.spiffe_id, spiffe);
        assert_eq!(inspected.issuer, ca.digest());
        assert_eq!(inspected.generation, 1);

        // Rotate to generation 2 without token -> old ..data_1 and token removed.
        let (issued2, key2) = sample_issued(&ca, spiffe, "");
        write_atomic(&dir, 2, &issued2, &key2).unwrap();

        assert_eq!(
            std::fs::read_to_string(dir.join("cert.pem")).unwrap(),
            issued2.cert_pem
        );
        assert_ne!(issued1.cert_pem, issued2.cert_pem);
        assert!(!dir.join("..data_1").exists());
        assert!(dir.join("..data_2").exists());
        assert!(!dir.join("token").exists());

        let inspected2 = inspect_existing(root.path(), uid, Duration::from_secs(300)).unwrap();
        assert_eq!(inspected2.generation, 2);
        let delay = next_rotation_delay(inspected2.expires_ms, Duration::from_secs(300));
        assert!(
            delay > Duration::from_secs(150) && delay <= Duration::from_secs(210),
            "{delay:?}"
        );
    }
}
