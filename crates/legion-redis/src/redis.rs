//! The SPI v1 operations over a [`Host`] that speaks RESP2 directly to Redis
//! or Valkey: the real one ([`System`]) or a test's.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use legion_api::replication::spi::{
    self, Capabilities, Describe, Lag, Member, Position, Probe, Probed, Request, Role, Status,
};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::resp::{self, Endpoint, RespError, RespValue};

/// The configuration file this plugin owns, included from `redis.conf`.
pub const CONF: &str = "legion-replication.conf";
/// Main configuration file inside the data directory.
pub const MAIN_CONF: &str = "redis.conf";
/// Marker in the data directory indicating this member was prepared as a replica.
pub const REPLICA_SIGNAL: &str = "legion-replica.signal";
/// Last known replication position (`<term> <offset>`) persisted on disk so
/// `prepare` can report an offline floor position when waiting (`retry`).
pub const POSITION_FILE: &str = "legion-position";
/// Fingerprint of the last authentication credentials written/applied.
const AUTH_FINGERPRINT: &str = "legion-auth.fp";
/// Replicated key storing the highest Legion epoch written by a primary.
pub const EPOCH_KEY: &str = "_legion:epoch";
/// Prefix for `probe` keys (`_legion:probe:<key>`).
pub const PROBE_PREFIX: &str = "_legion:probe:";

/// A failed operation, with the code Legion acts on.
#[derive(Debug)]
pub struct Fail {
    pub code: &'static str,
    pub message: String,
    /// With `retry` from `prepare`: how far this member's data goes.
    pub position: Option<Position>,
}

impl Fail {
    pub fn new(message: impl Into<String>) -> Self {
        Fail {
            code: "failed",
            message: message.into(),
            position: None,
        }
    }

    pub fn code(code: &'static str, message: impl Into<String>) -> Self {
        Fail {
            code,
            message: message.into(),
            position: None,
        }
    }
}

type R<T> = Result<T, Fail>;

/// Transport abstraction for speaking RESP2 to Redis/Valkey.
pub trait Host {
    fn batch(
        &mut self,
        endpoint: &Endpoint,
        auth: Option<(Option<&str>, &str)>,
        commands: &[Vec<String>],
        timeout: Duration,
    ) -> Result<Vec<RespValue>, RespError>;

    fn env(&self, key: &str) -> Option<String>;

    fn sleep(&mut self, dur: Duration) {
        std::thread::sleep(dur);
    }
}

/// Real host executing RESP2 over TCP / Unix sockets.
pub struct System;

impl Host for System {
    fn batch(
        &mut self,
        endpoint: &Endpoint,
        auth: Option<(Option<&str>, &str)>,
        commands: &[Vec<String>],
        timeout: Duration,
    ) -> Result<Vec<RespValue>, RespError> {
        resp::execute_batch(endpoint, auth, commands, timeout)
    }

    fn env(&self, key: &str) -> Option<String> {
        std::env::var(key).ok()
    }
}

/// `replication.options` accepted by this plugin.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Options {
    /// Data directory (default `$REDIS_DATADIR`, `$VALKEY_DATADIR`, or `/data`).
    #[serde(default)]
    pub datadir: Option<String>,
    /// TCP port Redis/Valkey listens on (default `6379`).
    #[serde(default = "default_port")]
    pub port: u16,
    /// Optional local Unix domain socket path for local plugin queries.
    #[serde(default)]
    pub socket: Option<String>,
    /// Optional path to a mounted Secret holding the shared auth password
    /// (`requirepass` and `masterauth`).
    #[serde(default)]
    pub password_file: Option<String>,
    /// Optional ACL username for `AUTH <user> <pass>` and `masteruser`.
    #[serde(default)]
    pub username: Option<String>,
    /// Enable AOF persistence (default `true`).
    #[serde(default = "default_true")]
    pub appendonly: bool,
    /// AOF fsync policy: `always`, `everysec`, or `no` (default `everysec`).
    #[serde(default = "default_appendfsync")]
    pub appendfsync: String,
    /// Replication backlog buffer size for PSYNC2 partial resync (default `64mb`).
    #[serde(default = "default_backlog")]
    pub repl_backlog_size: String,
    /// Maximum replica lag in seconds for `min-replicas-max-lag` (default `10`).
    #[serde(default = "default_max_lag")]
    pub min_replicas_max_lag: u64,
    /// Timeout in milliseconds for `WAIT` during synchronous `probe` writes
    /// (default `15000`).
    #[serde(default = "default_wait_timeout_ms")]
    pub wait_timeout_ms: u64,
    /// Optional memory cap (`maxmemory`), e.g. `"512mb"`.
    #[serde(default)]
    pub maxmemory: Option<String>,
}

fn default_port() -> u16 {
    6379
}

fn default_true() -> bool {
    true
}

fn default_appendfsync() -> String {
    "everysec".into()
}

fn default_backlog() -> String {
    "64mb".into()
}

fn default_max_lag() -> u64 {
    10
}

fn default_wait_timeout_ms() -> u64 {
    15_000
}

fn no_control(field: &str, v: &str) -> R<()> {
    if v.is_empty() || v.bytes().any(|b| b == 0 || b == b'\r' || b == b'\n') {
        return Err(Fail::new(format!(
            "replication.options.{field}: must be a single non-empty line"
        )));
    }
    Ok(())
}

fn plain_token(field: &str, v: &str) -> R<()> {
    no_control(field, v)?;
    if v.bytes()
        .any(|b| b.is_ascii_whitespace() || b == b'"' || b == b'\'')
    {
        return Err(Fail::new(format!(
            "replication.options.{field}: must not contain whitespace or quotes"
        )));
    }
    Ok(())
}

fn conf_quote(v: &str) -> String {
    let mut out = String::with_capacity(v.len() + 2);
    out.push('"');
    for c in v.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

fn strip_brackets(host: &str) -> &str {
    host.strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host)
}

fn host_of(m: &Member) -> R<String> {
    let raw = if !m.address.is_empty() {
        m.address.as_str()
    } else if !m.dns.is_empty() {
        m.dns.as_str()
    } else {
        return Err(Fail::new(format!(
            "member {} has neither address nor dns",
            m.member
        )));
    };
    let h = strip_brackets(raw.trim());
    if h.is_empty() || h.bytes().any(|b| b.is_ascii_whitespace() || b == 0) {
        return Err(Fail::new(format!("invalid host {raw:?} for {}", m.member)));
    }
    Ok(h.to_owned())
}

fn sync_target(req: &Request) -> u32 {
    match &req.topology.synchronous {
        Some(s) if s.count > 0 && !s.members.is_empty() => s.count,
        _ => 0,
    }
}

fn is_sync_member(req: &Request) -> bool {
    req.topology
        .synchronous
        .as_ref()
        .is_some_and(|s| s.count > 0 && s.members.iter().any(|m| m == &req.me.member))
}

fn is_loading_error(msg: &str) -> bool {
    msg.starts_with("LOADING")
}

fn is_noreplicas_error(msg: &str) -> bool {
    msg.starts_with("NOREPLICAS")
}

fn is_auth_error(msg: &str) -> bool {
    msg.contains("NOAUTH") || msg.contains("WRONGPASS")
}

fn is_transient_server_error(msg: &str) -> bool {
    is_loading_error(msg) || msg.starts_with("BUSY")
}

fn fingerprint(parts: &[&str]) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for p in parts {
        for &b in p.as_bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x100000001b3);
        }
        h ^= 0xff;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}\n")
}

fn remaining_timeout(deadline_ms: i64, cap: Duration) -> Duration {
    if deadline_ms <= 0 {
        return cap;
    }
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64);
    let left_ms = (deadline_ms - now_ms).max(1000) as u64;
    Duration::from_millis(left_ms).min(cap)
}

fn valid_probe_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 64
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// What this plugin tells Legion it supports (`describe`).
pub fn describe() -> Describe {
    Describe {
        spi_versions: vec![spi::VERSION.into()],
        database: "redis".into(),
        capabilities: Capabilities {
            synchronous: true,
            readable_replicas: true,
            rewind: false,
            seed_from_snapshot: false,
            probe: true,
            archive: false,
            restore: false,
        },
    }
}

/// Renders `legion-replication.conf` for primary or replica mode.
pub fn render_conf(
    o: &Options,
    datadir: &Path,
    password: Option<&str>,
    replicaof: Option<(&str, u16)>,
    min_replicas: u32,
) -> String {
    let mut lines = vec![
        "# Managed by Legion (legion-replication-redis). Do not edit.".to_owned(),
        "bind * -::*".to_owned(),
        "protected-mode no".to_owned(),
        "daemonize no".to_owned(),
        format!("port {}", o.port),
        format!("dir {}", conf_quote(&datadir.display().to_string())),
        format!("appendonly {}", if o.appendonly { "yes" } else { "no" }),
        format!("appendfsync {}", o.appendfsync),
        format!("repl-backlog-size {}", o.repl_backlog_size),
        "repl-ping-replica-period 1".to_owned(),
        "repl-diskless-sync yes".to_owned(),
        "repl-diskless-sync-delay 0".to_owned(),
        "replica-read-only yes".to_owned(),
        "replica-serve-stale-data yes".to_owned(),
        format!("min-replicas-to-write {min_replicas}"),
        format!("min-replicas-max-lag {}", o.min_replicas_max_lag),
    ];
    if let Some(sock) = &o.socket {
        lines.push(format!("unixsocket {}", conf_quote(sock)));
        lines.push("unixsocketperm 700".to_owned());
    }
    if let Some(mem) = &o.maxmemory {
        lines.push(format!("maxmemory {mem}"));
    }
    if let Some(pw) = password {
        let q = conf_quote(pw);
        lines.push(format!("requirepass {q}"));
        lines.push(format!("masterauth {q}"));
        if let Some(user) = &o.username {
            lines.push(format!("masteruser {}", conf_quote(user)));
        }
    }
    if let Some((host, port)) = replicaof {
        lines.push(format!("replicaof {} {port}", strip_brackets(host)));
    }
    lines.push(String::new());
    lines.join("\n")
}

/// Parsed fields from `INFO replication`.
#[derive(Debug, Clone)]
pub struct ParsedInfo {
    pub role_str: String,
    pub master_host: Option<String>,
    pub master_port: Option<u16>,
    pub status: Status,
}

/// Parses `INFO replication` output and the replicated `_legion:epoch` value
/// into a Legion [`Status`].
pub fn parse_info_replication(
    info: &str,
    epoch: u64,
    members: &[Member],
    max_lag: u64,
    want_sync: bool,
) -> R<ParsedInfo> {
    let mut kv = BTreeMap::new();
    for line in info.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = line.split_once(':') {
            kv.insert(k.trim(), v.trim());
        }
    }

    let role_str = kv.get("role").copied().unwrap_or("").to_owned();
    let mut detail = Map::new();
    if let Some(id) = kv.get("master_replid")
        && !id.is_empty()
    {
        detail.insert("replid".into(), Value::String((*id).to_owned()));
    }

    match role_str.as_str() {
        "master" => {
            let offset = parse_nonneg_u64(kv.get("master_repl_offset").copied()).unwrap_or(0);
            if let Some(n) = kv
                .get("connected_slaves")
                .and_then(|v| v.parse::<u64>().ok())
            {
                detail.insert("connectedReplicas".into(), Value::from(n));
            }
            let status = Status {
                role: Role::Primary,
                healthy: true,
                position: Some(Position {
                    term: epoch,
                    offset,
                }),
                upstream: None,
                streaming: false,
                synchronous: false,
                lag: None,
                detail,
                spool: None,
            };
            Ok(ParsedInfo {
                role_str,
                master_host: None,
                master_port: None,
                status,
            })
        }
        "slave" => {
            let link_status = kv.get("master_link_status").copied().unwrap_or("down");
            let sync_in_progress = kv.get("master_sync_in_progress").copied() == Some("1");
            let streaming = link_status == "up" && !sync_in_progress;

            let applied_offset =
                parse_nonneg_u64(kv.get("slave_repl_offset").copied()).unwrap_or(0);
            let read_offset = parse_nonneg_u64(kv.get("slave_read_repl_offset").copied())
                .unwrap_or(applied_offset);
            let last_io = kv
                .get("master_last_io_seconds_ago")
                .and_then(|v| v.parse::<i64>().ok())
                .filter(|&n| n >= 0)
                .map(|n| n as u64);

            let master_host = kv
                .get("master_host")
                .copied()
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            let master_port = kv.get("master_port").and_then(|v| v.parse::<u16>().ok());

            let upstream = master_host.as_deref().map(|h| resolve_upstream(h, members));

            detail.insert("linkStatus".into(), Value::String(link_status.to_owned()));
            if sync_in_progress {
                detail.insert("syncInProgress".into(), Value::Bool(true));
            }
            if let Some(down_s) = kv
                .get("master_link_down_since_seconds")
                .and_then(|v| v.parse::<i64>().ok())
                .filter(|&n| n >= 0)
            {
                detail.insert("linkDownSeconds".into(), Value::from(down_s));
            }

            let lag = if streaming {
                Some(Lag {
                    bytes: Some(read_offset.saturating_sub(applied_offset)),
                    seconds: last_io.map(|s| s as f64),
                })
            } else {
                None
            };

            let synchronous = streaming && want_sync && last_io.is_none_or(|s| s <= max_lag);

            let status = Status {
                role: Role::Replica,
                healthy: streaming,
                position: Some(Position {
                    term: epoch,
                    offset: applied_offset,
                }),
                upstream,
                streaming,
                synchronous,
                lag,
                detail,
                spool: None,
            };
            Ok(ParsedInfo {
                role_str,
                master_host,
                master_port,
                status,
            })
        }
        other => {
            if !other.is_empty() {
                detail.insert("role".into(), Value::String(other.to_owned()));
            }
            let status = Status {
                role: Role::Unknown,
                healthy: false,
                position: None,
                upstream: None,
                streaming: false,
                synchronous: false,
                lag: None,
                detail,
                spool: None,
            };
            Ok(ParsedInfo {
                role_str,
                master_host: None,
                master_port: None,
                status,
            })
        }
    }
}

fn parse_nonneg_u64(v: Option<&str>) -> Option<u64> {
    let n = v?.parse::<i64>().ok()?;
    Some(n.max(0) as u64)
}

fn resolve_upstream(master_host: &str, members: &[Member]) -> String {
    let target = strip_brackets(master_host.trim());
    for m in members {
        if (!m.address.is_empty() && strip_brackets(m.address.trim()).eq_ignore_ascii_case(target))
            || (!m.dns.is_empty() && m.dns.trim().eq_ignore_ascii_case(target))
            || m.member.eq_ignore_ascii_case(target)
        {
            return m.member.clone();
        }
    }
    target.to_owned()
}

/// Runs `operation` on `input`, the request JSON, returning the response JSON.
pub fn handle(operation: &str, input: &str, h: &mut impl Host) -> R<String> {
    if operation == "describe" {
        return Ok(serde_json::to_string(&describe()).expect("serialises"));
    }
    let req: Request =
        serde_json::from_str(input).map_err(|e| Fail::new(format!("the request: {e}")))?;
    if req.spi_version != spi::VERSION {
        return Err(Fail::new(format!(
            "unsupported spiVersion {:?}; expected {:?}",
            req.spi_version,
            spi::VERSION
        )));
    }
    if !req.operation.is_empty() && req.operation != operation {
        return Err(Fail::new(format!(
            "operation mismatch: argv {operation:?}, request {:?}",
            req.operation
        )));
    }
    let o: Options = serde_json::from_value(Value::Object(req.options.clone()))
        .map_err(|e| Fail::new(format!("replication.options: {e}")))?;
    validate_options(&o)?;
    let data = resolve_datadir(&o, h)?;
    let mut r = Redis { h, req, o, data };
    let v = match operation {
        "prepare" => r.prepare()?,
        "status" => serde_json::to_value(r.status()?).expect("serialises"),
        "promote" => r.promote()?,
        "configure" => r.configure()?,
        "probe" => serde_json::to_value(r.probe()?).expect("serialises"),
        other => return Err(Fail::new(format!("no operation {other:?}"))),
    };
    Ok(v.to_string())
}

fn validate_options(o: &Options) -> R<()> {
    if o.port == 0 {
        return Err(Fail::new("replication.options.port: must be non-zero"));
    }
    if !matches!(o.appendfsync.as_str(), "always" | "everysec" | "no") {
        return Err(Fail::new(format!(
            "replication.options.appendfsync: {:?} (expected always, everysec, or no)",
            o.appendfsync
        )));
    }
    plain_token("replBacklogSize", &o.repl_backlog_size)?;
    if let Some(m) = &o.maxmemory {
        plain_token("maxmemory", m)?;
    }
    if let Some(u) = &o.username {
        plain_token("username", u)?;
    }
    if let Some(s) = &o.socket {
        no_control("socket", s)?;
    }
    if let Some(p) = &o.password_file {
        no_control("passwordFile", p)?;
    }
    if o.min_replicas_max_lag == 0 {
        return Err(Fail::new(
            "replication.options.minReplicasMaxLag: must be at least 1",
        ));
    }
    if o.wait_timeout_ms == 0 {
        return Err(Fail::new(
            "replication.options.waitTimeoutMs: must be non-zero",
        ));
    }
    Ok(())
}

fn resolve_datadir(o: &Options, h: &impl Host) -> R<PathBuf> {
    let raw = o
        .datadir
        .clone()
        .or_else(|| h.env("REDIS_DATADIR").filter(|s| !s.is_empty()))
        .or_else(|| h.env("VALKEY_DATADIR").filter(|s| !s.is_empty()))
        .unwrap_or_else(|| "/data".into());
    no_control("datadir", &raw)?;
    Ok(PathBuf::from(raw))
}

struct Redis<'h, H: Host> {
    h: &'h mut H,
    req: Request,
    o: Options,
    data: PathBuf,
}

impl<H: Host> Redis<'_, H> {
    fn is_me(&self, m: Option<&Member>) -> bool {
        m.is_some_and(|m| m.member == self.req.me.member)
    }

    fn local_endpoint(&self) -> Endpoint {
        match &self.o.socket {
            Some(s) => Endpoint::Unix(PathBuf::from(s)),
            None => Endpoint::Tcp {
                host: "127.0.0.1".into(),
                port: self.o.port,
            },
        }
    }

    fn password(&self) -> R<Option<String>> {
        let Some(path) = self.o.password_file.as_deref() else {
            return Ok(None);
        };
        let raw = std::fs::read_to_string(path).map_err(|e| Fail::new(format!("{path}: {e}")))?;
        let trimmed = raw.trim_end_matches(['\r', '\n']).to_owned();
        if trimmed.is_empty() {
            return Err(Fail::new(format!("{path} is empty")));
        }
        if trimmed.bytes().any(|b| b == 0 || b == b'\r' || b == b'\n') {
            return Err(Fail::new(format!("{path} must be a single line")));
        }
        Ok(Some(trimmed))
    }

    fn auth_fp(&self, pw: Option<&str>) -> String {
        fingerprint(&[self.o.username.as_deref().unwrap_or(""), pw.unwrap_or("")])
    }

    fn stored_auth_fp(&self) -> Option<String> {
        std::fs::read_to_string(self.data.join(AUTH_FINGERPRINT)).ok()
    }

    fn write_file(&self, name: &str, text: &str, private: bool) -> R<()> {
        let path = self.data.join(name);
        let aside = self.data.join(format!(".{name}.new"));
        std::fs::write(&aside, text).map_err(|e| Fail::new(format!("{}: {e}", aside.display())))?;
        #[cfg(unix)]
        if private {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&aside, std::fs::Permissions::from_mode(0o600));
        }
        #[cfg(not(unix))]
        let _ = private;
        std::fs::rename(&aside, &path).map_err(|e| Fail::new(format!("{}: {e}", path.display())))
    }

    fn ensure_main_conf(&self) -> R<()> {
        let conf_path = self.data.join(CONF);
        let include_line = format!("include {}", conf_quote(&conf_path.display().to_string()));
        let main_path = self.data.join(MAIN_CONF);
        let existing = match std::fs::read_to_string(&main_path) {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(Fail::new(format!("{}: {e}", main_path.display()))),
        };
        if existing.lines().any(|l| l.trim() == include_line) {
            return Ok(());
        }
        let mut updated = existing;
        if !updated.is_empty() && !updated.ends_with('\n') {
            updated.push('\n');
        }
        updated.push_str(&include_line);
        updated.push('\n');
        self.write_file(MAIN_CONF, &updated, false)
    }

    fn write_conf(&self, password: Option<&str>, replicaof: Option<(&str, u16)>) -> R<()> {
        let min_replicas = if replicaof.is_none() {
            sync_target(&self.req)
        } else {
            0
        };
        let conf = render_conf(&self.o, &self.data, password, replicaof, min_replicas);
        self.write_file(CONF, &conf, password.is_some())?;
        self.ensure_main_conf()
    }

    fn has_data(&self) -> bool {
        if self.data.join("dump.rdb").is_file() || self.data.join("appendonly.aof").is_file() {
            return true;
        }
        let aof_dir = self.data.join("appendonlydir");
        aof_dir.is_dir() && std::fs::read_dir(&aof_dir).is_ok_and(|mut it| it.next().is_some())
    }

    fn clear_persistence(&self) -> R<()> {
        for file in ["dump.rdb", "appendonly.aof", "nodes.conf", POSITION_FILE] {
            let p = self.data.join(file);
            if p.exists() {
                std::fs::remove_file(&p)
                    .map_err(|e| Fail::new(format!("removing {}: {e}", p.display())))?;
            }
        }
        let aof_dir = self.data.join("appendonlydir");
        if aof_dir.exists() {
            std::fs::remove_dir_all(&aof_dir)
                .map_err(|e| Fail::new(format!("removing {}: {e}", aof_dir.display())))?;
        }
        if let Ok(entries) = std::fs::read_dir(&self.data) {
            for e in entries.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                if name.starts_with("temp-") && (name.ends_with(".rdb") || name.ends_with(".aof")) {
                    let _ = std::fs::remove_file(e.path());
                }
            }
        }
        Ok(())
    }

    fn offline_position(&self) -> Option<Position> {
        let raw = std::fs::read_to_string(self.data.join(POSITION_FILE)).ok()?;
        let mut parts = raw.split_whitespace();
        let term = parts.next()?.parse::<u64>().ok()?;
        let offset = parts.next()?.parse::<u64>().ok()?;
        Some(Position { term, offset })
    }

    fn record_position(&self, pos: Position) {
        if self.offline_position() == Some(pos) {
            return;
        }
        let _ = self.write_file(
            POSITION_FILE,
            &format!("{} {}\n", pos.term, pos.offset),
            false,
        );
    }

    fn local_batch(
        &mut self,
        password: Option<&str>,
        commands: &[Vec<String>],
        cap: Duration,
    ) -> Result<Vec<RespValue>, RespError> {
        let endpoint = self.local_endpoint();
        let auth = password.map(|p| (self.o.username.as_deref(), p));
        let timeout = remaining_timeout(self.req.deadline, cap);
        self.h.batch(&endpoint, auth, commands, timeout)
    }

    fn query_info_and_epoch(&mut self, password: Option<&str>) -> Result<(String, u64), RespError> {
        let cmds = vec![cmd(&["INFO", "replication"]), cmd(&["GET", EPOCH_KEY])];
        let res = self.local_batch(password, &cmds, Duration::from_secs(4))?;
        let info = res
            .first()
            .and_then(RespValue::as_str)
            .ok_or_else(|| RespError::Protocol("INFO replication did not return a string".into()))?
            .to_owned();
        let epoch = res
            .get(1)
            .and_then(RespValue::as_str)
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(0);
        Ok((info, epoch))
    }

    fn prepare(&mut self) -> R<Value> {
        if self.req.restore.is_some() {
            return Err(Fail::new(
                "prepare: point-in-time restore is not supported by the redis plugin",
            ));
        }
        std::fs::create_dir_all(&self.data)
            .map_err(|e| Fail::new(format!("creating {}: {e}", self.data.display())))?;
        let prepared = match self.req.role {
            Some(Role::Primary) => self.prepare_primary(),
            Some(Role::Replica) => self.prepare_replica(),
            _ => Err(Fail::new("prepare needs a role (primary or replica)")),
        };
        prepared.map_err(|mut f| {
            if f.code == spi::RETRY {
                f.position = self.offline_position();
            }
            f
        })
    }

    fn prepare_primary(&mut self) -> R<Value> {
        let password = self.password()?;
        let existed = self.has_data();
        let _ = std::fs::remove_file(self.data.join(REPLICA_SIGNAL));
        self.write_conf(password.as_deref(), None)?;
        self.write_file(AUTH_FINGERPRINT, &self.auth_fp(password.as_deref()), false)?;
        let action = if existed { "none" } else { "init" };
        Ok(json!({ "action": action }))
    }

    fn prepare_replica(&mut self) -> R<Value> {
        let Some(primary) = self.req.topology.primary.clone() else {
            return Err(Fail::code(spi::RETRY, "no primary named yet"));
        };
        if self.is_me(Some(&primary)) {
            return Err(Fail::new("this member is the named primary, not a replica"));
        }
        let password = self.password()?;
        let primary_host = host_of(&primary)?;

        if self.req.reclone {
            self.clear_persistence()?;
        }
        let existed = self.has_data();

        // Confirm the primary is reachable before starting the replica.
        let endpoint = Endpoint::Tcp {
            host: primary_host.clone(),
            port: self.o.port,
        };
        let auth = password.as_deref().map(|p| (self.o.username.as_deref(), p));
        let timeout = remaining_timeout(self.req.deadline, Duration::from_secs(5));
        match self.h.batch(&endpoint, auth, &[cmd(&["PING"])], timeout) {
            Ok(_) => {}
            Err(RespError::Unreachable(e)) => {
                return Err(Fail::code(
                    spi::RETRY,
                    format!("primary {} not reachable yet: {e}", primary.member),
                ));
            }
            Err(RespError::Server(e)) if is_transient_server_error(&e) => {
                return Err(Fail::code(
                    spi::RETRY,
                    format!("primary {} not ready yet: {e}", primary.member),
                ));
            }
            Err(e) => {
                return Err(Fail::new(format!(
                    "pinging primary {}: {e}",
                    primary.member
                )));
            }
        }

        self.write_file(REPLICA_SIGNAL, "", false)?;
        self.write_conf(password.as_deref(), Some((&primary_host, self.o.port)))?;
        self.write_file(AUTH_FINGERPRINT, &self.auth_fp(password.as_deref()), false)?;

        let action = if self.req.reclone {
            "reclone"
        } else if existed {
            "none"
        } else {
            "init"
        };
        Ok(json!({ "action": action }))
    }

    fn status(&mut self) -> R<Status> {
        let password = self.password()?;
        match self.query_info_and_epoch(password.as_deref()) {
            Ok((info, epoch)) => {
                let parsed = parse_info_replication(
                    &info,
                    epoch,
                    &self.req.topology.members,
                    self.o.min_replicas_max_lag,
                    is_sync_member(&self.req),
                )?;
                if let Some(pos) = parsed.status.position {
                    self.record_position(pos);
                }
                Ok(parsed.status)
            }
            Err(RespError::Server(e)) if is_loading_error(&e) => {
                let mut detail = Map::new();
                detail.insert("state".into(), Value::String("loading".into()));
                detail.insert("message".into(), Value::String(e));
                Ok(Status {
                    role: Role::Unknown,
                    healthy: false,
                    position: None,
                    upstream: None,
                    streaming: false,
                    synchronous: false,
                    lag: None,
                    detail,
                    spool: None,
                })
            }
            Err(RespError::Unreachable(e)) => Err(Fail::code(spi::RETRY, e)),
            Err(e) => Err(Fail::new(format!("status: {e}"))),
        }
    }

    fn promote(&mut self) -> R<Value> {
        if !self.is_me(self.req.topology.primary.as_ref()) {
            return Err(Fail::new("promote: the topology names another primary"));
        }
        let password = self.password()?;
        let (info, current_epoch) = self
            .query_info_and_epoch(password.as_deref())
            .map_err(map_resp_err)?;
        let parsed = parse_info_replication(
            &info,
            current_epoch,
            &self.req.topology.members,
            self.o.min_replicas_max_lag,
            false,
        )?;

        let mut cmds = Vec::new();
        match parsed.role_str.as_str() {
            "slave" => {
                cmds.push(cmd(&["REPLICAOF", "NO", "ONE"]));
            }
            "master" => {}
            other => {
                return Err(Fail::new(format!("promote: unexpected role {other:?}")));
            }
        }

        // Temporarily relax min-replicas-to-write before recording the new
        // epoch so promotion never blocks with NOREPLICAS while replicas
        // are still being reconfigured to follow this primary.
        if current_epoch < self.req.epoch {
            cmds.push(cmd(&["CONFIG", "SET", "min-replicas-to-write", "0"]));
            cmds.push(cmd(&["SET", EPOCH_KEY, &self.req.epoch.to_string()]));
        }

        let target_sync = sync_target(&self.req);
        cmds.push(cmd(&[
            "CONFIG",
            "SET",
            "min-replicas-to-write",
            &target_sync.to_string(),
        ]));
        cmds.push(cmd(&[
            "CONFIG",
            "SET",
            "min-replicas-max-lag",
            &self.o.min_replicas_max_lag.to_string(),
        ]));

        self.local_batch(password.as_deref(), &cmds, Duration::from_secs(15))
            .map_err(map_resp_err)?;

        let _ = std::fs::remove_file(self.data.join(REPLICA_SIGNAL));
        self.write_conf(password.as_deref(), None)?;
        self.write_file(AUTH_FINGERPRINT, &self.auth_fp(password.as_deref()), false)?;

        let st = self.status()?;
        Ok(json!({ "position": st.position }))
    }

    fn configure(&mut self) -> R<Value> {
        let password = self.password()?;
        let want_fp = self.auth_fp(password.as_deref());
        let auth_changed = self.stored_auth_fp().as_deref() != Some(want_fp.as_str());

        let (info, current_epoch) = match self.query_info_and_epoch(password.as_deref()) {
            Ok(v) => v,
            Err(RespError::Server(e)) if auth_changed && is_auth_error(&e) => {
                return Err(Fail::code(
                    spi::RESTART,
                    "authentication credentials changed; restart required",
                ));
            }
            Err(e) => return Err(map_resp_err(e)),
        };

        let parsed = parse_info_replication(
            &info,
            current_epoch,
            &self.req.topology.members,
            self.o.min_replicas_max_lag,
            is_sync_member(&self.req),
        )?;

        let primary = self.req.topology.primary.clone();
        if self.is_me(primary.as_ref()) {
            if parsed.role_str == "slave" {
                return Err(Fail::new(
                    "named primary but not promoted: promote it first",
                ));
            }
            if parsed.role_str != "master" {
                return Err(Fail::new(format!(
                    "configure: unexpected role {:?}",
                    parsed.role_str
                )));
            }

            let mut cmds = Vec::new();
            if current_epoch < self.req.epoch {
                cmds.push(cmd(&["CONFIG", "SET", "min-replicas-to-write", "0"]));
                cmds.push(cmd(&["SET", EPOCH_KEY, &self.req.epoch.to_string()]));
            }
            let target_sync = sync_target(&self.req);
            cmds.push(cmd(&[
                "CONFIG",
                "SET",
                "min-replicas-to-write",
                &target_sync.to_string(),
            ]));
            cmds.push(cmd(&[
                "CONFIG",
                "SET",
                "min-replicas-max-lag",
                &self.o.min_replicas_max_lag.to_string(),
            ]));
            if auth_changed {
                append_auth_config(&mut cmds, self.o.username.as_deref(), password.as_deref());
            }
            self.local_batch(password.as_deref(), &cmds, Duration::from_secs(10))
                .map_err(map_resp_err)?;

            self.write_conf(password.as_deref(), None)?;
            self.write_file(AUTH_FINGERPRINT, &want_fp, false)?;
        } else if parsed.role_str == "master" {
            return Err(Fail::code(
                spi::RESTART,
                "this member runs as a primary; it must start again as a replica",
            ));
        } else if let Some(p) = primary {
            let target_host = host_of(&p)?;
            let same_upstream = parsed
                .master_host
                .as_deref()
                .is_some_and(|h| strip_brackets(h).eq_ignore_ascii_case(&target_host))
                && parsed.master_port == Some(self.o.port);

            let mut cmds = Vec::new();
            if auth_changed {
                append_auth_config(&mut cmds, self.o.username.as_deref(), password.as_deref());
            }
            if !same_upstream || auth_changed {
                cmds.push(cmd(&["REPLICAOF", &target_host, &self.o.port.to_string()]));
            }
            if !cmds.is_empty() {
                self.local_batch(password.as_deref(), &cmds, Duration::from_secs(10))
                    .map_err(map_resp_err)?;
            }
            self.write_conf(password.as_deref(), Some((&target_host, self.o.port)))?;
            self.write_file(AUTH_FINGERPRINT, &want_fp, false)?;
        }
        Ok(json!({}))
    }

    fn probe(&mut self) -> R<Probed> {
        let probe = self
            .req
            .probe
            .clone()
            .ok_or_else(|| Fail::new("probe: missing probe request"))?;
        if !valid_probe_key(probe.key()) {
            return Err(Fail::new(format!(
                "probe: invalid key {:?} (letters, digits, '-' and '_', up to 64)",
                probe.key()
            )));
        }
        let password = self.password()?;
        let full_key = format!("{PROBE_PREFIX}{}", probe.key());

        match probe {
            Probe::Read(_) => {
                let res = self
                    .local_batch(
                        password.as_deref(),
                        &[cmd(&["GET", &full_key])],
                        Duration::from_secs(10),
                    )
                    .map_err(map_resp_err)?;
                let found = matches!(res.first(), Some(RespValue::Bulk(Some(_))));
                Ok(Probed { found })
            }
            Probe::Write(_) => {
                let sync_count = sync_target(&self.req);
                if sync_count == 0 {
                    self.local_batch(
                        password.as_deref(),
                        &[cmd(&["SET", &full_key, "1"])],
                        Duration::from_secs(15),
                    )
                    .map_err(map_resp_err)?;
                    return Ok(Probed { found: true });
                }

                // Synchronous write: retry NOREPLICAS briefly while a replica
                // reconnects after failover, and issue SET + WAIT on the exact
                // same connection so WAIT tracks this write's offset.
                let budget = remaining_timeout(
                    self.req.deadline,
                    Duration::from_millis(self.o.wait_timeout_ms),
                );
                let started = Instant::now();
                loop {
                    let rem = budget.saturating_sub(started.elapsed());
                    let wait_ms = rem.as_millis().max(1) as u64;
                    let cmds = vec![
                        cmd(&["SET", &full_key, "1"]),
                        cmd(&["WAIT", &sync_count.to_string(), &wait_ms.to_string()]),
                    ];
                    match self.local_batch(password.as_deref(), &cmds, rem + Duration::from_secs(2))
                    {
                        Ok(res) => {
                            let acked = res.get(1).and_then(RespValue::as_i64).unwrap_or(0);
                            if acked >= i64::from(sync_count) {
                                return Ok(Probed { found: true });
                            }
                            return Err(Fail::new(format!(
                                "WAIT confirmed {acked} of {sync_count} synchronous replicas within {wait_ms} ms"
                            )));
                        }
                        Err(RespError::Server(e))
                            if is_noreplicas_error(&e) && started.elapsed() < budget =>
                        {
                            self.h.sleep(Duration::from_millis(200));
                        }
                        Err(e) => return Err(map_resp_err(e)),
                    }
                }
            }
        }
    }
}

fn append_auth_config(cmds: &mut Vec<Vec<String>>, user: Option<&str>, password: Option<&str>) {
    let pw = password.unwrap_or("");
    cmds.push(cmd(&["CONFIG", "SET", "requirepass", pw]));
    cmds.push(cmd(&["CONFIG", "SET", "masterauth", pw]));
    if let Some(u) = user {
        cmds.push(cmd(&["CONFIG", "SET", "masteruser", u]));
    }
}

fn cmd(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|s| (*s).to_owned()).collect()
}

fn map_resp_err(e: RespError) -> Fail {
    match e {
        RespError::Unreachable(m) => Fail::code(spi::RETRY, m),
        RespError::Server(m) if is_transient_server_error(&m) => Fail::code(spi::RETRY, m),
        RespError::Server(m) | RespError::Protocol(m) => Fail::new(m),
    }
}

#[cfg(test)]
mod tests;
