//! `Secret` and `Config`: one opaque value each, as in Swarm. Containers get
//! it as a read-only file or an environment variable.
//!
//! Manifests give either `data` (base64) or `text`; the stored spec always
//! holds `data`. A `Secret` may instead set `external` (DESIGN.md §6.12) to
//! sync its value from HashiCorp Vault / OpenBao, AWS Secrets Manager, S3, or
//! an `age`-encrypted ciphertext on the leader; the synced bytes are stored in
//! `data` and retained across transient provider failures.

use std::time::Duration as StdDuration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};

use crate::admit::check_name;
use crate::admit::{Invalid, Spec};
use crate::quantity::Duration;

/// Largest value accepted, as in Swarm.
pub const MAX_DATA: usize = 500 * 1024;

/// Task metadata label recording the content digest of referenced `Config` and
/// `Secret` objects when `Service.spec.update.rollOnDataChange` is `true`
/// (DESIGN.md §6.12).
pub const LABEL_DATA_DIGEST: &str = "legion.data-digest";

/// Shortest allowed `external.refreshInterval` for remote secret providers.
pub const MIN_EXTERNAL_INTERVAL: StdDuration = StdDuration::from_secs(10);
/// Default `external.refreshInterval` for remote secret providers (5 minutes).
pub const DEFAULT_EXTERNAL_INTERVAL: StdDuration = StdDuration::from_secs(300);
/// Longest allowed `external.refreshInterval` (24 hours).
pub const MAX_EXTERNAL_INTERVAL: StdDuration = StdDuration::from_secs(24 * 3600);

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DataSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// External or `age`-encrypted source (valid on `Secret` only; rejected on `Config`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external: Option<ExternalSecret>,
}

pub type SecretSpec = DataSpec;
pub type ConfigSpec = DataSpec;

/// External secret sync / decryption configuration (DESIGN.md §6.12).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExternalSecret {
    /// How often the leader refreshes remote providers (`vault`, `aws`, `s3`).
    /// Defaults to `5m` (`10s`..=`24h`). Ignored for `age` (decrypted on change).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_interval: Option<Duration>,
    /// Timestamp marker written by `legion secret sync` to trigger immediate refresh.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_requested_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vault: Option<VaultSecretSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aws: Option<AwsSecretSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub s3: Option<S3SecretSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub age: Option<AgeSecretSource>,
}

/// HashiCorp Vault / OpenBao KV v1 or KV v2 secret source.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VaultSecretSource {
    /// Base URL, e.g. `https://vault.internal:8200`.
    pub addr: String,
    /// Path below `/v1/`, e.g. `secret/data/shop/db` (KV v2) or `secret/shop/db` (KV v1).
    pub path: String,
    /// Optional field to extract from the returned JSON object; if omitted, the
    /// full secret JSON object is stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Optional Vault Enterprise namespace (`X-Vault-Namespace`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    /// Name of a `Secret` in the same namespace containing the Vault token.
    pub auth_secret: String,
    /// Optional `Secret` in the same namespace containing a PEM CA bundle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_secret: Option<String>,
}

/// AWS Secrets Manager source (SigV4 `secretsmanager.GetSecretValue`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AwsSecretSource {
    pub region: String,
    pub secret_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version_stage: Option<String>,
    /// Optional JSON field to extract from `SecretString`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Optional custom endpoint URL (VPC endpoint, LocalStack, mock server).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// Name of a `Secret` in the same namespace holding AWS credentials
    /// (JSON `{accessKeyId, secretAccessKey, sessionToken?}` or `ACCESS_KEY\nSECRET_KEY`).
    pub auth_secret: String,
    /// Optional `Secret` in the same namespace containing a PEM CA bundle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_secret: Option<String>,
}

/// S3-compatible object source (reusing a cluster `BackupTarget` or inline
/// namespace-scoped endpoint + bucket + credentials).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct S3SecretSource {
    /// Name of an existing cluster-scoped `BackupTarget` with `spec.s3`
    /// (requires `BackupTarget` read permission on `Apply`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// Inline S3 endpoint URL (when `target` is not set).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// Inline S3 region (when `target` is not set, defaults to `us-east-1`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    /// Inline S3 bucket (when `target` is not set).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bucket: Option<String>,
    /// Inline credentials `Secret` in the same namespace (JSON or `KEY\nSECRET`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_secret: Option<String>,
    /// Optional `Secret` in the same namespace containing a PEM CA bundle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_secret: Option<String>,
    /// Object key within the bucket.
    pub key: String,
    /// Optional JSON field to extract if the S3 object is a JSON object.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub json_key: Option<String>,
}

/// `age` v1 encrypted ciphertext decrypted on the leader using a same-namespace
/// identity `Secret` (`AGE-SECRET-KEY-1...`), safe to commit in GitOps repos.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AgeSecretSource {
    /// ASCII-armored (`-----BEGIN AGE ENCRYPTED FILE-----`) or standard base64
    /// encoding of binary `age` v1 ciphertext.
    pub ciphertext: String,
    /// Name of a `Secret` in the same namespace holding one or more
    /// `AGE-SECRET-KEY-1...` identity lines.
    pub key_secret: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExternalSecretState {
    #[default]
    Pending,
    Synced,
    Error,
}

impl ExternalSecretState {
    pub fn as_str(self) -> &'static str {
        match self {
            ExternalSecretState::Pending => "pending",
            ExternalSecretState::Synced => "synced",
            ExternalSecretState::Error => "error",
        }
    }
}

/// Status of a `Secret` with `spec.external` (never contains secret material).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalSecretStatus {
    pub state: ExternalSecretState,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub provider: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_sync: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_attempt: Option<String>,
    /// Short non-reversible fingerprint (`sha256:<16-hex>`) of the synced value.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub digest: String,
    /// Sanitized error message when `state == error` (empty when synced).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub message: String,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub consecutive_failures: u32,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

impl ExternalSecret {
    pub fn provider_name(&self) -> &'static str {
        if self.vault.is_some() {
            "vault"
        } else if self.aws.is_some() {
            "aws"
        } else if self.s3.is_some() {
            "s3"
        } else if self.age.is_some() {
            "age"
        } else {
            "unknown"
        }
    }

    /// True if this source requires periodic polling from a remote endpoint.
    pub fn is_remote(&self) -> bool {
        self.vault.is_some() || self.aws.is_some() || self.s3.is_some()
    }

    /// Refresh interval for remote providers; `None` for local `age` decryption.
    pub fn effective_refresh_interval(&self) -> Option<StdDuration> {
        if !self.is_remote() {
            return None;
        }
        Some(
            self.refresh_interval
                .map(|d| d.as_std())
                .unwrap_or(DEFAULT_EXTERNAL_INTERVAL),
        )
    }

    /// Same-namespace `Secret` names this external source depends on (auth, CA, or
    /// decryption key), so changes to them trigger an immediate re-sync.
    pub fn referenced_secrets(&self) -> Vec<&str> {
        let mut out = Vec::new();
        if let Some(v) = &self.vault {
            out.push(v.auth_secret.as_str());
            if let Some(ca) = &v.ca_secret {
                out.push(ca.as_str());
            }
        }
        if let Some(a) = &self.aws {
            out.push(a.auth_secret.as_str());
            if let Some(ca) = &a.ca_secret {
                out.push(ca.as_str());
            }
        }
        if let Some(s) = &self.s3 {
            if let Some(auth) = &s.auth_secret {
                out.push(auth.as_str());
            }
            if let Some(ca) = &s.ca_secret {
                out.push(ca.as_str());
            }
        }
        if let Some(age) = &self.age {
            out.push(age.key_secret.as_str());
        }
        out
    }

    /// True if both external configs point to the exact same underlying source
    /// (ignoring `refreshInterval` and `syncRequestedAt`).
    pub fn same_source(&self, other: &Self) -> bool {
        self.vault == other.vault
            && self.aws == other.aws
            && self.s3 == other.s3
            && self.age == other.age
    }

    pub fn admit(&mut self, path: &str) -> Result<(), Invalid> {
        let count = usize::from(self.vault.is_some())
            + usize::from(self.aws.is_some())
            + usize::from(self.s3.is_some())
            + usize::from(self.age.is_some());
        if count != 1 {
            return Err(Invalid::new(
                path,
                "set exactly one of `vault`, `aws`, `s3`, and `age`",
            ));
        }
        if let Some(interval) = self.refresh_interval {
            let std = interval.as_std();
            if std < MIN_EXTERNAL_INTERVAL || std > MAX_EXTERNAL_INTERVAL {
                return Err(Invalid::new(
                    format!("{path}.refreshInterval"),
                    "must be between 10s and 24h",
                ));
            }
        }
        if let Some(v) = &mut self.vault {
            v.addr = v.addr.trim().trim_end_matches('/').to_owned();
            if !is_http_url(&v.addr) {
                return Err(Invalid::new(
                    format!("{path}.vault.addr"),
                    "must be an http:// or https:// URL",
                ));
            }
            v.path = v.path.trim().trim_start_matches('/').to_owned();
            if v.path.is_empty() || v.path.contains("..") {
                return Err(Invalid::new(
                    format!("{path}.vault.path"),
                    "must be a non-empty Vault path without `..`",
                ));
            }
            if v.key.as_deref().is_some_and(|k| k.trim().is_empty()) {
                return Err(Invalid::new(
                    format!("{path}.vault.key"),
                    "must not be empty when set",
                ));
            }
            check_name(&format!("{path}.vault.authSecret"), &v.auth_secret)?;
            if let Some(ca) = &v.ca_secret {
                check_name(&format!("{path}.vault.caSecret"), ca)?;
            }
        }
        if let Some(a) = &mut self.aws {
            a.region = a.region.trim().to_owned();
            if a.region.is_empty()
                || !a
                    .region
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            {
                return Err(Invalid::new(
                    format!("{path}.aws.region"),
                    "must be a valid AWS region (e.g. us-east-1)",
                ));
            }
            a.secret_id = a.secret_id.trim().to_owned();
            if a.secret_id.is_empty() {
                return Err(Invalid::new(
                    format!("{path}.aws.secretId"),
                    "must not be empty",
                ));
            }
            if let Some(ep) = &mut a.endpoint {
                *ep = ep.trim().trim_end_matches('/').to_owned();
                if !is_http_url(ep) {
                    return Err(Invalid::new(
                        format!("{path}.aws.endpoint"),
                        "must be an http:// or https:// URL",
                    ));
                }
            }
            if a.key.as_deref().is_some_and(|k| k.trim().is_empty()) {
                return Err(Invalid::new(
                    format!("{path}.aws.key"),
                    "must not be empty when set",
                ));
            }
            check_name(&format!("{path}.aws.authSecret"), &a.auth_secret)?;
            if let Some(ca) = &a.ca_secret {
                check_name(&format!("{path}.aws.caSecret"), ca)?;
            }
        }
        if let Some(s) = &mut self.s3 {
            s.key = s.key.trim().trim_start_matches('/').to_owned();
            if s.key.is_empty() {
                return Err(Invalid::new(format!("{path}.s3.key"), "must not be empty"));
            }
            if s.json_key.as_deref().is_some_and(|k| k.trim().is_empty()) {
                return Err(Invalid::new(
                    format!("{path}.s3.jsonKey"),
                    "must not be empty when set",
                ));
            }
            if let Some(target) = &s.target {
                check_name(&format!("{path}.s3.target"), target)?;
                if s.endpoint.is_some()
                    || s.bucket.is_some()
                    || s.region.is_some()
                    || s.auth_secret.is_some()
                {
                    return Err(Invalid::new(
                        format!("{path}.s3"),
                        "cannot mix `target` with inline `endpoint`/`bucket`/`region`/`authSecret`",
                    ));
                }
            } else {
                let Some(ep) = &mut s.endpoint else {
                    return Err(Invalid::new(
                        format!("{path}.s3"),
                        "set either `target` or inline `endpoint`, `bucket`, and `authSecret`",
                    ));
                };
                *ep = ep.trim().trim_end_matches('/').to_owned();
                if !is_http_url(ep) {
                    return Err(Invalid::new(
                        format!("{path}.s3.endpoint"),
                        "must be an http:// or https:// URL",
                    ));
                }
                let Some(bucket) = &mut s.bucket else {
                    return Err(Invalid::new(
                        format!("{path}.s3.bucket"),
                        "must be set when `target` is omitted",
                    ));
                };
                *bucket = bucket.trim().to_owned();
                if bucket.is_empty() || bucket.contains('/') {
                    return Err(Invalid::new(
                        format!("{path}.s3.bucket"),
                        "must be a valid bucket name",
                    ));
                }
                let Some(auth) = &s.auth_secret else {
                    return Err(Invalid::new(
                        format!("{path}.s3.authSecret"),
                        "must be set when `target` is omitted",
                    ));
                };
                check_name(&format!("{path}.s3.authSecret"), auth)?;
                if let Some(r) = &mut s.region {
                    *r = r.trim().to_owned();
                    if r.is_empty() {
                        return Err(Invalid::new(
                            format!("{path}.s3.region"),
                            "must not be empty",
                        ));
                    }
                }
            }
            if let Some(ca) = &s.ca_secret {
                check_name(&format!("{path}.s3.caSecret"), ca)?;
            }
        }
        if let Some(age) = &mut self.age {
            age.ciphertext = age.ciphertext.trim().to_owned();
            if age.ciphertext.is_empty() {
                return Err(Invalid::new(
                    format!("{path}.age.ciphertext"),
                    "must not be empty",
                ));
            }
            if age.ciphertext.len() > MAX_DATA * 2 {
                return Err(Invalid::new(
                    format!("{path}.age.ciphertext"),
                    "ciphertext exceeds maximum allowed size",
                ));
            }
            check_name(&format!("{path}.age.keySecret"), &age.key_secret)?;
        }
        Ok(())
    }
}

fn is_http_url(url: &str) -> bool {
    url.strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .is_some_and(|rest| !rest.is_empty() && !rest.starts_with('/'))
}

impl DataSpec {
    /// True if this spec is backed by an external / encrypted source.
    pub fn is_external(&self) -> bool {
        self.external.is_some()
    }

    /// The decoded value of an admitted spec. For an external `Secret` that
    /// has not completed its initial sync yet, returns an error; use
    /// [`Self::synced_bytes`] when a pending sync is expected.
    pub fn bytes(&self) -> Result<Vec<u8>, Invalid> {
        match (&self.data, &self.text, &self.external) {
            (Some(data), None, _) => STANDARD
                .decode(data)
                .map_err(|e| Invalid::new("data", format!("not valid base64: {e}"))),
            (None, Some(text), None) => Ok(text.as_bytes().to_vec()),
            (None, None, Some(_)) => {
                Err(Invalid::new("data", "external secret has not synced yet"))
            }
            _ => Err(Invalid::new("", "set exactly one of `data` and `text`")),
        }
    }

    /// Decoded bytes if available, or `Ok(None)` for an external `Secret`
    /// awaiting its initial sync.
    pub fn synced_bytes(&self) -> Result<Option<Vec<u8>>, Invalid> {
        if self.external.is_some() && self.data.is_none() && self.text.is_none() {
            return Ok(None);
        }
        self.bytes().map(Some)
    }

    /// Admission for `Kind::Config`: rejects `external`.
    pub fn admit_config(&mut self) -> Result<(), Invalid> {
        if self.external.is_some() {
            return Err(Invalid::new(
                "external",
                "Config does not support external sources; use Secret",
            ));
        }
        self.admit()
    }

    /// Admission for `Kind::Secret`: allows `external` (with or without
    /// already-materialized base64 `data`, never `text`), or static `data`/`text`.
    pub fn admit_secret(&mut self) -> Result<(), Invalid> {
        if let Some(ext) = &mut self.external {
            if self.text.is_some() {
                return Err(Invalid::new(
                    "text",
                    "cannot set both `text` and `external` on a Secret",
                ));
            }
            ext.admit("external")?;
            if let Some(data) = &self.data {
                let bytes = STANDARD
                    .decode(data)
                    .map_err(|e| Invalid::new("data", format!("not valid base64: {e}")))?;
                if bytes.len() > MAX_DATA {
                    return Err(Invalid::new(
                        "data",
                        format!("{} bytes is above the {MAX_DATA}-byte limit", bytes.len()),
                    ));
                }
                self.data = Some(STANDARD.encode(bytes));
            }
            return Ok(());
        }
        self.admit()
    }
}

impl Spec for DataSpec {
    fn admit(&mut self) -> Result<(), Invalid> {
        if self.external.is_some() {
            return self.admit_secret();
        }
        let bytes = self.bytes()?;
        if bytes.len() > MAX_DATA {
            return Err(Invalid::new(
                "",
                format!("{} bytes is above the {MAX_DATA}-byte limit", bytes.len()),
            ));
        }
        *self = DataSpec {
            data: Some(STANDARD.encode(bytes)),
            text: None,
            external: None,
        };
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn static_data_spec_round_trips_and_omits_external() {
        let mut spec: DataSpec = serde_json::from_value(serde_json::json!({
            "text": "hello"
        }))
        .unwrap();
        spec.admit_config().unwrap();
        assert_eq!(spec.bytes().unwrap(), b"hello");
        let val = serde_json::to_value(&spec).unwrap();
        assert!(val.get("external").is_none(), "{val}");
    }

    #[test]
    fn config_rejects_external_secret() {
        let mut spec: DataSpec = serde_json::from_value(serde_json::json!({
            "external": {
                "age": { "ciphertext": "abc", "keySecret": "age-key" }
            }
        }))
        .unwrap();
        let err = spec.admit_config().unwrap_err();
        assert_eq!(err.path, "external");
    }

    #[test]
    fn external_secret_admits_all_four_providers_and_validates_bounds() {
        // Vault
        let mut v: DataSpec = serde_json::from_value(serde_json::json!({
            "external": {
                "refreshInterval": "2m",
                "vault": {
                    "addr": "https://vault.internal:8200/",
                    "path": "/secret/data/app/db",
                    "key": "password",
                    "authSecret": "vault-tok"
                }
            }
        }))
        .unwrap();
        v.admit_secret().unwrap();
        assert!(v.synced_bytes().unwrap().is_none());
        assert_eq!(
            v.external.as_ref().unwrap().vault.as_ref().unwrap().addr,
            "https://vault.internal:8200"
        );
        assert_eq!(
            v.external.as_ref().unwrap().vault.as_ref().unwrap().path,
            "secret/data/app/db"
        );

        // AWS
        let mut a: DataSpec = serde_json::from_value(serde_json::json!({
            "external": {
                "aws": {
                    "region": "us-east-1",
                    "secretId": "prod/db",
                    "authSecret": "aws-creds"
                }
            }
        }))
        .unwrap();
        a.admit_secret().unwrap();
        assert_eq!(a.external.as_ref().unwrap().provider_name(), "aws");

        // S3 inline and BackupTarget
        let mut s_inline: DataSpec = serde_json::from_value(serde_json::json!({
            "external": {
                "s3": {
                    "endpoint": "https://minio.local:9000",
                    "bucket": "secrets",
                    "key": "app/db.json",
                    "jsonKey": "pass",
                    "authSecret": "s3-creds"
                }
            }
        }))
        .unwrap();
        s_inline.admit_secret().unwrap();

        let mut s_target: DataSpec = serde_json::from_value(serde_json::json!({
            "external": {
                "s3": { "target": "prod-s3", "key": "app/db" }
            }
        }))
        .unwrap();
        s_target.admit_secret().unwrap();

        // Mixing target + inline fails
        let mut s_bad: DataSpec = serde_json::from_value(serde_json::json!({
            "external": {
                "s3": { "target": "prod-s3", "bucket": "x", "key": "app/db" }
            }
        }))
        .unwrap();
        assert!(s_bad.admit_secret().is_err());

        // Age
        let mut age: DataSpec = serde_json::from_value(serde_json::json!({
            "external": {
                "age": {
                    "ciphertext": "-----BEGIN AGE ENCRYPTED FILE-----\nabc\n-----END AGE ENCRYPTED FILE-----",
                    "keySecret": "gitops-age-key"
                }
            }
        }))
        .unwrap();
        age.admit_secret().unwrap();
        assert!(
            age.external
                .as_ref()
                .unwrap()
                .effective_refresh_interval()
                .is_none()
        );

        // Rejects too-short interval
        let mut fast: DataSpec = serde_json::from_value(serde_json::json!({
            "external": {
                "refreshInterval": "1s",
                "vault": { "addr": "https://v", "path": "a/b", "authSecret": "tok" }
            }
        }))
        .unwrap();
        assert!(fast.admit_secret().is_err());

        // Rejects text + external
        let mut both: DataSpec = serde_json::from_value(serde_json::json!({
            "text": "plain",
            "external": {
                "age": { "ciphertext": "x", "keySecret": "k" }
            }
        }))
        .unwrap();
        assert!(both.admit_secret().is_err());
    }
}
