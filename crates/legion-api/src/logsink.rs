//! Off-node structured JSON log shipping (`LogSink`, DESIGN.md §6.15).
//!
//! A `LogSink` is a namespaced object instructing agents (protocol >= 10) to
//! ship structured JSON task logs off-node to Loki, OpenTelemetry (OTLP/HTTP),
//! S3 (via a cluster `BackupTarget` or inline S3 settings), or RFC 5424 syslog
//! with bounded in-memory and optional on-disk spill backpressure.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::admit::{Invalid, Spec};
use crate::backup::S3Target;
use crate::quantity::{Bytes, Duration};

/// Default in-memory ring cap per sink (4 MiB).
pub const DEFAULT_MAX_MEMORY_BYTES: u64 = 4 << 20;
/// Minimum and maximum allowed in-memory ring caps per sink.
pub const MIN_MAX_MEMORY_BYTES: u64 = 64 << 10;
pub const MAX_MAX_MEMORY_BYTES: u64 = 64 << 20;

/// Default on-disk spill ring cap per sink (16 MiB).
pub const DEFAULT_MAX_DISK_BYTES: u64 = 16 << 20;
/// Maximum allowed on-disk spill ring cap per sink (512 MiB).
pub const MAX_MAX_DISK_BYTES: u64 = 512 << 20;

/// Default maximum lines per shipped batch.
pub const DEFAULT_BATCH_LINES: u32 = 200;
/// Maximum allowed lines per shipped batch.
pub const MAX_BATCH_LINES: u32 = 5000;

/// Default batch flush interval (2s) and bounds.
pub const DEFAULT_FLUSH_INTERVAL_MS: u64 = 2_000;
pub const MIN_FLUSH_INTERVAL_MS: u64 = 200;
pub const MAX_FLUSH_INTERVAL_MS: u64 = 60_000;

fn default_true() -> bool {
    true
}

fn is_true(v: &bool) -> bool {
    *v
}

fn default_max_memory() -> Bytes {
    Bytes(DEFAULT_MAX_MEMORY_BYTES)
}

fn default_max_disk() -> Bytes {
    Bytes(DEFAULT_MAX_DISK_BYTES)
}

fn default_batch_lines() -> u32 {
    DEFAULT_BATCH_LINES
}

fn default_flush_interval() -> Duration {
    Duration(DEFAULT_FLUSH_INTERVAL_MS)
}

/// Spec of a `LogSink` object.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LogSinkSpec {
    /// Optional: ship logs only from tasks of this Service or Job.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service: Option<String>,
    /// Optional: ship logs only from tasks whose owning Service/Job (or Task)
    /// carries all of these labels.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub selector: BTreeMap<String, String>,
    /// Cluster-admin only: ship logs from tasks in every namespace rather than
    /// only the sink's own namespace.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub all_namespaces: bool,
    /// Ship stdout lines (default: true).
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub include_stdout: bool,
    /// Ship stderr lines (default: true).
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub include_stderr: bool,
    /// Local agent backpressure and batching limits.
    #[serde(default)]
    pub buffer: BufferSpec,
    /// Destination: Grafana Loki `/loki/api/v1/push`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loki: Option<LokiSink>,
    /// Destination: OpenTelemetry OTLP/HTTP JSON `/v1/logs`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub otlp: Option<OtlpSink>,
    /// Destination: S3-compatible bucket (NDJSON or gzipped NDJSON batches).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub s3: Option<S3Sink>,
    /// Destination: RFC 5424 syslog over UDP, TCP, or TLS.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub syslog: Option<SyslogSink>,
}

/// Agent-side buffering and batching limits so an unreachable sink never stalls
/// jail stdout/stderr or exhausts memory/disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BufferSpec {
    /// Maximum bytes held in memory per sink on each node (default `4Mi`).
    #[serde(default = "default_max_memory")]
    pub max_memory_bytes: Bytes,
    /// Maximum bytes spilled to disk per sink on each node (default `16Mi`; `0`
    /// disables disk spill).
    #[serde(default = "default_max_disk")]
    pub max_disk_bytes: Bytes,
    /// Maximum log lines sent in a single batch (default `200`).
    #[serde(default = "default_batch_lines")]
    pub batch_lines: u32,
    /// Maximum wait before flushing a partial batch (default `2s`).
    #[serde(default = "default_flush_interval")]
    pub flush_interval: Duration,
}

impl Default for BufferSpec {
    fn default() -> Self {
        BufferSpec {
            max_memory_bytes: default_max_memory(),
            max_disk_bytes: default_max_disk(),
            batch_lines: default_batch_lines(),
            flush_interval: default_flush_interval(),
        }
    }
}

/// Grafana Loki push endpoint configuration.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LokiSink {
    /// Full push URL, e.g. `https://loki.example.com/loki/api/v1/push`.
    pub url: String,
    /// Optional same-namespace `Secret` name holding `user:pass` (Basic auth),
    /// `Bearer <token>`, or a raw bearer token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_secret: Option<String>,
    /// Optional Loki `X-Scope-OrgID` tenant header.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant_id: Option<String>,
    /// Optional same-namespace `Secret` name holding PEM root CA certificates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_secret: Option<String>,
    /// Optional static Loki stream labels added to every pushed stream.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub labels: BTreeMap<String, String>,
}

/// OpenTelemetry OTLP/HTTP JSON `/v1/logs` endpoint configuration.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OtlpSink {
    /// Full HTTP(S) logs endpoint, e.g. `https://otel.example.com/v1/logs`.
    pub endpoint: String,
    /// Optional same-namespace `Secret` name holding extra HTTP headers (either
    /// a JSON object `{"Authorization": "Bearer ..."}` or newline-separated
    /// `Key: Value` lines).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headers_secret: Option<String>,
    /// Optional same-namespace `Secret` name holding PEM root CA certificates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_secret: Option<String>,
}

/// S3-compatible bucket log shipping configuration. Either references a
/// cluster-scoped `BackupTarget` (`target`) or specifies inline S3 connection
/// fields (`endpoint`, `bucket`, `accessKeyId`, `authSecret`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct S3Sink {
    /// Name of a cluster-scoped `BackupTarget` whose `spec.s3` is configured.
    /// Mutually exclusive with inline S3 fields.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// Inline S3 endpoint (`https://...` or `http://...`, no path).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// Inline S3 signing region (default `us-east-1`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    /// Inline S3 bucket name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bucket: Option<String>,
    /// Inline S3 access key ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_key_id: Option<String>,
    /// Same-namespace `Secret` holding the inline S3 secret access key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_secret: Option<String>,
    /// Inline virtual-hosted-style addressing.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub virtual_hosted: bool,
    /// Optional same-namespace `Secret` holding PEM root CA certificates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_secret: Option<String>,
    /// Optional key prefix under the bucket (appended after `target`'s prefix
    /// when `target` is used).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub prefix: String,
    /// Gzip-compress each NDJSON batch (`.ndjson.gz`, default: true).
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub compress: bool,
}

impl Default for S3Sink {
    fn default() -> Self {
        S3Sink {
            target: None,
            endpoint: None,
            region: None,
            bucket: None,
            access_key_id: None,
            auth_secret: None,
            virtual_hosted: false,
            ca_secret: None,
            prefix: String::new(),
            compress: true,
        }
    }
}

/// Transport protocol for RFC 5424 syslog delivery.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SyslogProtocol {
    Udp,
    #[default]
    Tcp,
    Tls,
}

impl SyslogProtocol {
    pub fn as_str(self) -> &'static str {
        match self {
            SyslogProtocol::Udp => "udp",
            SyslogProtocol::Tcp => "tcp",
            SyslogProtocol::Tls => "tls",
        }
    }
}

/// RFC 5424 syslog facility code.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SyslogFacility {
    Kern,
    User,
    Daemon,
    Syslog,
    #[default]
    Local0,
    Local1,
    Local2,
    Local3,
    Local4,
    Local5,
    Local6,
    Local7,
}

impl SyslogFacility {
    pub fn code(self) -> u8 {
        match self {
            SyslogFacility::Kern => 0,
            SyslogFacility::User => 1,
            SyslogFacility::Daemon => 3,
            SyslogFacility::Syslog => 5,
            SyslogFacility::Local0 => 16,
            SyslogFacility::Local1 => 17,
            SyslogFacility::Local2 => 18,
            SyslogFacility::Local3 => 19,
            SyslogFacility::Local4 => 20,
            SyslogFacility::Local5 => 21,
            SyslogFacility::Local6 => 22,
            SyslogFacility::Local7 => 23,
        }
    }
}

/// RFC 5424 syslog destination configuration.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SyslogSink {
    /// Destination `host:port`, e.g. `syslog.example.com:514`.
    pub address: String,
    /// Transport: `udp`, `tcp` (default), or `tls`.
    #[serde(default)]
    pub protocol: SyslogProtocol,
    /// Optional same-namespace `Secret` holding PEM root CA certificates (only
    /// valid with `protocol: tls`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_secret: Option<String>,
    /// RFC 5424 facility (default `local0`).
    #[serde(default)]
    pub facility: SyslogFacility,
    /// Optional RFC 5424 APP-NAME override (defaults to `<service>/<container>`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_name: Option<String>,
}

impl LogSinkSpec {
    /// Human-readable destination kind (`loki`, `otlp`, `s3`, `syslog`).
    pub fn destination_kind(&self) -> &'static str {
        if self.loki.is_some() {
            "loki"
        } else if self.otlp.is_some() {
            "otlp"
        } else if self.s3.is_some() {
            "s3"
        } else if self.syslog.is_some() {
            "syslog"
        } else {
            "unknown"
        }
    }

    /// Short destination summary for CLI tables and Console views.
    pub fn destination_summary(&self) -> String {
        if let Some(l) = &self.loki {
            l.url.clone()
        } else if let Some(o) = &self.otlp {
            o.endpoint.clone()
        } else if let Some(s) = &self.s3 {
            if let Some(t) = &s.target {
                if s.prefix.is_empty() {
                    format!("target:{t}")
                } else {
                    format!("target:{t}/{}", s.prefix)
                }
            } else {
                let bucket = s.bucket.as_deref().unwrap_or("?");
                if s.prefix.is_empty() {
                    format!("s3://{bucket}")
                } else {
                    format!("s3://{bucket}/{}", s.prefix)
                }
            }
        } else if let Some(sys) = &self.syslog {
            format!("{}://{}", sys.protocol.as_str(), sys.address)
        } else {
            String::new()
        }
    }
}

fn check_http_url(path: &str, url: &str) -> Result<(), Invalid> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"));
    let ok = rest.is_some_and(|r| {
        let host = r.split('/').next().unwrap_or("");
        !host.is_empty() && !url.chars().any(|c| c.is_whitespace() || c.is_control())
    });
    if !ok {
        return Err(Invalid::new(path, "an http:// or https:// URL with a host"));
    }
    Ok(())
}

fn check_secret_name(path: &str, name: &Option<String>) -> Result<(), Invalid> {
    if let Some(n) = name {
        crate::validate_name(n).map_err(|e| Invalid::new(path, e.to_string()))?;
    }
    Ok(())
}

fn check_prefix(path: &str, p: &str) -> Result<(), Invalid> {
    let ok = p.is_empty()
        || (!p.starts_with('/')
            && !p.ends_with('/')
            && p.split('/').all(|s| !s.is_empty() && s != "." && s != "..")
            && p.bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'/' | b'.' | b'-' | b'_')));
    if !ok {
        return Err(Invalid::new(
            path,
            "letters, digits, '.', '-', '_' and '/' between parts: logs/prod",
        ));
    }
    Ok(())
}

fn check_host_port(path: &str, addr: &str) -> Result<(), Invalid> {
    let ok = addr.rsplit_once(':').is_some_and(|(host, port)| {
        let host = host
            .strip_prefix('[')
            .and_then(|h| h.strip_suffix(']'))
            .unwrap_or(host);
        !host.is_empty()
            && !host.chars().any(|c| c.is_whitespace() || c.is_control())
            && port.parse::<u16>().is_ok_and(|p| p > 0)
    });
    if !ok {
        return Err(Invalid::new(path, "host:port, e.g. syslog.example.com:514"));
    }
    Ok(())
}

impl Spec for LogSinkSpec {
    fn admit(&mut self) -> Result<(), Invalid> {
        if let Some(svc) = &self.service {
            crate::validate_name(svc).map_err(|e| Invalid::new("service", e.to_string()))?;
        }
        for (k, v) in &self.selector {
            if k.is_empty()
                || k.len() > 63
                || k.chars().any(|c| c.is_whitespace() || c.is_control())
            {
                return Err(Invalid::new("selector", format!("invalid label key {k:?}")));
            }
            if v.len() > 63 || v.chars().any(|c| c.is_control()) {
                return Err(Invalid::new(
                    "selector",
                    format!("invalid label value for {k:?}"),
                ));
            }
        }
        if !self.include_stdout && !self.include_stderr {
            return Err(Invalid::new(
                "includeStdout",
                "at least one of includeStdout and includeStderr must be true",
            ));
        }

        // Buffer bounds.
        if self.buffer.max_memory_bytes.0 < MIN_MAX_MEMORY_BYTES
            || self.buffer.max_memory_bytes.0 > MAX_MAX_MEMORY_BYTES
        {
            return Err(Invalid::new(
                "buffer.maxMemoryBytes",
                "must be between 64Ki and 64Mi",
            ));
        }
        if self.buffer.max_disk_bytes.0 > MAX_MAX_DISK_BYTES {
            return Err(Invalid::new(
                "buffer.maxDiskBytes",
                "must be at most 512Mi (or 0 to disable disk spill)",
            ));
        }
        if self.buffer.batch_lines == 0 || self.buffer.batch_lines > MAX_BATCH_LINES {
            return Err(Invalid::new(
                "buffer.batchLines",
                format!("must be between 1 and {MAX_BATCH_LINES}"),
            ));
        }
        let flush_ms = self.buffer.flush_interval.millis();
        if !(MIN_FLUSH_INTERVAL_MS..=MAX_FLUSH_INTERVAL_MS).contains(&flush_ms) {
            return Err(Invalid::new(
                "buffer.flushInterval",
                "must be between 200ms and 60s",
            ));
        }

        // Exactly one destination.
        let count = [
            self.loki.is_some(),
            self.otlp.is_some(),
            self.s3.is_some(),
            self.syslog.is_some(),
        ]
        .into_iter()
        .filter(|b| *b)
        .count();
        if count != 1 {
            return Err(Invalid::new(
                "",
                "specify exactly one destination: loki, otlp, s3, or syslog",
            ));
        }

        if let Some(l) = &self.loki {
            check_http_url("loki.url", &l.url)?;
            check_secret_name("loki.authSecret", &l.auth_secret)?;
            check_secret_name("loki.caSecret", &l.ca_secret)?;
            if let Some(t) = &l.tenant_id
                && (t.is_empty() || t.chars().any(|c| c.is_whitespace() || c.is_control()))
            {
                return Err(Invalid::new(
                    "loki.tenantId",
                    "tenant ID must be non-empty without whitespace",
                ));
            }
            for (k, v) in &l.labels {
                let valid_key = !k.is_empty()
                    && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                    && !k.as_bytes()[0].is_ascii_digit();
                if !valid_key {
                    return Err(Invalid::new(
                        "loki.labels",
                        format!("invalid Loki label name {k:?}: [a-zA-Z_][a-zA-Z0-9_]*"),
                    ));
                }
                if v.chars().any(|c| c.is_control()) {
                    return Err(Invalid::new(
                        "loki.labels",
                        format!("invalid Loki label value for {k:?}"),
                    ));
                }
            }
        }

        if let Some(o) = &self.otlp {
            check_http_url("otlp.endpoint", &o.endpoint)?;
            check_secret_name("otlp.headersSecret", &o.headers_secret)?;
            check_secret_name("otlp.caSecret", &o.ca_secret)?;
        }

        if let Some(s) = &mut self.s3 {
            check_prefix("s3.prefix", &s.prefix)?;
            check_secret_name("s3.caSecret", &s.ca_secret)?;
            let has_inline = s.endpoint.is_some()
                || s.region.is_some()
                || s.bucket.is_some()
                || s.access_key_id.is_some()
                || s.auth_secret.is_some()
                || s.virtual_hosted;
            if let Some(target) = &s.target {
                if has_inline {
                    return Err(Invalid::new(
                        "s3.target",
                        "cannot combine s3.target with inline endpoint/bucket/credentials",
                    ));
                }
                crate::validate_name(target)
                    .map_err(|e| Invalid::new("s3.target", e.to_string()))?;
            } else {
                let endpoint = s.endpoint.as_deref().ok_or_else(|| {
                    Invalid::new("s3.endpoint", "required when s3.target is unset")
                })?;
                let bucket = s
                    .bucket
                    .as_deref()
                    .ok_or_else(|| Invalid::new("s3.bucket", "required when s3.target is unset"))?;
                let access_key_id = s.access_key_id.as_deref().ok_or_else(|| {
                    Invalid::new("s3.accessKeyId", "required when s3.target is unset")
                })?;
                let auth_secret = s.auth_secret.as_deref().ok_or_else(|| {
                    Invalid::new("s3.authSecret", "required when s3.target is unset")
                })?;
                crate::validate_name(auth_secret)
                    .map_err(|e| Invalid::new("s3.authSecret", e.to_string()))?;
                let region = s
                    .region
                    .get_or_insert_with(crate::backup::s3_region)
                    .clone();
                // Validate using the same rules as BackupTarget.spec.s3.
                let mut probe = crate::backup::BackupTargetSpec {
                    s3: Some(S3Target {
                        endpoint: endpoint.to_owned(),
                        region,
                        bucket: bucket.to_owned(),
                        prefix: s.prefix.clone(),
                        access_key_id: access_key_id.to_owned(),
                        secret_key_secret: crate::backup::SecretRef {
                            namespace: "default".to_owned(),
                            name: auth_secret.to_owned(),
                        },
                        virtual_hosted: s.virtual_hosted,
                    }),
                    ..Default::default()
                };
                probe.admit()?;
            }
        }

        if let Some(sys) = &self.syslog {
            check_host_port("syslog.address", &sys.address)?;
            check_secret_name("syslog.caSecret", &sys.ca_secret)?;
            if sys.ca_secret.is_some() && sys.protocol != SyslogProtocol::Tls {
                return Err(Invalid::new(
                    "syslog.caSecret",
                    "caSecret is only valid when syslog.protocol is tls",
                ));
            }
            if let Some(app) = &sys.app_name {
                let ok = !app.is_empty()
                    && app.len() <= 48
                    && app
                        .bytes()
                        .all(|b| b.is_ascii_graphic() && !b.is_ascii_whitespace());
                if !ok {
                    return Err(Invalid::new(
                        "syslog.appName",
                        "1 to 48 printable ASCII characters without spaces",
                    ));
                }
            }
        }

        Ok(())
    }
}

/// Per-node delivery health reported by agents and aggregated onto
/// `LogSink.status.nodes` by the leader.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeLogSinkStatus {
    #[serde(default)]
    pub sent: u64,
    #[serde(default)]
    pub dropped: u64,
    #[serde(default)]
    pub errors: u64,
    #[serde(default)]
    pub buffered_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_sent_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub last_error: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error_ms: Option<i64>,
}

/// Status of a `LogSink` object, aggregated across nodes by the leader.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogSinkStatus {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub nodes: BTreeMap<String, NodeLogSinkStatus>,
}

impl LogSinkStatus {
    pub fn total_sent(&self) -> u64 {
        self.nodes.values().map(|n| n.sent).sum()
    }
    pub fn total_dropped(&self) -> u64 {
        self.nodes.values().map(|n| n.dropped).sum()
    }
    pub fn total_errors(&self) -> u64 {
        self.nodes.values().map(|n| n.errors).sum()
    }
    pub fn total_buffered_bytes(&self) -> u64 {
        self.nodes.values().map(|n| n.buffered_bytes).sum()
    }
    pub fn latest_error(&self) -> Option<(&str, &str)> {
        self.nodes
            .iter()
            .filter(|(_, n)| !n.last_error.is_empty())
            .max_by_key(|(_, n)| n.last_error_ms.unwrap_or(0))
            .map(|(node, n)| (node.as_str(), n.last_error.as_str()))
    }
}

/// Per-sink counters sent from an agent to the leader in `HeartbeatRequest.logsinks_json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogSinkReport {
    pub namespace: String,
    pub name: String,
    pub status: NodeLogSinkStatus,
}

/// Manager-resolved `LogSink` pushed to protocol-10 agents via `Dispatcher.LogSinks`.
/// All `Secret` and `BackupTarget` references are resolved on the manager.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedLogSink {
    pub namespace: String,
    pub name: String,
    /// Object version + secret revision hash so agents detect credential rotations.
    pub revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub selector: BTreeMap<String, String>,
    #[serde(default)]
    pub all_namespaces: bool,
    #[serde(default = "default_true")]
    pub include_stdout: bool,
    #[serde(default = "default_true")]
    pub include_stderr: bool,
    pub buffer: BufferSpec,
    /// If credential resolution failed on the manager (e.g. missing Secret or
    /// BackupTarget), this error is reported back rather than silently dropping.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destination: Option<ResolvedDestination>,
}

impl ResolvedLogSink {
    /// Stable identifier `<namespace>/<name>`.
    pub fn id(&self) -> String {
        format!("{}/{}", self.namespace, self.name)
    }

    /// Whether this sink selects a task with the given metadata.
    pub fn matches(
        &self,
        task_namespace: &str,
        task_service: &str,
        task_labels: &BTreeMap<String, String>,
    ) -> bool {
        if !self.all_namespaces && self.namespace != task_namespace {
            return false;
        }
        if let Some(svc) = &self.service
            && svc != task_service
        {
            return false;
        }
        for (k, v) in &self.selector {
            if task_labels.get(k) != Some(v) {
                return false;
            }
        }
        true
    }
}

/// Resolved destination with inline credentials, delivered over mTLS to agents.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "type")]
pub enum ResolvedDestination {
    Loki {
        url: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        auth: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tenant_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ca_pem: Option<String>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        labels: BTreeMap<String, String>,
    },
    Otlp {
        endpoint: String,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        headers: BTreeMap<String, String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ca_pem: Option<String>,
    },
    S3 {
        target: S3Target,
        secret_key: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ca_pem: Option<String>,
        compress: bool,
    },
    Syslog {
        address: String,
        protocol: SyslogProtocol,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ca_pem: Option<String>,
        facility: SyslogFacility,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        app_name: Option<String>,
    },
}

/// Canonical structured JSON log record shipped by agents.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogRecord {
    /// RFC 3339 UTC timestamp with nanosecond precision.
    pub ts: String,
    /// Unix epoch nanoseconds.
    pub ts_ns: u64,
    pub namespace: String,
    pub service: String,
    pub task: String,
    pub container: String,
    pub node: String,
    /// `"stdout"` or `"stderr"`.
    pub stream: String,
    pub line: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_and_admit(v: serde_json::Value) -> Result<LogSinkSpec, Invalid> {
        let mut spec: LogSinkSpec = serde_json::from_value(v).expect("deserialise LogSinkSpec");
        spec.admit()?;
        Ok(spec)
    }

    #[test]
    fn admits_loki_otlp_s3_and_syslog_sinks() {
        let loki = parse_and_admit(serde_json::json!({
            "service": "web",
            "loki": {
                "url": "https://loki.example.com/loki/api/v1/push",
                "authSecret": "loki-auth",
                "tenantId": "prod",
                "labels": { "env": "prod" }
            }
        }))
        .unwrap();
        assert_eq!(loki.destination_kind(), "loki");
        assert_eq!(loki.buffer.max_memory_bytes.0, DEFAULT_MAX_MEMORY_BYTES);
        assert_eq!(loki.buffer.max_disk_bytes.0, DEFAULT_MAX_DISK_BYTES);
        assert_eq!(loki.buffer.batch_lines, DEFAULT_BATCH_LINES);
        assert!(loki.include_stdout && loki.include_stderr);

        let otlp = parse_and_admit(serde_json::json!({
            "otlp": {
                "endpoint": "http://127.0.0.1:4318/v1/logs",
                "headersSecret": "otel-headers"
            },
            "buffer": {
                "maxMemoryBytes": "1Mi",
                "maxDiskBytes": "0",
                "batchLines": 50,
                "flushInterval": "500ms"
            }
        }))
        .unwrap();
        assert_eq!(otlp.destination_kind(), "otlp");
        assert_eq!(otlp.buffer.max_disk_bytes.0, 0);

        let s3_target = parse_and_admit(serde_json::json!({
            "s3": { "target": "backups", "prefix": "app/logs" }
        }))
        .unwrap();
        assert_eq!(s3_target.destination_kind(), "s3");
        assert_eq!(s3_target.destination_summary(), "target:backups/app/logs");

        let s3_inline = parse_and_admit(serde_json::json!({
            "s3": {
                "endpoint": "http://minio.lan:9000",
                "bucket": "legion-logs",
                "accessKeyId": "minioadmin",
                "authSecret": "s3-key",
                "compress": false
            }
        }))
        .unwrap();
        assert_eq!(
            s3_inline.s3.as_ref().unwrap().region.as_deref(),
            Some("us-east-1")
        );

        let syslog = parse_and_admit(serde_json::json!({
            "syslog": {
                "address": "syslog.lan:6514",
                "protocol": "tls",
                "caSecret": "syslog-ca",
                "facility": "local4",
                "appName": "legion-web"
            }
        }))
        .unwrap();
        assert_eq!(syslog.destination_kind(), "syslog");
        assert_eq!(syslog.destination_summary(), "tls://syslog.lan:6514");
    }

    #[test]
    fn rejects_invalid_destinations_and_buffer_bounds() {
        // Zero destinations.
        assert!(parse_and_admit(serde_json::json!({})).is_err());
        // Two destinations.
        assert!(
            parse_and_admit(serde_json::json!({
                "loki": { "url": "http://loki:3100/loki/api/v1/push" },
                "otlp": { "endpoint": "http://otel:4318/v1/logs" }
            }))
            .is_err()
        );
        // Both stdout and stderr disabled.
        assert!(
            parse_and_admit(serde_json::json!({
                "includeStdout": false,
                "includeStderr": false,
                "loki": { "url": "http://loki:3100/loki/api/v1/push" }
            }))
            .is_err()
        );
        // Memory too small / too large.
        assert!(
            parse_and_admit(serde_json::json!({
                "buffer": { "maxMemoryBytes": "1Ki" },
                "loki": { "url": "http://loki:3100/loki/api/v1/push" }
            }))
            .is_err()
        );
        assert!(
            parse_and_admit(serde_json::json!({
                "buffer": { "maxMemoryBytes": "128Mi" },
                "loki": { "url": "http://loki:3100/loki/api/v1/push" }
            }))
            .is_err()
        );
        // Disk too large.
        assert!(
            parse_and_admit(serde_json::json!({
                "buffer": { "maxDiskBytes": "1Gi" },
                "loki": { "url": "http://loki:3100/loki/api/v1/push" }
            }))
            .is_err()
        );
        // S3 mixing target and inline endpoint.
        assert!(
            parse_and_admit(serde_json::json!({
                "s3": { "target": "backups", "endpoint": "http://minio:9000" }
            }))
            .is_err()
        );
        // Syslog caSecret on UDP.
        assert!(
            parse_and_admit(serde_json::json!({
                "syslog": { "address": "127.0.0.1:514", "protocol": "udp", "caSecret": "ca" }
            }))
            .is_err()
        );
    }

    #[test]
    fn resolved_sink_matching_respects_namespace_service_and_selector() {
        let sink = ResolvedLogSink {
            namespace: "shop".into(),
            name: "s1".into(),
            revision: 1,
            service: Some("web".into()),
            selector: BTreeMap::from([("tier".into(), "front".into())]),
            all_namespaces: false,
            include_stdout: true,
            include_stderr: true,
            buffer: BufferSpec::default(),
            config_error: None,
            destination: None,
        };
        let labels = BTreeMap::from([
            ("tier".into(), "front".into()),
            ("app".into(), "web".into()),
        ]);
        assert!(sink.matches("shop", "web", &labels));
        assert!(!sink.matches("other", "web", &labels));
        assert!(!sink.matches("shop", "api", &labels));
        assert!(!sink.matches("shop", "web", &BTreeMap::new()));
    }
}
