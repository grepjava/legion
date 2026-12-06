//! Manager-side `LogSink` resolution for protocol-10 agents (DESIGN.md §6.15).
//!
//! Resolves same-namespace `Secret` references and cluster `BackupTarget`
//! references on the manager so agents receive self-contained
//! [`ResolvedLogSink`] definitions scoped strictly to namespaces with tasks on
//! that node (plus cluster-wide `allNamespaces: true` sinks).

use std::collections::{BTreeMap, BTreeSet};

use legion_api::backup::{BackupTargetSpec, S3Target, SecretRef};
use legion_api::data::DataSpec;
use legion_api::logsink::{LogSinkSpec, ResolvedDestination, ResolvedLogSink};
use legion_api::task::{TaskSpec, TaskState, TaskStatus};
use legion_api::{CLUSTER_SCOPE, Kind, Object, ObjectKey};
use legion_store::Store;

/// Computes the resolved `LogSink` list for `node` from the manager's local
/// replica store.
pub(crate) fn resolve_for_node(store: &Store, node: &str) -> Result<Vec<ResolvedLogSink>, String> {
    let sinks = store
        .list(Kind::LogSink, None)
        .map_err(|e| format!("listing LogSinks: {e}"))?
        .objects;
    if sinks.is_empty() {
        return Ok(Vec::new());
    }

    // Namespaces where `node` currently has at least one non-pending task.
    let mut node_namespaces: BTreeSet<String> = BTreeSet::new();
    let tasks = store
        .list(Kind::Task, None)
        .map_err(|e| format!("listing Tasks: {e}"))?
        .objects;
    for t in &tasks {
        let Ok(spec) = legion_api::parse::<TaskSpec>(&t.spec) else {
            continue;
        };
        if spec.node != node {
            continue;
        }
        let status: TaskStatus = if t.status.is_null() {
            TaskStatus::default()
        } else {
            serde_json::from_value(t.status.clone()).unwrap_or_default()
        };
        if status.state == TaskState::Pending {
            continue;
        }
        node_namespaces.insert(t.metadata.namespace.clone());
    }

    let mut out = Vec::new();
    for obj in &sinks {
        let Ok(spec) = legion_api::parse::<LogSinkSpec>(&obj.spec) else {
            tracing::warn!(sink = %obj.key(), "unreadable LogSink spec");
            continue;
        };
        if !spec.all_namespaces && !node_namespaces.contains(&obj.metadata.namespace) {
            continue;
        }
        out.push(resolve_one(store, obj, spec));
    }
    out.sort_by(|a, b| (&a.namespace, &a.name).cmp(&(&b.namespace, &b.name)));
    Ok(out)
}

fn read_secret_utf8(
    store: &Store,
    namespace: &str,
    name: &str,
    versions: &mut Vec<u64>,
) -> Result<String, String> {
    let key = ObjectKey::new(Kind::Secret, namespace, name);
    let obj = store
        .get(&key)
        .map_err(|e| format!("reading secret {namespace}/{name}: {e}"))?
        .ok_or_else(|| format!("secret {namespace}/{name} not found"))?;
    versions.push(obj.metadata.version);
    let spec: DataSpec =
        serde_json::from_value(obj.spec).map_err(|e| format!("secret {namespace}/{name}: {e}"))?;
    let bytes = spec
        .synced_bytes()
        .map_err(|e| format!("secret {namespace}/{name}: {e}"))?
        .ok_or_else(|| format!("secret {namespace}/{name} has no value yet"))?;
    let text = String::from_utf8(bytes)
        .map_err(|_| format!("secret {namespace}/{name} is not valid UTF-8"))?;
    Ok(text.trim().to_owned())
}

fn read_optional_secret(
    store: &Store,
    namespace: &str,
    name: &Option<String>,
    versions: &mut Vec<u64>,
) -> Result<Option<String>, String> {
    match name {
        Some(n) => read_secret_utf8(store, namespace, n, versions).map(Some),
        None => Ok(None),
    }
}

/// Parses `otlp.headersSecret` content: either a JSON object `{"Key":"Value"}`
/// or newline-separated `Key: Value` lines.
pub(crate) fn parse_headers_secret(raw: &str) -> Result<BTreeMap<String, String>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(BTreeMap::new());
    }
    if trimmed.starts_with('{') {
        let map: BTreeMap<String, String> =
            serde_json::from_str(trimmed).map_err(|e| format!("headersSecret JSON object: {e}"))?;
        for (k, v) in &map {
            if k.is_empty()
                || k.chars()
                    .any(|c| c.is_whitespace() || c.is_control() || c == ':')
                || v.chars().any(char::is_control)
            {
                return Err(format!("invalid header {k:?} in headersSecret"));
            }
        }
        return Ok(map);
    }
    let mut out = BTreeMap::new();
    for line in trimmed.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once(':') else {
            return Err("headersSecret lines must be `Key: Value` or a JSON object".into());
        };
        let (k, v) = (k.trim(), v.trim());
        if k.is_empty()
            || k.chars().any(|c| c.is_whitespace() || c.is_control())
            || v.chars().any(char::is_control)
        {
            return Err(format!("invalid header {k:?} in headersSecret"));
        }
        out.insert(k.to_owned(), v.to_owned());
    }
    Ok(out)
}

fn combine_prefix(base: &str, sub: &str) -> String {
    match (base.trim_matches('/'), sub.trim_matches('/')) {
        ("", "") => String::new(),
        (a, "") => a.to_owned(),
        ("", b) => b.to_owned(),
        (a, b) => format!("{a}/{b}"),
    }
}

fn fold_revision(versions: &[u64]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &v in versions {
        h ^= v;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

fn resolve_one(store: &Store, obj: &Object, spec: LogSinkSpec) -> ResolvedLogSink {
    let ns = &obj.metadata.namespace;
    let mut versions = vec![obj.metadata.version];
    let resolved = resolve_destination(store, ns, &spec, &mut versions);
    let (destination, config_error) = match resolved {
        Ok(dest) => (Some(dest), None),
        Err(err) => (None, Some(err)),
    };
    ResolvedLogSink {
        namespace: obj.metadata.namespace.clone(),
        name: obj.metadata.name.clone(),
        revision: fold_revision(&versions),
        service: spec.service,
        selector: spec.selector,
        all_namespaces: spec.all_namespaces,
        include_stdout: spec.include_stdout,
        include_stderr: spec.include_stderr,
        buffer: spec.buffer,
        config_error,
        destination,
    }
}

fn resolve_destination(
    store: &Store,
    ns: &str,
    spec: &LogSinkSpec,
    versions: &mut Vec<u64>,
) -> Result<ResolvedDestination, String> {
    if let Some(l) = &spec.loki {
        let auth = read_optional_secret(store, ns, &l.auth_secret, versions)?;
        let ca_pem = read_optional_secret(store, ns, &l.ca_secret, versions)?;
        return Ok(ResolvedDestination::Loki {
            url: l.url.clone(),
            auth,
            tenant_id: l.tenant_id.clone(),
            ca_pem,
            labels: l.labels.clone(),
        });
    }
    if let Some(o) = &spec.otlp {
        let headers = match read_optional_secret(store, ns, &o.headers_secret, versions)? {
            Some(raw) => parse_headers_secret(&raw)?,
            None => BTreeMap::new(),
        };
        let ca_pem = read_optional_secret(store, ns, &o.ca_secret, versions)?;
        return Ok(ResolvedDestination::Otlp {
            endpoint: o.endpoint.clone(),
            headers,
            ca_pem,
        });
    }
    if let Some(s) = &spec.s3 {
        let ca_pem = read_optional_secret(store, ns, &s.ca_secret, versions)?;
        let (target, secret_key) = if let Some(target_name) = &s.target {
            let key = ObjectKey::new(Kind::BackupTarget, CLUSTER_SCOPE, target_name);
            let bt = store
                .get(&key)
                .map_err(|e| format!("reading BackupTarget {target_name}: {e}"))?
                .ok_or_else(|| format!("BackupTarget {target_name} not found"))?;
            versions.push(bt.metadata.version);
            let bt_spec: BackupTargetSpec = legion_api::parse(&bt.spec)
                .map_err(|e| format!("BackupTarget {target_name}: {e}"))?;
            let mut s3 = bt_spec
                .s3
                .ok_or_else(|| format!("BackupTarget {target_name} is not an S3 target"))?;
            let secret_key = read_secret_utf8(
                store,
                &s3.secret_key_secret.namespace,
                &s3.secret_key_secret.name,
                versions,
            )?;
            s3.prefix = combine_prefix(&s3.prefix, &s.prefix);
            (s3, secret_key)
        } else {
            let auth_secret = s
                .auth_secret
                .as_deref()
                .ok_or_else(|| "s3.authSecret is missing".to_owned())?;
            let secret_key = read_secret_utf8(store, ns, auth_secret, versions)?;
            let target = S3Target {
                endpoint: s.endpoint.clone().unwrap_or_default(),
                region: s
                    .region
                    .clone()
                    .unwrap_or_else(legion_api::backup::s3_region),
                bucket: s.bucket.clone().unwrap_or_default(),
                prefix: s.prefix.clone(),
                access_key_id: s.access_key_id.clone().unwrap_or_default(),
                secret_key_secret: SecretRef {
                    namespace: ns.to_owned(),
                    name: auth_secret.to_owned(),
                },
                virtual_hosted: s.virtual_hosted,
            };
            (target, secret_key)
        };
        return Ok(ResolvedDestination::S3 {
            target,
            secret_key,
            ca_pem,
            compress: s.compress,
        });
    }
    if let Some(sys) = &spec.syslog {
        let ca_pem = read_optional_secret(store, ns, &sys.ca_secret, versions)?;
        return Ok(ResolvedDestination::Syslog {
            address: sys.address.clone(),
            protocol: sys.protocol,
            ca_pem,
            facility: sys.facility,
            app_name: sys.app_name.clone(),
        });
    }
    Err("LogSink has no destination configured".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_headers_secret_in_json_and_line_formats() {
        let from_json =
            parse_headers_secret(r#"{"Authorization":"Bearer abc","X-Tenant":"t1"}"#).unwrap();
        assert_eq!(
            from_json.get("Authorization").map(String::as_str),
            Some("Bearer abc")
        );
        assert_eq!(from_json.get("X-Tenant").map(String::as_str), Some("t1"));

        let from_lines =
            parse_headers_secret("# comment\nAuthorization: Bearer xyz\nX-Key: 123\n").unwrap();
        assert_eq!(
            from_lines.get("Authorization").map(String::as_str),
            Some("Bearer xyz")
        );
        assert_eq!(from_lines.get("X-Key").map(String::as_str), Some("123"));

        assert!(parse_headers_secret("bad line without colon").is_err());
    }

    #[test]
    fn combines_s3_prefixes_cleanly() {
        assert_eq!(combine_prefix("", ""), "");
        assert_eq!(combine_prefix("a/b", ""), "a/b");
        assert_eq!(combine_prefix("", "logs"), "logs");
        assert_eq!(combine_prefix("a/b/", "/logs/"), "a/b/logs");
    }
}
