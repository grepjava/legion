//! Leader-side external & `age`-encrypted `Secret` reconciler (DESIGN.md §6.12).
//!
//! Runs only on the Raft leader (`controller::while_leading`). Watches the store
//! for `Secret` / `BackupTarget` changes and refreshes remote providers
//! (`vault`, `aws`, `s3`) on `spec.external.refreshInterval`, while decrypting
//! `age` ciphertexts on demand whenever ciphertext or `keySecret` changes.
//!
//! Security & reliability guarantees:
//! - On provider failure, the last successfully synced `Secret.spec.data` is
//!   retained untouched so running and newly scheduled pods continue working.
//! - `Secret.status` and audit events never contain plaintext values, tokens,
//!   AWS secret keys, or `age` private keys.
//! - All `authSecret`, `caSecret`, and `keySecret` lookups stay strictly within
//!   the `Secret`'s own namespace (except cluster `BackupTarget` credentials in
//!   `legion-system`, which are gated by `BackupTarget` read RBAC on `Apply`).

use std::collections::{BTreeMap, HashMap};
use std::io::Read;
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use legion_api::audit::Actor;
use legion_api::backup::BackupTargetSpec;
use legion_api::data::{
    AgeSecretSource, AwsSecretSource, DataSpec, ExternalSecret, ExternalSecretState,
    ExternalSecretStatus, MAX_DATA, S3SecretSource, VaultSecretSource,
};
use legion_api::{CLUSTER_SCOPE, Kind, Object, ObjectKey};
use legion_store::{Command, Outcome, Precondition, Store};
use ring::hmac;
use sha2::{Digest, Sha256};
use tokio::sync::watch;

use crate::api::ApiService;
use crate::audit;
use crate::controller::while_leading;

const DEBOUNCE: Duration = Duration::from_millis(100);
const PERIOD: Duration = Duration::from_secs(15);
const HTTP_TIMEOUT: Duration = Duration::from_secs(15);
const BASE_BACKOFF: Duration = Duration::from_secs(10);
const MAX_BACKOFF: Duration = Duration::from_secs(300);
const MAX_ERR_LEN: usize = 256;

/// Per-secret reconciliation state kept in leader memory.
#[derive(Default)]
pub(crate) struct ReconcileState {
    entries: HashMap<(String, String), EntryState>,
}

struct EntryState {
    /// Hash of `spec.external` + referenced dependency Secret payloads.
    input_hash: [u8; 32],
    /// Next instant a remote refresh or error retry is due (`None` for settled `age`).
    next_due: Option<Instant>,
}

/// Runs the external-secrets reconciler whenever this manager leads.
pub async fn run(api: ApiService, closing: watch::Receiver<bool>) {
    let store = api.store.clone();
    let id = api.id;
    while_leading(&store, id, closing, "external-secrets", || {
        lead(api.clone())
    })
    .await
}

async fn lead(api: ApiService) {
    let mut state = ReconcileState::default();
    loop {
        let from = match api.store.applied_version() {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!("external-secrets reading store version: {e}");
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
        };
        let wake = reconcile_once(&api, &mut state, Instant::now()).await;
        let mut watcher = match api.store.watch(from, None) {
            Ok(w) => w,
            Err(_) => continue,
        };
        let now = tokio::time::Instant::now();
        let deadline = wake
            .map(|w| {
                let d = w.saturating_duration_since(Instant::now());
                (now + d).min(now + PERIOD)
            })
            .unwrap_or(now + PERIOD);
        tokio::select! {
            ev = watcher.next() => {
                if ev.is_ok() {
                    tokio::time::sleep(DEBOUNCE).await;
                }
            }
            _ = tokio::time::sleep_until(deadline) => {}
        }
    }
}

/// Performs one reconciliation sweep across all `Secret` objects with
/// `spec.external` and returns the earliest next refresh/retry instant.
pub(crate) async fn reconcile_once(
    api: &ApiService,
    state: &mut ReconcileState,
    now: Instant,
) -> Option<Instant> {
    let secrets = match api.store.list(Kind::Secret, None) {
        Ok(list) => list.objects,
        Err(e) => {
            tracing::warn!("external-secrets listing secrets: {e}");
            return Some(now + Duration::from_secs(5));
        }
    };

    // Index all secrets by (ns, name) for fast dependency hashing and lookup.
    let by_key: BTreeMap<(String, String), &Object> = secrets
        .iter()
        .map(|o| ((o.metadata.namespace.clone(), o.metadata.name.clone()), o))
        .collect();

    let mut live_keys = std::collections::HashSet::new();
    let mut earliest: Option<Instant> = None;

    for obj in &secrets {
        let Ok(spec) = serde_json::from_value::<DataSpec>(obj.spec.clone()) else {
            continue;
        };
        let Some(ext) = spec.external.as_ref() else {
            continue;
        };
        let id = (obj.metadata.namespace.clone(), obj.metadata.name.clone());
        live_keys.insert(id.clone());

        let status: ExternalSecretStatus =
            serde_json::from_value(obj.status.clone()).unwrap_or_default();
        let input_hash = compute_input_hash(&api.store, &obj.metadata.namespace, ext, &by_key);

        let needs_sync = match state.entries.get(&id) {
            None => {
                // First pass after leader election or creation: sync if unsynced,
                // in error, or remote (so refresh schedule starts cleanly).
                spec.data.is_none()
                    || status.state != ExternalSecretState::Synced
                    || ext.is_remote()
            }
            Some(entry) => {
                entry.input_hash != input_hash
                    || (spec.data.is_none() && status.state != ExternalSecretState::Error)
                    || entry.next_due.is_some_and(|due| now >= due)
            }
        };

        if !needs_sync {
            if let Some(due) = state.entries.get(&id).and_then(|e| e.next_due) {
                earliest = Some(earliest.map_or(due, |e| e.min(due)));
            }
            continue;
        }

        let result = sync_one(&api.store, obj, &spec, ext).await;
        let ts = now_rfc3339();
        let provider = ext.provider_name().to_owned();

        let (next_due, audit_result) = match result {
            Ok(bytes) => {
                let b64 = STANDARD.encode(&bytes);
                let digest = short_digest(&bytes);
                let mut updated = obj.clone();
                let mut new_spec = spec.clone();
                let data_changed = new_spec.data.as_deref() != Some(b64.as_str());
                new_spec.data = Some(b64);
                updated.spec = serde_json::to_value(&new_spec).expect("spec serialises");
                let new_status = ExternalSecretStatus {
                    state: ExternalSecretState::Synced,
                    provider,
                    last_sync: Some(ts.clone()),
                    last_attempt: Some(ts),
                    digest,
                    message: String::new(),
                    consecutive_failures: 0,
                };
                updated.status = serde_json::to_value(&new_status).expect("status serialises");
                // Only bump generation if data actually changed.
                let write_res = put_secret(&api.store, obj, updated, data_changed).await;
                if let Err(e) = &write_res {
                    tracing::warn!(
                        "external-secrets writing synced Secret {}/{}: {e}",
                        obj.metadata.namespace,
                        obj.metadata.name
                    );
                }
                let due = ext.effective_refresh_interval().map(|d| now + d);
                (due, write_res.map_err(tonic::Status::internal))
            }
            Err(err_msg) => {
                let failures = status.consecutive_failures.saturating_add(1);
                let clean_msg = scrub_error(&err_msg);
                // Failure retention: keep `obj.spec` (including last good `data`) untouched.
                let mut updated = obj.clone();
                let new_status = ExternalSecretStatus {
                    state: ExternalSecretState::Error,
                    provider,
                    last_sync: status.last_sync.clone(),
                    last_attempt: Some(ts),
                    digest: status.digest.clone(),
                    message: clean_msg.clone(),
                    consecutive_failures: failures,
                };
                updated.status = serde_json::to_value(&new_status).expect("status serialises");
                if let Err(e) = put_secret(&api.store, obj, updated, false).await {
                    tracing::warn!(
                        "external-secrets writing error status for {}/{}: {e}",
                        obj.metadata.namespace,
                        obj.metadata.name
                    );
                }
                let backoff = error_backoff(failures, ext.effective_refresh_interval());
                (
                    Some(now + backoff),
                    Err(tonic::Status::unavailable(clean_msg)),
                )
            }
        };

        api.audit.record(
            Actor {
                kind: "system".to_owned(),
                name: "external-secrets".to_owned(),
            },
            "sync",
            audit::target("Secret", &obj.metadata.namespace, &obj.metadata.name),
            &audit_result,
        );

        state.entries.insert(
            id,
            EntryState {
                input_hash,
                next_due,
            },
        );
        if let Some(due) = next_due {
            earliest = Some(earliest.map_or(due, |e| e.min(due)));
        }
    }

    state.entries.retain(|k, _| live_keys.contains(k));
    earliest
}

async fn put_secret(
    store: &Store,
    original: &Object,
    mut updated: Object,
    bump_generation: bool,
) -> Result<(), String> {
    if bump_generation {
        updated.metadata.generation = original.metadata.generation.saturating_add(1);
    }
    let out = tokio::time::timeout(
        crate::COMMIT_TIMEOUT,
        store.client_write(Command::Put {
            object: updated,
            precondition: Precondition::Version(original.metadata.version),
        }),
    )
    .await
    .map_err(|_| crate::no_quorum().message().to_owned())?
    .map_err(|e| e.to_string())?;
    match out.data {
        Outcome::Written(_) | Outcome::Conflict { .. } => Ok(()),
        other => Err(format!("unexpected store outcome: {other:?}")),
    }
}

fn compute_input_hash(
    store: &Store,
    ns: &str,
    ext: &ExternalSecret,
    by_key: &BTreeMap<(String, String), &Object>,
) -> [u8; 32] {
    let mut h = Sha256::new();
    let ext_json = serde_json::to_vec(ext).unwrap_or_default();
    h.update((ext_json.len() as u64).to_le_bytes());
    h.update(&ext_json);
    for dep in ext.referenced_secrets() {
        h.update(dep.as_bytes());
        h.update(b"\0");
        if let Some(obj) = by_key.get(&(ns.to_owned(), dep.to_owned())) {
            h.update(obj.metadata.version.to_le_bytes());
            if let Ok(spec) = serde_json::from_value::<DataSpec>(obj.spec.clone())
                && let Ok(Some(bytes)) = spec.synced_bytes()
            {
                h.update(Sha256::digest(&bytes));
            }
        } else {
            h.update(b"missing");
        }
    }
    if let Some(target_name) = ext.s3.as_ref().and_then(|s| s.target.as_deref()) {
        h.update(b"target:");
        h.update(target_name.as_bytes());
        if let Ok(Some(bt)) = store.get(&ObjectKey::new(
            Kind::BackupTarget,
            CLUSTER_SCOPE,
            target_name,
        )) {
            h.update(bt.metadata.version.to_le_bytes());
        }
    }
    h.finalize().into()
}

fn error_backoff(failures: u32, refresh_interval: Option<Duration>) -> Duration {
    let shift = failures.saturating_sub(1).min(6);
    let backoff = BASE_BACKOFF.saturating_mul(1u32 << shift).min(MAX_BACKOFF);
    match refresh_interval {
        Some(interval) => backoff.min(interval.max(BASE_BACKOFF)),
        None => backoff,
    }
}

fn short_digest(bytes: &[u8]) -> String {
    let d = Sha256::digest(bytes);
    let mut out = String::with_capacity(7 + 16);
    out.push_str("sha256:");
    for b in &d[..8] {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn now_rfc3339() -> String {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default()
}

fn scrub_error(msg: &str) -> String {
    // Keep only the first line, strip control characters, and truncate.
    let first: String = msg
        .lines()
        .next()
        .unwrap_or("")
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let trimmed = first.trim();
    if trimmed.len() <= MAX_ERR_LEN {
        trimmed.to_owned()
    } else {
        let mut s: String = trimmed.chars().take(MAX_ERR_LEN - 3).collect();
        s.push_str("...");
        s
    }
}

async fn sync_one(
    store: &Store,
    obj: &Object,
    _spec: &DataSpec,
    ext: &ExternalSecret,
) -> Result<Vec<u8>, String> {
    let ns = &obj.metadata.namespace;
    let bytes = if let Some(v) = &ext.vault {
        fetch_vault(store, ns, v).await?
    } else if let Some(a) = &ext.aws {
        fetch_aws(store, ns, a).await?
    } else if let Some(s) = &ext.s3 {
        fetch_s3(store, ns, s).await?
    } else if let Some(age) = &ext.age {
        decrypt_age(store, ns, age)?
    } else {
        return Err("no external secret provider configured".to_owned());
    };
    if bytes.len() > MAX_DATA {
        return Err(format!(
            "synced secret is {} bytes, above the {MAX_DATA}-byte limit",
            bytes.len()
        ));
    }
    Ok(bytes)
}

fn read_ns_secret(store: &Store, ns: &str, name: &str) -> Result<Vec<u8>, String> {
    let obj = store
        .get(&ObjectKey::new(Kind::Secret, ns, name))
        .map_err(|e| format!("reading Secret {ns}/{name}: {e}"))?
        .ok_or_else(|| format!("referenced Secret {ns}/{name} not found"))?;
    let spec: DataSpec =
        serde_json::from_value(obj.spec).map_err(|e| format!("invalid Secret {ns}/{name}: {e}"))?;
    spec.bytes()
        .map_err(|e| format!("Secret {ns}/{name}: {}", e.message))
}

fn build_http_client(
    store: &Store,
    ns: &str,
    ca_secret: Option<&str>,
) -> Result<reqwest::Client, String> {
    let mut builder = reqwest::Client::builder()
        .timeout(HTTP_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none());
    if let Some(ca_name) = ca_secret {
        let pem = read_ns_secret(store, ns, ca_name)?;
        let cert = reqwest::Certificate::from_pem(&pem)
            .map_err(|e| format!("invalid PEM CA in Secret {ns}/{ca_name}: {e}"))?;
        builder = builder.add_root_certificate(cert);
    }
    builder
        .build()
        .map_err(|e| format!("building HTTP client: {e}"))
}

// ---------------------------------------------------------------------------
// 1. HashiCorp Vault / OpenBao
// ---------------------------------------------------------------------------

async fn fetch_vault(store: &Store, ns: &str, v: &VaultSecretSource) -> Result<Vec<u8>, String> {
    let token_bytes = read_ns_secret(store, ns, &v.auth_secret)?;
    let token = String::from_utf8(token_bytes)
        .map_err(|_| format!("Vault authSecret {ns}/{} is not UTF-8", v.auth_secret))?
        .trim()
        .to_owned();
    if token.is_empty() {
        return Err(format!("Vault authSecret {ns}/{} is empty", v.auth_secret));
    }
    let client = build_http_client(store, ns, v.ca_secret.as_deref())?;
    let url = format!("{}/v1/{}", v.addr, v.path);
    let mut req = client.get(&url).header("X-Vault-Token", &token);
    if let Some(vns) = v.namespace.as_deref().filter(|s| !s.is_empty()) {
        req = req.header("X-Vault-Namespace", vns);
    }
    let resp = req
        .send()
        .await
        .map_err(|e| format!("Vault request failed: {e}"))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(format!("Vault returned HTTP {}", status.as_u16()));
    }
    let body: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| format!("decoding Vault JSON response: {e}"))?;
    // Support KV v2 (`data.data`) and KV v1 (`data`).
    let secret_obj = body
        .get("data")
        .and_then(|d| {
            if d.get("data").is_some_and(|inner| inner.is_object()) && d.get("metadata").is_some() {
                d.get("data")
            } else {
                Some(d)
            }
        })
        .ok_or_else(|| "Vault response missing `data` field".to_owned())?;
    extract_value(secret_obj, v.key.as_deref())
}

// ---------------------------------------------------------------------------
// 2. AWS Secrets Manager (SigV4 GetSecretValue)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
struct AwsCreds {
    access_key_id: String,
    secret_access_key: String,
    session_token: Option<String>,
}

fn parse_aws_creds(raw: &[u8], label: &str) -> Result<AwsCreds, String> {
    let text = std::str::from_utf8(raw)
        .map_err(|_| format!("credentials Secret {label} is not UTF-8"))?
        .trim();
    if text.starts_with('{') {
        let v: serde_json::Value = serde_json::from_str(text)
            .map_err(|e| format!("credentials Secret {label}: invalid JSON: {e}"))?;
        let access = v["accessKeyId"]
            .as_str()
            .or_else(|| v["access_key_id"].as_str())
            .or_else(|| v["AWS_ACCESS_KEY_ID"].as_str())
            .unwrap_or("")
            .trim()
            .to_owned();
        let secret = v["secretAccessKey"]
            .as_str()
            .or_else(|| v["secret_access_key"].as_str())
            .or_else(|| v["AWS_SECRET_ACCESS_KEY"].as_str())
            .unwrap_or("")
            .trim()
            .to_owned();
        let token = v["sessionToken"]
            .as_str()
            .or_else(|| v["session_token"].as_str())
            .or_else(|| v["AWS_SESSION_TOKEN"].as_str())
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        if access.is_empty() || secret.is_empty() {
            return Err(format!(
                "credentials Secret {label}: JSON must include accessKeyId and secretAccessKey"
            ));
        }
        return Ok(AwsCreds {
            access_key_id: access,
            secret_access_key: secret,
            session_token: token,
        });
    }
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    let access = lines.next().unwrap_or("").to_owned();
    let secret = lines.next().unwrap_or("").to_owned();
    let token = lines.next().map(str::to_owned);
    if access.is_empty() || secret.is_empty() {
        return Err(format!(
            "credentials Secret {label}: expected JSON or two lines (ACCESS_KEY_ID\\nSECRET_ACCESS_KEY)"
        ));
    }
    Ok(AwsCreds {
        access_key_id: access,
        secret_access_key: secret,
        session_token: token,
    })
}

async fn fetch_aws(store: &Store, ns: &str, a: &AwsSecretSource) -> Result<Vec<u8>, String> {
    let raw_creds = read_ns_secret(store, ns, &a.auth_secret)?;
    let creds = parse_aws_creds(&raw_creds, &format!("{ns}/{}", a.auth_secret))?;
    let client = build_http_client(store, ns, a.ca_secret.as_deref())?;

    let endpoint = a
        .endpoint
        .clone()
        .unwrap_or_else(|| format!("https://secretsmanager.{}.amazonaws.com", a.region));
    let (host, path) = split_url_host_path(&endpoint)?;

    let mut payload_obj = serde_json::json!({ "SecretId": a.secret_id });
    if let Some(stage) = a.version_stage.as_deref().filter(|s| !s.is_empty()) {
        payload_obj["VersionStage"] = serde_json::Value::String(stage.to_owned());
    }
    let body = serde_json::to_vec(&payload_obj).expect("json");
    let content_type = "application/x-amz-json-1.1";
    let target = "secretsmanager.GetSecretValue";

    let mut extra_headers = vec![
        ("content-type", content_type.to_owned()),
        ("x-amz-target", target.to_owned()),
    ];
    if let Some(tok) = &creds.session_token {
        extra_headers.push(("x-amz-security-token", tok.clone()));
    }
    let signed = sigv4_sign(
        "POST",
        &host,
        &path,
        "",
        &body,
        &a.region,
        "secretsmanager",
        &creds,
        &extra_headers,
    );

    let url = format!(
        "{endpoint}{}",
        if path == "/" && endpoint.ends_with('/') {
            ""
        } else {
            &path
        }
    );
    let mut req = client
        .post(&url)
        .header("content-type", content_type)
        .header("x-amz-target", target)
        .header("x-amz-date", &signed.amz_date)
        .header("x-amz-content-sha256", &signed.payload_hash)
        .header("authorization", &signed.authorization)
        .body(body);
    if let Some(tok) = &creds.session_token {
        req = req.header("x-amz-security-token", tok);
    }

    let resp = req
        .send()
        .await
        .map_err(|e| format!("AWS Secrets Manager request failed: {e}"))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(format!(
            "AWS Secrets Manager returned HTTP {}",
            status.as_u16()
        ));
    }
    let v: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| format!("decoding AWS Secrets Manager response: {e}"))?;
    if let Some(secret_str) = v.get("SecretString").and_then(|s| s.as_str()) {
        if let Some(key) = a.key.as_deref() {
            let parsed: serde_json::Value = serde_json::from_str(secret_str)
                .map_err(|e| format!("AWS SecretString is not JSON for key {key:?}: {e}"))?;
            return extract_value(&parsed, Some(key));
        }
        return Ok(secret_str.as_bytes().to_vec());
    }
    if let Some(secret_bin) = v.get("SecretBinary").and_then(|s| s.as_str()) {
        if a.key.is_some() {
            return Err("AWS SecretBinary cannot be indexed with `key`".to_owned());
        }
        return STANDARD
            .decode(secret_bin)
            .map_err(|e| format!("decoding AWS SecretBinary: {e}"));
    }
    Err("AWS Secrets Manager response contained neither SecretString nor SecretBinary".to_owned())
}

// ---------------------------------------------------------------------------
// 3. S3-compatible object (cluster BackupTarget or inline namespace-scoped)
// ---------------------------------------------------------------------------

async fn fetch_s3(store: &Store, ns: &str, s: &S3SecretSource) -> Result<Vec<u8>, String> {
    let (endpoint, region, bucket, creds, key_path, virtual_hosted) =
        if let Some(target_name) = &s.target {
            let bt_obj = store
                .get(&ObjectKey::new(
                    Kind::BackupTarget,
                    CLUSTER_SCOPE,
                    target_name,
                ))
                .map_err(|e| format!("reading BackupTarget {target_name}: {e}"))?
                .ok_or_else(|| format!("BackupTarget {target_name} not found"))?;
            let bt: BackupTargetSpec = serde_json::from_value(bt_obj.spec)
                .map_err(|e| format!("invalid BackupTarget {target_name}: {e}"))?;
            let s3t = bt
                .s3
                .ok_or_else(|| format!("BackupTarget {target_name} is not an S3 target"))?;
            let secret_key = read_ns_secret(
                store,
                &s3t.secret_key_secret.namespace,
                &s3t.secret_key_secret.name,
            )?;
            let secret_str = String::from_utf8(secret_key)
                .map_err(|_| format!("BackupTarget {target_name} secret is not UTF-8"))?
                .trim()
                .to_owned();
            let creds = AwsCreds {
                access_key_id: s3t.access_key_id,
                secret_access_key: secret_str,
                session_token: None,
            };
            let ep = if s3t.endpoint.is_empty() {
                format!("https://s3.{}.amazonaws.com", s3t.region)
            } else {
                s3t.endpoint.trim_end_matches('/').to_owned()
            };
            let key_path = if s3t.prefix.trim_matches('/').is_empty() {
                s.key.clone()
            } else {
                format!("{}/{}", s3t.prefix.trim_matches('/'), s.key)
            };
            (
                ep,
                s3t.region,
                s3t.bucket,
                creds,
                key_path,
                s3t.virtual_hosted,
            )
        } else {
            let ep = s
                .endpoint
                .clone()
                .ok_or_else(|| "s3.endpoint is required".to_owned())?;
            let bucket = s
                .bucket
                .clone()
                .ok_or_else(|| "s3.bucket is required".to_owned())?;
            let region = s.region.clone().unwrap_or_else(|| "us-east-1".to_owned());
            let auth_name = s
                .auth_secret
                .as_deref()
                .ok_or_else(|| "s3.authSecret is required".to_owned())?;
            let raw_creds = read_ns_secret(store, ns, auth_name)?;
            let creds = parse_aws_creds(&raw_creds, &format!("{ns}/{auth_name}"))?;
            (ep, region, bucket, creds, s.key.clone(), false)
        };

    let client = build_http_client(store, ns, s.ca_secret.as_deref())?;
    let (mut host, base_path) = split_url_host_path(&endpoint)?;
    let encoded_key = encode_s3_path(&key_path);
    let base_trimmed = base_path.trim_end_matches('/');
    let req_path = if virtual_hosted {
        host = format!("{bucket}.{host}");
        format!("{base_trimmed}/{encoded_key}")
    } else {
        format!("{base_trimmed}/{bucket}/{encoded_key}")
    };

    let mut extra_headers = Vec::new();
    if let Some(tok) = &creds.session_token {
        extra_headers.push(("x-amz-security-token", tok.clone()));
    }
    let signed = sigv4_sign(
        "GET",
        &host,
        &req_path,
        "",
        b"",
        &region,
        "s3",
        &creds,
        &extra_headers,
    );

    let scheme = endpoint
        .split_once("://")
        .map(|(sc, _)| sc)
        .unwrap_or("https");
    let url = format!("{scheme}://{host}{req_path}");
    let mut req = client
        .get(&url)
        .header("x-amz-date", &signed.amz_date)
        .header("x-amz-content-sha256", &signed.payload_hash)
        .header("authorization", &signed.authorization);
    if let Some(tok) = &creds.session_token {
        req = req.header("x-amz-security-token", tok);
    }

    let resp = req
        .send()
        .await
        .map_err(|e| format!("S3 GET failed: {e}"))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(format!("S3 returned HTTP {}", status.as_u16()));
    }
    let body = resp
        .bytes()
        .await
        .map_err(|e| format!("reading S3 object body: {e}"))?;
    if body.len() > MAX_DATA {
        return Err(format!(
            "S3 object is {} bytes, above the {MAX_DATA}-byte limit",
            body.len()
        ));
    }
    if let Some(jk) = s.json_key.as_deref() {
        let parsed: serde_json::Value = serde_json::from_slice(&body)
            .map_err(|e| format!("S3 object is not valid JSON for jsonKey {jk:?}: {e}"))?;
        return extract_value(&parsed, Some(jk));
    }
    Ok(body.to_vec())
}

// ---------------------------------------------------------------------------
// 4. age v1 decryption
// ---------------------------------------------------------------------------

fn decrypt_age(store: &Store, ns: &str, src: &AgeSecretSource) -> Result<Vec<u8>, String> {
    let key_bytes = read_ns_secret(store, ns, &src.key_secret)?;
    decrypt_age_raw(&src.ciphertext, &key_bytes)
}

/// Pure `age` v1 decryption helper (armored or base64 binary ciphertext).
pub fn decrypt_age_raw(ciphertext: &str, key_file_bytes: &[u8]) -> Result<Vec<u8>, String> {
    let identity_file = age::IdentityFile::from_buffer(std::io::Cursor::new(key_file_bytes))
        .map_err(|e| format!("parsing age keySecret: {e}"))?;
    let identities = identity_file
        .into_identities()
        .map_err(|e| format!("reading age identities: {e}"))?;
    if identities.is_empty() {
        return Err("age keySecret contains no AGE-SECRET-KEY-1 identities".to_owned());
    }

    let trimmed = ciphertext.trim();
    let binary = if trimmed.starts_with("-----BEGIN AGE ENCRYPTED FILE-----") {
        let mut reader = age::armor::ArmoredReader::new(std::io::Cursor::new(trimmed.as_bytes()));
        let mut buf = Vec::new();
        reader
            .read_to_end(&mut buf)
            .map_err(|e| format!("decoding ASCII-armored age ciphertext: {e}"))?;
        buf
    } else {
        STANDARD
            .decode(trimmed.replace(['\r', '\n', ' '], ""))
            .map_err(|e| format!("decoding base64 age ciphertext: {e}"))?
    };

    let decryptor = age::Decryptor::new(std::io::Cursor::new(&binary))
        .map_err(|e| format!("invalid age ciphertext: {e}"))?;
    let mut reader = decryptor
        .decrypt(identities.iter().map(|i| i.as_ref() as &dyn age::Identity))
        .map_err(|e| format!("age decryption failed: {e}"))?;

    let mut plain = Vec::new();
    let mut limited = (&mut reader).take((MAX_DATA + 1) as u64);
    limited
        .read_to_end(&mut plain)
        .map_err(|e| format!("reading decrypted age plaintext: {e}"))?;
    if plain.len() > MAX_DATA {
        return Err(format!(
            "decrypted age secret exceeds {MAX_DATA}-byte limit"
        ));
    }
    Ok(plain)
}

// ---------------------------------------------------------------------------
// Shared JSON field extraction & AWS SigV4 signing helpers
// ---------------------------------------------------------------------------

fn extract_value(obj: &serde_json::Value, key: Option<&str>) -> Result<Vec<u8>, String> {
    match key {
        None => serde_json::to_vec(obj).map_err(|e| format!("serialising secret JSON: {e}")),
        Some(k) => {
            let val = obj
                .get(k)
                .ok_or_else(|| format!("key {k:?} not found in secret payload"))?;
            match val {
                serde_json::Value::String(s) => Ok(s.as_bytes().to_vec()),
                serde_json::Value::Null => Err(format!("key {k:?} is null")),
                other => Ok(other.to_string().into_bytes()),
            }
        }
    }
}

fn split_url_host_path(url: &str) -> Result<(String, String), String> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .ok_or_else(|| format!("invalid HTTP(S) URL: {url}"))?;
    let (host, path) = match rest.split_once('/') {
        Some((h, p)) => (h.to_owned(), format!("/{p}")),
        None => (rest.to_owned(), "/".to_owned()),
    };
    if host.is_empty() {
        return Err(format!("URL missing host: {url}"));
    }
    Ok((host, path))
}

fn encode_s3_path(key: &str) -> String {
    key.split('/')
        .map(|seg| {
            let mut out = String::new();
            for b in seg.bytes() {
                if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
                    out.push(b as char);
                } else {
                    use std::fmt::Write;
                    let _ = write!(&mut out, "%{b:02X}");
                }
            }
            out
        })
        .collect::<Vec<_>>()
        .join("/")
}

struct SigV4Result {
    amz_date: String,
    payload_hash: String,
    authorization: String,
}

#[allow(clippy::too_many_arguments)]
fn sigv4_sign(
    method: &str,
    host: &str,
    canonical_uri: &str,
    canonical_query: &str,
    payload: &[u8],
    region: &str,
    service: &str,
    creds: &AwsCreds,
    extra_headers: &[(&str, String)],
) -> SigV4Result {
    let now = time::OffsetDateTime::now_utc();
    let date_stamp = format!(
        "{:04}{:02}{:02}",
        now.year(),
        u8::from(now.month()),
        now.day()
    );
    let amz_date = format!(
        "{date_stamp}T{:02}{:02}{:02}Z",
        now.hour(),
        now.minute(),
        now.second()
    );
    let payload_hash = hex_lower(&Sha256::digest(payload));

    let mut headers: BTreeMap<String, String> = BTreeMap::new();
    headers.insert("host".to_owned(), host.to_owned());
    headers.insert("x-amz-content-sha256".to_owned(), payload_hash.clone());
    headers.insert("x-amz-date".to_owned(), amz_date.clone());
    for (k, v) in extra_headers {
        headers.insert(k.to_ascii_lowercase(), v.trim().to_owned());
    }

    let mut canonical_headers = String::new();
    let mut signed_headers_vec = Vec::with_capacity(headers.len());
    for (k, v) in &headers {
        canonical_headers.push_str(k);
        canonical_headers.push(':');
        canonical_headers.push_str(v);
        canonical_headers.push('\n');
        signed_headers_vec.push(k.as_str());
    }
    let signed_headers = signed_headers_vec.join(";");

    let canonical_request = format!(
        "{method}\n{canonical_uri}\n{canonical_query}\n{canonical_headers}\n{signed_headers}\n{payload_hash}"
    );
    let scope = format!("{date_stamp}/{region}/{service}/aws4_request");
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
        hex_lower(&Sha256::digest(canonical_request.as_bytes()))
    );

    let k_date = hmac_sha256(
        format!("AWS4{}", creds.secret_access_key).as_bytes(),
        date_stamp.as_bytes(),
    );
    let k_region = hmac_sha256(&k_date, region.as_bytes());
    let k_service = hmac_sha256(&k_region, service.as_bytes());
    let k_signing = hmac_sha256(&k_service, b"aws4_request");
    let signature = hex_lower(&hmac_sha256(&k_signing, string_to_sign.as_bytes()));

    let authorization = format!(
        "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={signature}",
        creds.access_key_id
    );
    SigV4Result {
        amz_date,
        payload_hash,
        authorization,
    }
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    let k = hmac::Key::new(hmac::HMAC_SHA256, key);
    hmac::sign(&k, data).as_ref().to_vec()
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use age::secrecy::ExposeSecret;
    use std::io::Write;

    #[test]
    fn age_decrypt_armored_and_binary_and_rejects_wrong_key() {
        let id = age::x25519::Identity::generate();
        let pubkey = id.to_public();
        let key_file = format!(
            "# created by test\n# public key: {pubkey}\n{}\n",
            id.to_string().expose_secret()
        );

        // Armored ciphertext
        let enc = age::Encryptor::with_recipients(std::iter::once(&pubkey as &dyn age::Recipient))
            .expect("encryptor");
        let mut armored = Vec::new();
        {
            let armor_w = age::armor::ArmoredWriter::wrap_output(
                &mut armored,
                age::armor::Format::AsciiArmor,
            )
            .unwrap();
            let mut w = enc.wrap_output(armor_w).unwrap();
            w.write_all(b"s3cr3t-db-password").unwrap();
            w.finish().unwrap().finish().unwrap();
        }
        let armored_str = String::from_utf8(armored).unwrap();
        assert!(armored_str.starts_with("-----BEGIN AGE ENCRYPTED FILE-----"));
        assert_eq!(
            decrypt_age_raw(&armored_str, key_file.as_bytes()).unwrap(),
            b"s3cr3t-db-password"
        );

        // Base64 binary ciphertext
        let enc2 = age::Encryptor::with_recipients(std::iter::once(&pubkey as &dyn age::Recipient))
            .expect("encryptor");
        let mut bin = Vec::new();
        {
            let mut w = enc2.wrap_output(&mut bin).unwrap();
            w.write_all(b"binary-secret-payload").unwrap();
            w.finish().unwrap();
        }
        let b64 = STANDARD.encode(&bin);
        assert_eq!(
            decrypt_age_raw(&b64, key_file.as_bytes()).unwrap(),
            b"binary-secret-payload"
        );

        // Wrong key fails
        let wrong = age::x25519::Identity::generate();
        let wrong_file = format!("{}\n", wrong.to_string().expose_secret());
        assert!(decrypt_age_raw(&armored_str, wrong_file.as_bytes()).is_err());
    }

    #[test]
    fn parse_aws_creds_handles_json_and_two_line_formats() {
        let json = br#"{"accessKeyId":"AKIA1","secretAccessKey":"SEC1","sessionToken":"TOK1"}"#;
        assert_eq!(
            parse_aws_creds(json, "test").unwrap(),
            AwsCreds {
                access_key_id: "AKIA1".into(),
                secret_access_key: "SEC1".into(),
                session_token: Some("TOK1".into()),
            }
        );

        let lines = b"AKIA2\nSEC2\n";
        assert_eq!(
            parse_aws_creds(lines, "test").unwrap(),
            AwsCreds {
                access_key_id: "AKIA2".into(),
                secret_access_key: "SEC2".into(),
                session_token: None,
            }
        );

        assert!(parse_aws_creds(b"ONLYONE", "test").is_err());
    }

    #[test]
    fn extract_value_reads_strings_numbers_and_full_json() {
        let obj = serde_json::json!({ "password": "pw", "port": 5432 });
        assert_eq!(extract_value(&obj, Some("password")).unwrap(), b"pw");
        assert_eq!(extract_value(&obj, Some("port")).unwrap(), b"5432");
        assert!(extract_value(&obj, Some("missing")).is_err());
        let full = extract_value(&obj, None).unwrap();
        let parsed: serde_json::Value = serde_json::from_slice(&full).unwrap();
        assert_eq!(parsed, obj);
    }

    #[test]
    fn sigv4_produces_well_formed_authorization_header() {
        let creds = AwsCreds {
            access_key_id: "AKIAEXAMPLE".into(),
            secret_access_key: "SECRETEXAMPLE".into(),
            session_token: None,
        };
        let res = sigv4_sign(
            "POST",
            "secretsmanager.us-east-1.amazonaws.com",
            "/",
            "",
            br#"{"SecretId":"prod/db"}"#,
            "us-east-1",
            "secretsmanager",
            &creds,
            &[
                ("content-type", "application/x-amz-json-1.1".into()),
                ("x-amz-target", "secretsmanager.GetSecretValue".into()),
            ],
        );
        assert!(
            res.authorization
                .starts_with("AWS4-HMAC-SHA256 Credential=AKIAEXAMPLE/")
        );
        assert!(
            res.authorization
                .contains("/us-east-1/secretsmanager/aws4_request")
        );
        assert!(res.authorization.contains(
            "SignedHeaders=content-type;host;x-amz-content-sha256;x-amz-date;x-amz-target"
        ));
    }

    #[test]
    fn scrub_error_truncates_and_strips_newlines() {
        let long = format!("line1\twith\nsecret=abc\n{}", "x".repeat(400));
        let clean = scrub_error(&long);
        assert!(!clean.contains('\n'));
        assert!(!clean.contains("secret=abc"));
        assert!(clean.len() <= MAX_ERR_LEN);
    }
}
