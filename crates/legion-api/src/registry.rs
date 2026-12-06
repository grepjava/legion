//! Built-in cluster OCI registry types and `local://` reference helpers
//! (DESIGN.md §6.10).

use serde::{Deserialize, Serialize};

/// Scheme prefix for images stored in Legion's built-in cluster registry:
/// `local://<namespace>/<name>[:<tag>][@<digest>]`.
pub const LOCAL_SCHEME: &str = "local://";

/// Canonical registry identifier used in [`legion_image::Reference::registry`]
/// for built-in cluster registry images (distinct from node-local `localhost`).
pub const CLUSTER_REGISTRY: &str = "local";

/// Parsed components of a `local://<namespace>/<name>[:<tag>][@<digest>]`
/// reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalRef<'a> {
    pub namespace: &'a str,
    /// Full repository path `<namespace>/<name>[/<subpath>...]`.
    pub repository: &'a str,
    pub tag: Option<&'a str>,
    pub digest: Option<&'a str>,
}

/// Returns true if `image` uses the built-in cluster registry shorthand
/// (`local://...`).
pub fn is_local_ref(image: &str) -> bool {
    image.starts_with(LOCAL_SCHEME)
}

/// Parses and validates a `local://<namespace>/<name>[:<tag>][@<digest>]`
/// reference.
///
/// The first path segment must be a valid Legion namespace name, followed by
/// at least one OCI repository segment. Optional `:tag` and/or `@sha256:...`
/// digest follow standard OCI reference syntax.
pub fn parse_local_ref(image: &str) -> Result<LocalRef<'_>, String> {
    let rest = image
        .strip_prefix(LOCAL_SCHEME)
        .ok_or_else(|| format!("not a {LOCAL_SCHEME} image reference"))?;
    if rest.is_empty() || rest.contains(char::is_whitespace) {
        return Err(format!(
            "invalid cluster registry reference {image:?}: expected local://<namespace>/<name>[:<tag>]"
        ));
    }

    let (before_digest, digest) = match rest.split_once('@') {
        Some((head, d)) => {
            if !valid_digest(d) {
                return Err(format!(
                    "invalid digest {d:?} in {image:?}: expected sha256:<64 hex chars>"
                ));
            }
            (head, Some(d))
        }
        None => (rest, None),
    };

    let (repository, tag) = match before_digest.rsplit_once(':') {
        Some((repo, t)) if !t.contains('/') => {
            if !valid_tag(t) {
                return Err(format!("invalid tag {t:?} in {image:?}"));
            }
            (repo, Some(t))
        }
        _ => (before_digest, None),
    };

    let (namespace, tail) = repository.split_once('/').ok_or_else(|| {
        format!(
            "cluster registry reference {image:?} must include a namespace and name: local://<namespace>/<name>[:<tag>]"
        )
    })?;

    crate::validate_name(namespace).map_err(|e| {
        format!("cluster registry reference {image:?}: namespace {namespace:?}: {e}")
    })?;

    if tail.is_empty() {
        return Err(format!(
            "cluster registry reference {image:?} is missing an image name after {namespace}/"
        ));
    }
    for seg in tail.split('/') {
        if !valid_repo_segment(seg) {
            return Err(format!(
                "cluster registry reference {image:?}: invalid repository segment {seg:?}"
            ));
        }
    }

    Ok(LocalRef {
        namespace,
        repository,
        tag,
        digest,
    })
}

/// Validates a repository path `<namespace>/<name>[/<subpath>...]` and returns
/// `(namespace, name)`.
pub fn validate_repo(repo: &str) -> Result<(&str, &str), String> {
    if repo.contains(':') || repo.contains('@') {
        return Err(format!("invalid repository name {repo:?}"));
    }
    let (namespace, tail) = repo
        .split_once('/')
        .ok_or_else(|| format!("repository {repo:?} must be <namespace>/<name>"))?;
    crate::validate_name(namespace)
        .map_err(|e| format!("repository {repo:?}: namespace {namespace:?}: {e}"))?;
    if tail.is_empty() {
        return Err(format!(
            "repository {repo:?} is missing a name after {namespace}/"
        ));
    }
    for seg in tail.split('/') {
        if !valid_repo_segment(seg) {
            return Err(format!("repository {repo:?}: invalid segment {seg:?}"));
        }
    }
    Ok((namespace, tail))
}

fn valid_repo_segment(seg: &str) -> bool {
    !seg.is_empty()
        && seg.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
        })
        && seg
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && seg
            .bytes()
            .last()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

fn valid_tag(tag: &str) -> bool {
    !tag.is_empty()
        && tag.len() <= 128
        && !tag.starts_with(['.', '-'])
        && tag
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

fn valid_digest(d: &str) -> bool {
    let Some((algo, hex)) = d.split_once(':') else {
        return false;
    };
    match algo {
        "sha256" => hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()),
        "sha512" => hex.len() == 128 && hex.bytes().all(|b| b.is_ascii_hexdigit()),
        _ => false,
    }
}

/// An endpoint published by a manager serving the built-in cluster registry.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegistryEndpoint {
    pub node_id: u64,
    pub node_name: String,
    /// `host:port` reachable over HTTPS by nodes and external clients.
    pub address: String,
    /// `"local"` or `"s3:<BackupTarget>"`.
    pub backend: String,
    #[serde(default)]
    pub updated_ms: u64,
}

/// Cluster-wide registry status reported by `Cluster.RegistryStatus`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegistryStatus {
    pub enabled: bool,
    /// Canonical `host:port` currently selected for `local://` resolution.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub address: String,
    /// Storage backend of the active endpoint (`"local"` or `"s3:<target>"`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub backend: String,
    /// All managers currently advertising the built-in registry.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub endpoints: Vec<RegistryEndpoint>,
    #[serde(default)]
    pub repositories: u64,
    #[serde(default)]
    pub tags: u64,
    #[serde(default)]
    pub manifests: u64,
    #[serde(default)]
    pub blobs: u64,
    #[serde(default)]
    pub bytes: u64,
    /// Last garbage collection report, if any has run on the leader.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_gc: Option<RegistryGcReport>,
}

/// A repository and its tags in the built-in registry.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegistryRepo {
    /// Full repository path (`<namespace>/<name>`).
    pub name: String,
    pub namespace: String,
    #[serde(default)]
    pub tags: Vec<RegistryTag>,
    #[serde(default)]
    pub untagged_manifests: u64,
}

/// A single tag inside a built-in registry repository.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegistryTag {
    pub tag: String,
    pub digest: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub media_type: String,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub updated_ms: u64,
}

/// Outcome of a registry garbage collection sweep.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegistryGcReport {
    pub dry_run: bool,
    pub manifests_removed: u64,
    pub blobs_removed: u64,
    pub uploads_removed: u64,
    pub bytes_reclaimed: u64,
    pub manifests_kept: u64,
    pub blobs_kept: u64,
    #[serde(default)]
    pub ran_at_ms: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_refs_parse_and_validate() {
        let r = parse_local_ref("local://default/web:1.2").unwrap();
        assert_eq!(r.namespace, "default");
        assert_eq!(r.repository, "default/web");
        assert_eq!(r.tag, Some("1.2"));
        assert_eq!(r.digest, None);

        let r = parse_local_ref("local://prod/team/api:v2").unwrap();
        assert_eq!(r.namespace, "prod");
        assert_eq!(r.repository, "prod/team/api");
        assert_eq!(r.tag, Some("v2"));

        let d = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let s1 = format!("local://default/web@{d}");
        let r = parse_local_ref(&s1).unwrap();
        assert_eq!(r.namespace, "default");
        assert_eq!(r.repository, "default/web");
        assert_eq!(r.tag, None);
        assert_eq!(r.digest, Some(d));

        let s2 = format!("local://default/web:1@{d}");
        let r = parse_local_ref(&s2).unwrap();
        assert_eq!(r.tag, Some("1"));
        assert_eq!(r.digest, Some(d));

        assert!(parse_local_ref("local://default").is_err());
        assert!(parse_local_ref("local://default/").is_err());
        assert!(parse_local_ref("local://BAD_NS/app:1").is_err());
        assert!(parse_local_ref("local://default/App:1").is_err());
        assert!(parse_local_ref("local://default/app@sha256:short").is_err());
        assert!(parse_local_ref("docker.io/library/nginx:latest").is_err());
    }
}
