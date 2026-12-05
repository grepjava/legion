//! The SPI v1 operations over a [`Host`] that runs MySQL's own tools
//! (`mysqld`, `mysql`, `mysqladmin`, `mysqlbinlog`): the real one
//! ([`System`]) or a test's.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use legion_api::replication::spi::{
    self, Capabilities, Describe, Lag, Member, Position, Request, Role, Status,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::gtid::{GtidSet, auto_cnf_uuid, index_files, offline_binlog_gtids, offline_relay_gtids};

/// The configuration file this plugin owns, included from `my.cnf`.
pub const CONF: &str = "legion-replication.cnf";
/// Local admin client option file (`0600`), for socket queries without
/// leaking passwords in process arguments or environment variables.
pub const CLIENT_CNF: &str = "legion-client.cnf";
/// Replication client option file (`0600`), for reaching the primary.
pub const REPL_CNF: &str = "legion-repl.cnf";
/// Marker in the data directory: this member's data is a replica's. Left
/// in place when a replica is named primary while stopped so it starts
/// read-only until Legion calls `promote`.
pub const REPLICA_SIGNAL: &str = "legion-replica.signal";
/// GTID set captured from the donor right after `CLONE INSTANCE`, before
/// this replica has written a binary log of its own.
pub const CLONED_GTID: &str = "legion-cloned.gtid";
/// Cluster identity UUID recorded in the data directory.
pub const CLUSTER_ID: &str = "legion-cluster.id";
/// Last known replication epoch on disk, used to report an offline floor
/// position when `prepare` waits with `mysqld` stopped.
pub const EPOCH_FILE: &str = "legion-epoch";
/// Completed point-in-time restore identifier (`restore.id`).
pub const RESTORE_ID: &str = "legion_restore.id";
/// Fingerprint of the last replication user/password applied on primary.
const REPL_USER_FINGERPRINT: &str = "legion-repl-user.fp";
/// Fingerprint of the last replication source/credentials applied on replica.
const REPL_SOURCE_FINGERPRINT: &str = "legion-repl-source.fp";
/// Binary log and relay log base names inside the data directory.
pub const BINLOG_BASE: &str = "legion-bin";
pub const BINLOG_INDEX: &str = "legion-bin.index";
pub const RELAY_LOG_BASE: &str = "legion-relay-bin";
pub const RELAY_LOG_INDEX: &str = "legion-relay-bin.index";
/// Staging directories for native MySQL `CLONE INSTANCE`.
// Must NOT start with `.`: InnoDB skips hidden (dot-prefixed) directories
// when discovering tablespaces during startup.
const CLONE_INIT_DIR: &str = "legion_clone_init";
const CLONE_DATA_DIR: &str = "legion_clone_data";
const CLONING_MARKER: &str = ".legion_cloning";
/// Member name whose ZFS snapshot seed has already been finalized on this
/// data directory (so retries are idempotent while replica-to-replica
/// snapshots still run fresh identity fixup for the new member).
pub const SEEDED_MARKER: &str = "legion-seeded";
/// Spool directory in the data directory where closed binary logs are
/// hard-linked for Legion's archiver (`replication.archive`).
pub const SPOOL: &str = "legion_binlog";
/// Hidden cursor file inside `SPOOL` (ignored by Legion's archiver).
const SPOOL_CURSOR: &str = ".cursor";
/// Maximum files held in the spool before refusing further spooling.
pub const SPOOL_MAX: usize = 1024;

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

    fn code(code: &'static str, message: impl Into<String>) -> Self {
        Fail {
            code,
            message: message.into(),
            position: None,
        }
    }
}

type R<T> = Result<T, Fail>;

/// What a command did.
#[derive(Debug, Clone, Default)]
pub struct Output {
    pub ok: bool,
    pub stdout: String,
    pub stderr: String,
}

/// A spawned background child process (ephemeral `mysqld` used during
/// `CLONE INSTANCE` or point-in-time `mysqlbinlog` restore).
pub trait Child {
    /// Returns `Ok(Some(success))` if the child has exited, `Ok(None)` if
    /// still running.
    fn try_exited(&mut self) -> R<Option<bool>>;
    /// Terminates and reaps the child if still running.
    fn kill(&mut self);
    /// Captured stderr output so far, for error diagnostics.
    fn stderr(&self) -> String {
        String::new()
    }
}

/// Runs MySQL's tools.
pub trait Host {
    fn run(
        &mut self,
        program: &str,
        args: &[String],
        env: &[(&str, String)],
        stdin: Option<&str>,
        deadline: i64,
    ) -> R<Output>;

    /// Runs a long command while optionally polling a progress command
    /// (such as querying `performance_schema.clone_progress`) and writing
    /// `progress: ...` lines to stderr.
    fn run_with_progress(
        &mut self,
        program: &str,
        args: &[String],
        env: &[(&str, String)],
        stdin: Option<&str>,
        poll: Option<(&str, &[String])>,
        deadline: i64,
    ) -> R<Output> {
        let _ = poll;
        self.run(program, args, env, stdin, deadline)
    }

    /// Spawns a background process (e.g. an ephemeral `mysqld`).
    fn spawn(
        &mut self,
        program: &str,
        args: &[String],
        env: &[(&str, String)],
    ) -> R<Box<dyn Child>>;

    /// Pipes `left`'s stdout directly into `right`'s stdin (e.g.
    /// `mysqlbinlog ... | mysql ...`), streaming without buffering in RAM.
    fn run_pipe(
        &mut self,
        left: (&str, &[String], &[(&str, String)]),
        right: (&str, &[String], &[(&str, String)]),
        deadline: i64,
    ) -> R<Output>;

    fn env(&self, key: &str) -> Option<String>;
}

/// Resolves `program` against `PATH`, falling back to standard non-`PATH`
/// locations for `mysqld` (FreeBSD ports place it in
/// `/usr/local/libexec/mysqld`, many Linux distributions in `/usr/sbin/mysqld`).
pub fn resolve_program(program: &str) -> PathBuf {
    let extras: &[&Path] = if program == "mysqld" {
        &[
            Path::new("/usr/local/libexec/mysqld"),
            Path::new("/usr/sbin/mysqld"),
            Path::new("/usr/local/sbin/mysqld"),
            Path::new("/usr/libexec/mysqld"),
        ]
    } else {
        &[]
    };
    resolve_program_in(program, std::env::var_os("PATH").as_deref(), extras)
}

pub fn resolve_program_in(
    program: &str,
    path_env: Option<&std::ffi::OsStr>,
    extras: &[&Path],
) -> PathBuf {
    if program.contains('/') || program.contains('\\') {
        return PathBuf::from(program);
    }
    if let Some(paths) = path_env {
        for dir in std::env::split_paths(paths) {
            let candidate = dir.join(program);
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    for &p in extras {
        if p.is_file() {
            return p.to_path_buf();
        }
    }
    PathBuf::from(program)
}

/// The jail's own processes.
pub struct System;

struct SystemChild {
    child: std::process::Child,
    stderr: std::sync::Arc<std::sync::Mutex<String>>,
}

impl Child for SystemChild {
    fn try_exited(&mut self) -> R<Option<bool>> {
        match self.child.try_wait() {
            Ok(Some(s)) => Ok(Some(s.success())),
            Ok(None) => Ok(None),
            Err(e) => Err(Fail::new(format!("waiting for mysqld: {e}"))),
        }
    }

    fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    fn stderr(&self) -> String {
        self.stderr
            .lock()
            .map_or_else(|e| e.into_inner().clone(), |s| s.clone())
    }
}

impl Drop for SystemChild {
    fn drop(&mut self) {
        if let Ok(None) = self.child.try_wait() {
            self.kill();
        }
    }
}

impl Host for System {
    fn run(
        &mut self,
        program: &str,
        args: &[String],
        env: &[(&str, String)],
        stdin: Option<&str>,
        deadline: i64,
    ) -> R<Output> {
        run_system(program, args, env, stdin, None, deadline)
    }

    fn run_with_progress(
        &mut self,
        program: &str,
        args: &[String],
        env: &[(&str, String)],
        stdin: Option<&str>,
        poll: Option<(&str, &[String])>,
        deadline: i64,
    ) -> R<Output> {
        run_system(program, args, env, stdin, poll, deadline)
    }

    fn spawn(
        &mut self,
        program: &str,
        args: &[String],
        env: &[(&str, String)],
    ) -> R<Box<dyn Child>> {
        use std::io::Read;
        use std::process::{Command, Stdio};
        use std::sync::{Arc, Mutex};
        let mut cmd = Command::new(resolve_program(program));
        cmd.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        for (k, v) in env {
            cmd.env(k, v);
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| Fail::new(format!("spawning {program}: {e}")))?;
        let stderr = Arc::new(Mutex::new(String::new()));
        if let Some(mut pipe) = child.stderr.take() {
            let sink = stderr.clone();
            std::thread::spawn(move || {
                let mut buf = [0u8; 4096];
                while let Ok(n) = pipe.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    let chunk = String::from_utf8_lossy(&buf[..n]);
                    if let Ok(mut s) = sink.lock() {
                        s.push_str(&chunk);
                    }
                }
            });
        }
        Ok(Box::new(SystemChild { child, stderr }))
    }

    fn run_pipe(
        &mut self,
        left: (&str, &[String], &[(&str, String)]),
        right: (&str, &[String], &[(&str, String)]),
        deadline: i64,
    ) -> R<Output> {
        use std::io::Read;
        use std::process::{Command, Stdio};

        let mut lcmd = Command::new(resolve_program(left.0));
        lcmd.args(left.1)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (k, v) in left.2 {
            lcmd.env(k, v);
        }
        let mut lchild = lcmd
            .spawn()
            .map_err(|e| Fail::new(format!("running {}: {e}", left.0)))?;
        let lout = lchild
            .stdout
            .take()
            .ok_or_else(|| Fail::new(format!("{}: no stdout pipe", left.0)))?;

        let mut rcmd = Command::new(resolve_program(right.0));
        rcmd.args(right.1)
            .stdin(Stdio::from(lout))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (k, v) in right.2 {
            rcmd.env(k, v);
        }
        let mut rchild = match rcmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                let _ = lchild.kill();
                let _ = lchild.wait();
                return Err(Fail::new(format!("running {}: {e}", right.0)));
            }
        };

        let drain = |p: Option<Box<dyn Read + Send>>| {
            std::thread::spawn(move || {
                let mut s = String::new();
                if let Some(mut p) = p {
                    let _ = p.read_to_string(&mut s);
                }
                s
            })
        };
        let lerr = drain(lchild.stderr.take().map(|p| Box::new(p) as _));
        let rout = drain(rchild.stdout.take().map(|p| Box::new(p) as _));
        let rerr = drain(rchild.stderr.take().map(|p| Box::new(p) as _));

        let (mut lstatus, mut rstatus) = (None, None);
        while lstatus.is_none() || rstatus.is_none() {
            if lstatus.is_none() {
                lstatus = lchild
                    .try_wait()
                    .map_err(|e| Fail::new(format!("waiting for {}: {e}", left.0)))?;
            }
            if rstatus.is_none() {
                rstatus = rchild
                    .try_wait()
                    .map_err(|e| Fail::new(format!("waiting for {}: {e}", right.0)))?;
            }
            if lstatus.is_some() && rstatus.is_some() {
                break;
            }
            if now() >= deadline {
                let _ = lchild.kill();
                let _ = rchild.kill();
                let _ = lchild.wait();
                let _ = rchild.wait();
                return Err(Fail::new(format!(
                    "{} | {} did not finish in time",
                    left.0, right.0
                )));
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }

        let lok = lstatus.is_some_and(|s| s.success());
        let rok = rstatus.is_some_and(|s| s.success());
        let mut stderr = String::new();
        let le = lerr.join().unwrap_or_default();
        let re = rerr.join().unwrap_or_default();
        if !le.trim().is_empty() {
            stderr.push_str(&le);
            if !stderr.ends_with('\n') {
                stderr.push('\n');
            }
        }
        if !re.trim().is_empty() {
            stderr.push_str(&re);
        }
        Ok(Output {
            ok: lok && rok,
            stdout: rout.join().unwrap_or_default(),
            stderr,
        })
    }

    fn env(&self, key: &str) -> Option<String> {
        std::env::var(key).ok()
    }
}

/// Formats a tab-separated row from `performance_schema.clone_progress`
/// (`STAGE\tSTATE\tESTIMATE\tDATA`) as a Legion `progress: ` line.
pub fn format_clone_progress(row: &str) -> Option<String> {
    let line = row.lines().find(|l| !l.trim().is_empty())?;
    let f: Vec<&str> = line.trim_end_matches(['\r', '\n']).split('\t').collect();
    if f.len() < 4 {
        return None;
    }
    let stage = f[0].trim();
    if stage.is_empty() {
        return None;
    }
    let est: u64 = f[2].trim().parse().unwrap_or(0);
    let data: u64 = f[3].trim().parse().unwrap_or(0);
    let text = if let Some(pct) = data.saturating_mul(100).checked_div(est) {
        let pct = pct.min(100);
        format!(
            "{}clone: {stage} {}/{} MiB ({pct}%)",
            spi::PROGRESS,
            data / (1024 * 1024),
            est / (1024 * 1024),
        )
    } else if data > 0 {
        format!(
            "{}clone: {stage} {} MiB",
            spi::PROGRESS,
            data / (1024 * 1024)
        )
    } else {
        format!("{}clone: {stage}", spi::PROGRESS)
    };
    Some(text)
}

fn run_system(
    program: &str,
    args: &[String],
    env: &[(&str, String)],
    stdin: Option<&str>,
    poll: Option<(&str, &[String])>,
    deadline: i64,
) -> R<Output> {
    use std::io::Read;
    use std::process::{Command, Stdio};

    let mut cmd = Command::new(resolve_program(program));
    cmd.args(args)
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in env {
        cmd.env(k, v);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| Fail::new(format!("running {program}: {e}")))?;
    if let (Some(text), Some(mut pipe)) = (stdin, child.stdin.take()) {
        pipe.write_all(text.as_bytes())
            .map_err(|e| Fail::new(format!("writing to {program}: {e}")))?;
    }
    let read = |p: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut s = String::new();
            if let Some(mut p) = p {
                let _ = p.read_to_string(&mut s);
            }
            s
        })
    };
    let out = read(child.stdout.take().map(|p| Box::new(p) as _));
    let err = read(child.stderr.take().map(|p| Box::new(p) as _));
    let mut last_poll = now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Fail::new(format!("{program} did not finish in time")));
            }
            Ok(None) => {
                if let Some((pprog, pargs)) = poll
                    && now() - last_poll >= 2_000
                {
                    last_poll = now();
                    if let Ok(po) = Command::new(resolve_program(pprog)).args(pargs).output()
                        && po.status.success()
                        && let Some(line) =
                            format_clone_progress(&String::from_utf8_lossy(&po.stdout))
                    {
                        let _ = writeln!(std::io::stderr().lock(), "{line}");
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Err(e) => return Err(Fail::new(format!("waiting for {program}: {e}"))),
        }
    };
    Ok(Output {
        ok: status.success(),
        stdout: out.join().unwrap_or_default(),
        stderr: err.join().unwrap_or_default(),
    })
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// The Service's `replication.options`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct Options {
    /// Unset, `$MYSQL_DATADIR`, else `/var/db/mysql`.
    datadir: Option<String>,
    port: u16,
    /// Where the server's Unix socket is, for the plugin's own queries.
    socket: String,
    /// Local administrative user the plugin connects as over the socket.
    admin_user: String,
    /// Optional Secret file for the admin user's password.
    admin_password_file: Option<String>,
    replication_user: String,
    replication_password_file: Option<String>,
    /// Seconds each member retains binary logs so stopped replicas can
    /// catch up via GTID auto-position without re-cloning.
    binlog_expire_seconds: u64,
    /// Maximum size of a single binary log file before rotation.
    max_binlog_size: String,
    /// Semi-synchronous acknowledgement timeout in milliseconds while
    /// synchronous replicas are active.
    semi_sync_timeout_ms: u64,
    /// Extra arguments passed to `mysqld --initialize-insecure`.
    init_args: Vec<String>,
    /// Create a remote `'adminUser'@'%'` account when `adminPasswordFile`
    /// is set so clients on the pod network can connect.
    allow_clients: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            datadir: None,
            port: 3306,
            socket: "/tmp/mysql.sock".into(),
            admin_user: "root".into(),
            admin_password_file: None,
            replication_user: "replicator".into(),
            replication_password_file: None,
            binlog_expire_seconds: 259_200, // 3 days
            max_binlog_size: "64M".into(),
            semi_sync_timeout_ms: 10_000_000,
            init_args: Vec::new(),
            allow_clients: true,
        }
    }
}

/// Characters safe inside config paths and plain settings.
fn plain(what: &str, v: &str) -> R<()> {
    let ok = !v.is_empty()
        && v.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._:/-".contains(&b));
    if ok {
        Ok(())
    } else {
        Err(Fail::new(format!(
            "{what} {v:?}: letters, digits and ._:/- only"
        )))
    }
}

/// Validates a MySQL username (max 32 chars, lower-case identifier).
fn identifier(what: &str, v: &str) -> R<()> {
    let ok = v.len() <= 32
        && v.bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b == b'_')
        && v.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    if ok {
        Ok(())
    } else {
        Err(Fail::new(format!(
            "{what} {v:?}: a lower-case MySQL name up to 32 chars (letters, digits, _)"
        )))
    }
}

/// Deterministic, unique MySQL `server_id` (`>= 1`) from member ordinal.
pub fn server_id(ordinal: u32) -> u32 {
    ordinal.saturating_add(1).max(1)
}

/// A MySQL SQL string literal: escapes both backslashes and single quotes
/// (MySQL interprets `\` as an escape inside `'...'` by default).
pub fn sql_literal(s: &str) -> String {
    let escaped = s.replace('\\', "\\\\").replace('\'', "\\'");
    format!("'{escaped}'")
}

/// A quoted option value for MySQL `.cnf` option files.
pub fn cnf_value(s: &str) -> String {
    let escaped = s
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\r', "\\r");
    format!("\"{escaped}\"")
}

/// Formats `host:port` for MySQL's `clone_valid_donor_list` (bracketing
/// IPv6 addresses).
pub fn donor_addr(host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

/// Converts an RFC 3339 UTC timestamp (`2026-11-25T10:00:00Z` or
/// `2026-11-25T10:00:00.250Z`) to the `YYYY-MM-DD HH:MM:SS` form accepted
/// by `mysqlbinlog --stop-datetime` (run with `TZ=UTC`).
pub fn mysql_time(t: &str) -> String {
    let s = t.strip_suffix('Z').unwrap_or(t);
    let s = s.split('.').next().unwrap_or(s);
    s.replacen('T', " ", 1)
}

/// Simple deterministic 64-bit FNV-1a fingerprint (hex) for detecting
/// credential or topology changes without storing secrets in plaintext.
fn fingerprint(parts: &[&str]) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for p in parts {
        for b in p.as_bytes() {
            h ^= u64::from(*b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        h ^= 0xff;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{h:016x}\n")
}

/// Builds a `[client]` option file for local or remote `mysql`/`mysqladmin`.
pub fn client_cnf(user: &str, password: Option<&str>, socket: Option<&str>) -> String {
    let mut s = format!("[client]\nuser = {}\n", cnf_value(user));
    if let Some(pw) = password {
        s.push_str(&format!("password = {}\n", cnf_value(pw)));
    }
    if let Some(sock) = socket {
        s.push_str(&format!("socket = {}\n", cnf_value(sock)));
    }
    s
}

/// The `[mysqld]` configuration file for a member's role: GTID
/// auto-position, crash-safe binary/relay logs, native `CLONE` and
/// semi-synchronous replication plugins, and role-appropriate read-only
/// mode.
pub fn conf(o: &Options, data: &Path, me: &Member, as_replica: bool, archive: bool) -> String {
    let ro = if as_replica { "ON" } else { "OFF" };
    let semi_replica = if as_replica { "ON" } else { "OFF" };
    let event_sched = if archive { "ON" } else { "OFF" };
    format!(
        "# Written by Legion's MySQL replication plugin at each prepare and configure.\n\
         [mysqld]\n\
         bind-address = *\n\
         skip-name-resolve = ON\n\
         port = {port}\n\
         socket = {socket}\n\
         datadir = {data}\n\
         server-id = {sid}\n\
         report-host = {member}\n\
         report-port = {port}\n\
         gtid-mode = ON\n\
         enforce-gtid-consistency = ON\n\
         log-bin = {binlog}\n\
         binlog-format = ROW\n\
         binlog-row-image = FULL\n\
         log-replica-updates = ON\n\
         sync-binlog = 1\n\
         innodb-flush-log-at-trx-commit = 1\n\
         binlog-expire-logs-seconds = {expire}\n\
         max-binlog-size = {max_binlog}\n\
         relay-log = {relay}\n\
         relay-log-recovery = ON\n\
         skip-replica-start = ON\n\
         read-only = {ro}\n\
         super-read-only = {ro}\n\
         event-scheduler = {event_sched}\n\
         plugin-load-add = mysql_clone.so\n\
         plugin-load-add = rpl_semi_sync_source=semisync_source.so\n\
         plugin-load-add = rpl_semi_sync_replica=semisync_replica.so\n\
         loose-rpl-semi-sync-source-enabled = OFF\n\
         loose-rpl-semi-sync-source-wait-point = AFTER_SYNC\n\
         loose-rpl-semi-sync-source-timeout = {semi_timeout}\n\
         loose-rpl-semi-sync-replica-enabled = {semi_replica}\n",
        port = o.port,
        socket = o.socket,
        data = data.display(),
        sid = server_id(me.ordinal),
        member = me.member,
        binlog = BINLOG_BASE,
        expire = o.binlog_expire_seconds,
        max_binlog = o.max_binlog_size,
        relay = RELAY_LOG_BASE,
        semi_timeout = o.semi_sync_timeout_ms,
    )
}

/// SQL run via `--init-file` when initializing the first primary: creates
/// the replication user (with `REPLICATION SLAVE`, `REPLICATION CLIENT`,
/// `BACKUP_ADMIN` for `CLONE INSTANCE`, and read access to `_legion`),
/// sets admin passwords if configured, and initializes `_legion` metadata
/// tables.
pub fn init_sql(
    o: &Options,
    repl_password: &str,
    admin_password: Option<&str>,
    epoch: u64,
) -> String {
    let mut sql = String::new();
    sql.push_str(&replication_user_sql(&o.replication_user, repl_password));
    if let Some(apw) = admin_password {
        let u = sql_literal(&o.admin_user);
        let p = sql_literal(apw);
        sql.push_str(&format!("ALTER USER {u}@'localhost' IDENTIFIED BY {p};\n"));
        if o.allow_clients {
            sql.push_str(&format!(
                "CREATE USER IF NOT EXISTS {u}@'%' IDENTIFIED BY {p};\n\
                 ALTER USER {u}@'%' IDENTIFIED BY {p};\n\
                 GRANT ALL PRIVILEGES ON *.* TO {u}@'%' WITH GRANT OPTION;\n"
            ));
        }
    }
    sql.push_str(&format!(
        "CREATE DATABASE IF NOT EXISTS _legion;\n\
         CREATE TABLE IF NOT EXISTS _legion.cluster (id VARCHAR(64) PRIMARY KEY) ENGINE=InnoDB;\n\
         INSERT IGNORE INTO _legion.cluster (id) VALUES (UUID());\n\
         CREATE TABLE IF NOT EXISTS _legion.epoch (epoch BIGINT UNSIGNED PRIMARY KEY, at TIMESTAMP DEFAULT CURRENT_TIMESTAMP) ENGINE=InnoDB;\n\
         INSERT IGNORE INTO _legion.epoch (epoch) VALUES ({epoch});\n\
         CREATE TABLE IF NOT EXISTS _legion.probe (k VARCHAR(64) PRIMARY KEY, at TIMESTAMP DEFAULT CURRENT_TIMESTAMP) ENGINE=InnoDB;\n\
         GRANT SELECT ON _legion.* TO {}@'%';\n\
         FLUSH PRIVILEGES;\n",
        sql_literal(&o.replication_user),
    ));
    sql
}

/// SQL ensuring the replication user exists with the current password and
/// required replication + `CLONE` donor (`BACKUP_ADMIN`) privileges.
pub fn replication_user_sql(user: &str, password: &str) -> String {
    let u = sql_literal(user);
    let p = sql_literal(password);
    format!(
        "CREATE USER IF NOT EXISTS {u}@'%' IDENTIFIED BY {p};\n\
         ALTER USER {u}@'%' IDENTIFIED BY {p};\n\
         GRANT REPLICATION SLAVE, REPLICATION CLIENT, BACKUP_ADMIN ON *.* TO {u}@'%';\n"
    )
}

/// SQL run on every `status` call: one tab-separated row of 14 fields,
/// ending with `@@global.server_uuid` (always non-empty so trailing tabs
/// cannot be clipped). Newlines inside GTID sets are stripped in SQL.
const STATUS_SQL: &str = "SELECT \
 @@global.read_only, \
 @@global.super_read_only, \
 COALESCE((SELECT MAX(epoch) FROM _legion.epoch), 0), \
 REPLACE(REPLACE(@@global.gtid_executed, '\\n', ''), '\\r', ''), \
 COALESCE(REPLACE(REPLACE((SELECT RECEIVED_TRANSACTION_SET FROM performance_schema.replication_connection_status WHERE CHANNEL_NAME = ''), '\\n', ''), '\\r', ''), ''), \
 COALESCE((SELECT SERVICE_STATE FROM performance_schema.replication_connection_status WHERE CHANNEL_NAME = ''), ''), \
 COALESCE((SELECT SERVICE_STATE FROM performance_schema.replication_applier_status WHERE CHANNEL_NAME = ''), ''), \
 COALESCE((SELECT HOST FROM performance_schema.replication_connection_configuration WHERE CHANNEL_NAME = ''), ''), \
 COALESCE((SELECT VARIABLE_VALUE FROM performance_schema.global_status WHERE VARIABLE_NAME = 'Rpl_semi_sync_replica_status'), ''), \
 COALESCE((SELECT VARIABLE_VALUE FROM performance_schema.global_status WHERE VARIABLE_NAME = 'Rpl_semi_sync_source_clients'), '0'), \
 COALESCE((SELECT TIMESTAMPDIFF(MICROSECOND, LAST_APPLIED_TRANSACTION_ORIGINAL_COMMIT_TIMESTAMP, LAST_APPLIED_TRANSACTION_END_APPLY_TIMESTAMP) / 1000000.0 FROM performance_schema.replication_applier_status_by_worker WHERE CHANNEL_NAME = '' AND LAST_APPLIED_TRANSACTION_ORIGINAL_COMMIT_TIMESTAMP > '1970-01-01 00:00:01' ORDER BY LAST_APPLIED_TRANSACTION_END_APPLY_TIMESTAMP DESC LIMIT 1), ''), \
 COALESCE((SELECT LAST_ERROR_MESSAGE FROM performance_schema.replication_connection_status WHERE CHANNEL_NAME = ''), ''), \
 COALESCE(NULLIF((SELECT LAST_ERROR_MESSAGE FROM performance_schema.replication_applier_status_by_coordinator WHERE CHANNEL_NAME = ''), ''), (SELECT LAST_ERROR_MESSAGE FROM performance_schema.replication_applier_status_by_worker WHERE CHANNEL_NAME = '' AND LAST_ERROR_NUMBER != 0 LIMIT 1), ''), \
 @@global.server_uuid";

/// Parsed result of [`STATUS_SQL`] plus the server's UUID for archiving.
pub struct ParsedStatus {
    pub status: Status,
    pub server_uuid: String,
    pub term: u64,
}

/// Parses the tab-separated line returned by [`STATUS_SQL`].
pub fn parse_status(line: &str, members: &[Member]) -> R<ParsedStatus> {
    let raw = line.trim_end_matches(['\r', '\n']);
    let f: Vec<&str> = raw.split('\t').collect();
    if f.len() != 14 {
        return Err(Fail::new(format!(
            "unexpected status row ({} fields): {raw:?}",
            f.len()
        )));
    }
    let read_only = f[0] == "1" || f[0].eq_ignore_ascii_case("ON");
    let super_ro = f[1] == "1" || f[1].eq_ignore_ascii_case("ON");
    let is_replica = read_only || super_ro;
    let term: u64 = f[2].parse().unwrap_or(0);
    let executed = GtidSet::parse(f[3]).map_err(|e| Fail::new(format!("gtid_executed: {e}")))?;
    let received =
        GtidSet::parse(f[4]).map_err(|e| Fail::new(format!("received_transaction_set: {e}")))?;
    let combined = if is_replica {
        executed.union(&received)
    } else {
        executed.clone()
    };
    let offset = combined.count();
    let io_state = f[5];
    let sql_state = f[6];
    let source_host = f[7];
    let semi_replica = f[8];
    let semi_clients: u64 = f[9].parse().unwrap_or(0);
    let lag_secs: Option<f64> = f[10].parse().ok().map(|v: f64| v.max(0.0));
    let io_error = f[11];
    let sql_error = f[12];
    let server_uuid = f[13].trim().to_ascii_lowercase();

    let streaming = is_replica && io_state.eq_ignore_ascii_case("ON");
    let synchronous = streaming && semi_replica.eq_ignore_ascii_case("ON");
    let healthy = if is_replica {
        sql_error.is_empty()
    } else {
        true
    };

    let upstream = (is_replica && !source_host.is_empty()).then(|| {
        members
            .iter()
            .find(|m| m.address == source_host || m.dns == source_host)
            .map_or_else(|| source_host.to_owned(), |m| m.member.clone())
    });

    let lag = is_replica.then(|| {
        let unapplied = combined.subtract(&executed).count();
        Lag {
            bytes: Some(unapplied),
            seconds: if unapplied == 0 && streaming && sql_state.eq_ignore_ascii_case("ON") {
                Some(0.0)
            } else {
                lag_secs
            },
        }
    });

    let mut detail = serde_json::Map::new();
    if !server_uuid.is_empty() {
        detail.insert("serverUuid".into(), json!(server_uuid));
    }
    if !f[3].is_empty() {
        detail.insert("gtidExecuted".into(), json!(f[3]));
    }
    if is_replica {
        if !io_state.is_empty() {
            detail.insert("ioState".into(), json!(io_state));
        }
        if !sql_state.is_empty() {
            detail.insert("sqlState".into(), json!(sql_state));
        }
        if !io_error.is_empty() {
            detail.insert("ioError".into(), json!(io_error));
        }
        if !sql_error.is_empty() {
            detail.insert("sqlError".into(), json!(sql_error));
        }
    } else if semi_clients > 0 {
        detail.insert("semiSyncClients".into(), json!(semi_clients));
    }

    Ok(ParsedStatus {
        status: Status {
            role: if is_replica {
                Role::Replica
            } else {
                Role::Primary
            },
            healthy,
            position: Some(Position { term, offset }),
            upstream,
            streaming,
            synchronous,
            lag,
            detail,
            spool: None,
        },
        server_uuid,
        term,
    })
}

/// Whether a MySQL client error is transient and worth retrying.
fn unreachable(text: &str) -> bool {
    [
        "Can't connect to",
        "Lost connection to",
        "Connection refused",
        "No route to host",
        "Server shutdown in progress",
        "MySQL server has gone away",
        "Unknown MySQL server host",
        "Timed out",
        "timed out",
        "ERROR 2002",
        "ERROR 2003",
        "ERROR 2005",
        "ERROR 2006",
        "ERROR 2013",
        "ERROR 1053",
        "ERROR 3862",
    ]
    .iter()
    .any(|s| text.contains(s))
}

fn tail(text: &str) -> String {
    let lines: Vec<&str> = text
        .trim()
        .lines()
        .filter(|l| !l.contains("Using a password on the command line"))
        .collect();
    let errors: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|l| l.contains("[ERROR]") && !l.contains("[MY-010119]"))
        .collect();
    if !errors.is_empty() {
        return errors[errors.len().saturating_sub(3)..].join(" / ");
    }
    lines[lines.len().saturating_sub(3)..].join(" / ")
}

/// Spool path as the container sees it (POSIX `/`).
fn spool_of(data: &Path) -> String {
    spool_dir(data).display().to_string()
}

fn spool_dir(data: &Path) -> PathBuf {
    PathBuf::from(format!("{}/{SPOOL}", data.display()))
}

/// Number of finished files currently waiting in `spool`.
fn spooled(spool: &Path) -> usize {
    std::fs::read_dir(spool).map_or(0, |d| {
        d.flatten()
            .filter(|e| {
                let n = e.file_name().to_string_lossy().into_owned();
                !n.ends_with(".part") && !n.starts_with('.')
            })
            .count()
    })
}

/// Archives closed binary log files from `datadir` into `spool` using
/// hard-links (falling back to atomic copy-and-rename), named
/// `<epoch:08>-<server_uuid>-<binlog_name>` so lexicographical order is
/// chronological across epochs and unique per server.
///
/// When `include_last` is `false` (database running), the newest file in
/// `legion-bin.index` is skipped because `mysqld` is actively writing it.
/// When `include_last` is `true` (database stopped, before reclone), every
/// remaining binary log is archived too.
pub fn archive_binlogs(
    datadir: &Path,
    spool: &Path,
    server_uuid: &str,
    epoch: u64,
    include_last: bool,
) -> Result<usize, String> {
    let files = index_files(datadir, BINLOG_INDEX);
    if files.is_empty() {
        return Ok(0);
    }
    let eligible = if include_last {
        &files[..]
    } else {
        &files[..files.len().saturating_sub(1)]
    };
    if eligible.is_empty() {
        return Ok(0);
    }
    std::fs::create_dir_all(spool).map_err(|e| format!("{}: {e}", spool.display()))?;
    let cursor_path = spool.join(SPOOL_CURSOR);
    let last_done = std::fs::read_to_string(&cursor_path)
        .ok()
        .map(|s| s.trim().to_owned())
        .unwrap_or_default();
    let tag = if server_uuid.is_empty() {
        "unknown"
    } else {
        server_uuid
    };
    let mut archived = 0usize;
    let mut newest = last_done.clone();

    for path in eligible {
        let Some(base) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !last_done.is_empty() && base <= last_done.as_str() {
            continue;
        }
        if !path.is_file() {
            continue;
        }
        let held = spooled(spool);
        if held >= SPOOL_MAX {
            return Err(format!(
                "{} holds {held} files Legion has not shipped yet: see the Service's status.archive",
                spool.display()
            ));
        }
        let dst_name = format!("{epoch:08}-{tag}-{base}");
        let kept = spool.join(&dst_name);
        if !kept.exists() {
            let aside = spool.join(format!("{dst_name}.part"));
            let _ = std::fs::remove_file(&aside);
            let linked = std::fs::hard_link(path, &aside)
                .or_else(|_| {
                    std::fs::copy(path, &aside)?;
                    std::fs::OpenOptions::new()
                        .write(true)
                        .open(&aside)?
                        .sync_all()?;
                    Ok::<(), std::io::Error>(())
                })
                .and_then(|()| {
                    std::fs::rename(&aside, &kept)?;
                    #[cfg(unix)]
                    std::fs::File::open(spool)?.sync_all()?;
                    Ok(())
                });
            if let Err(e) = linked {
                let _ = std::fs::remove_file(&aside);
                return Err(format!("archiving {base}: {e}"));
            }
        }
        newest = base.to_owned();
        archived += 1;
    }

    if newest != last_done {
        let aside = spool.join(format!("{SPOOL_CURSOR}.part"));
        std::fs::write(&aside, format!("{newest}\n"))
            .and_then(|()| std::fs::rename(&aside, &cursor_path))
            .map_err(|e| format!("{}: {e}", cursor_path.display()))?;
    }
    Ok(archived)
}

pub fn describe() -> Describe {
    Describe {
        spi_versions: vec![spi::VERSION.into()],
        database: "mysql".into(),
        capabilities: Capabilities {
            synchronous: true,
            readable_replicas: true,
            rewind: false,
            seed_from_snapshot: true,
            probe: true,
            archive: true,
            restore: true,
        },
    }
}

/// Primary identity returned by `identify_primary`.
#[derive(Debug, Clone)]
struct PrimaryIdentity {
    #[allow(dead_code)]
    server_uuid: String,
    gtid_executed: GtidSet,
    gtid_purged: GtidSet,
    cluster_id: String,
    epoch: u64,
}

/// One call.
struct Mysql<'h, H: Host> {
    h: &'h mut H,
    req: Request,
    o: Options,
    data: PathBuf,
}

/// Runs `operation` on `input`, the request, returning the response JSON.
pub fn handle(operation: &str, input: &str, h: &mut impl Host) -> R<String> {
    if operation == "describe" {
        return Ok(serde_json::to_string(&describe()).expect("serialises"));
    }
    let req: Request =
        serde_json::from_str(input).map_err(|e| Fail::new(format!("the request: {e}")))?;
    let o: Options = serde_json::from_value(Value::Object(req.options.clone()))
        .map_err(|e| Fail::new(format!("replication.options: {e}")))?;
    identifier("replicationUser", &o.replication_user)?;
    identifier("adminUser", &o.admin_user)?;
    plain("socket", &o.socket)?;
    plain("maxBinlogSize", &o.max_binlog_size)?;
    let data = PathBuf::from(
        o.datadir
            .clone()
            .or_else(|| h.env("MYSQL_DATADIR"))
            .unwrap_or_else(|| "/var/db/mysql".into()),
    );
    plain("datadir", &data.display().to_string())?;
    let mut m = Mysql { h, req, o, data };
    let v = match operation {
        "prepare" => m.prepare()?,
        "status" => serde_json::to_value(m.status()?).expect("serialises"),
        "promote" => m.promote()?,
        "configure" => m.configure()?,
        "probe" => m.probe()?,
        other => return Err(Fail::new(format!("no operation {other:?}"))),
    };
    Ok(v.to_string())
}

impl<H: Host> Mysql<'_, H> {
    fn run(
        &mut self,
        program: &str,
        args: &[String],
        env: &[(&str, String)],
        stdin: Option<&str>,
    ) -> R<Output> {
        self.h.run(program, args, env, stdin, self.req.deadline)
    }

    fn is_me(&self, m: Option<&Member>) -> bool {
        m.is_some_and(|m| m.member == self.req.me.member)
    }

    fn read_secret(&self, path: &str) -> R<String> {
        let p = std::fs::read_to_string(path).map_err(|e| Fail::new(format!("{path}: {e}")))?;
        let p = p.trim_end_matches(['\r', '\n']).to_owned();
        if p.is_empty() {
            return Err(Fail::new(format!("{path} is empty")));
        }
        Ok(p)
    }

    fn repl_password(&self) -> R<String> {
        let f = self.o.replication_password_file.as_deref().ok_or_else(|| {
            Fail::new(
                "replication.options.replicationPasswordFile: set it to a Secret mounted in the pod",
            )
        })?;
        self.read_secret(f)
    }

    fn admin_password(&self) -> R<Option<String>> {
        match self.o.admin_password_file.as_deref() {
            Some(f) => Ok(Some(self.read_secret(f)?)),
            None => Ok(None),
        }
    }

    fn write(&self, name: &str, text: &str, private: bool) -> R<()> {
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

    /// Removes all contents of the data directory while keeping the
    /// directory itself (its ownership and permissions are the image's).
    fn empty(&self) -> R<()> {
        let entries = std::fs::read_dir(&self.data)
            .map_err(|e| Fail::new(format!("{}: {e}", self.data.display())))?;
        for e in entries.flatten() {
            let path = e.path();
            let gone = if e.file_type().is_ok_and(|t| t.is_dir()) {
                std::fs::remove_dir_all(&path)
            } else {
                std::fs::remove_file(&path)
            };
            gone.map_err(|e| Fail::new(format!("{}: {e}", path.display())))?;
        }
        Ok(())
    }

    /// True if `datadir` holds an initialized MySQL 8.0+ data directory.
    fn has_database(&self) -> bool {
        self.data.join("mysql.ibd").exists()
    }

    /// True if a copy/initialization was interrupted mid-way (left InnoDB
    /// system tablespace or cloning marker without a complete data
    /// dictionary).
    fn cut_short(&self) -> bool {
        self.data.join(CLONING_MARKER).exists()
            || (self.data.join("ibdata1").exists() && !self.has_database())
            || (self.has_database() && !self.data.join("ibdata1").exists())
    }

    fn restored_as(&self) -> Option<String> {
        std::fs::read_to_string(self.data.join(RESTORE_ID))
            .ok()
            .map(|s| s.trim().to_owned())
    }

    fn seeded_for(&self) -> Option<String> {
        std::fs::read_to_string(self.data.join(SEEDED_MARKER))
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
    }

    fn clean_stale_runtime_files(&self, clear_spool: bool) {
        let _ = std::fs::remove_dir_all(self.data.join(CLONE_INIT_DIR));
        let _ = std::fs::remove_dir_all(self.data.join(CLONE_DATA_DIR));
        let _ = std::fs::remove_file(self.data.join(CLONING_MARKER));
        let _ = std::fs::remove_file(self.data.join(REPL_SOURCE_FINGERPRINT));
        let _ = std::fs::remove_file(self.data.join(REPL_USER_FINGERPRINT));
        let _ = std::fs::remove_file(self.data.join(RELAY_LOG_INDEX));
        if clear_spool {
            let _ = std::fs::remove_dir_all(spool_dir(&self.data));
        }
        if let Ok(entries) = std::fs::read_dir(&self.data) {
            for e in entries.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                let stale = name.ends_with(".pid")
                    || name.ends_with(".sock")
                    || name.ends_with(".sock.lock")
                    || name.starts_with(&format!("{RELAY_LOG_BASE}."));
                if stale {
                    let _ = std::fs::remove_file(e.path());
                }
            }
        }
    }

    fn stored_epoch(&self) -> u64 {
        std::fs::read_to_string(self.data.join(EPOCH_FILE))
            .ok()
            .and_then(|s| s.trim().parse().ok())
            .unwrap_or(0)
    }

    fn record_epoch(&self, epoch: u64) {
        if epoch > 0 && epoch >= self.stored_epoch() {
            let _ = self.write(EPOCH_FILE, &format!("{epoch}\n"), false);
        }
    }

    fn stored_cluster_id(&self) -> Option<String> {
        std::fs::read_to_string(self.data.join(CLUSTER_ID))
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
    }

    /// Offline GTID set from binary logs (or `legion-cloned.gtid` if
    /// freshly cloned and not yet started), unioned with relay logs when
    /// `include_relay` is true.
    fn offline_gtids(&self, include_relay: bool) -> R<GtidSet> {
        let mut set = match offline_binlog_gtids(&self.data, BINLOG_INDEX) {
            Ok(Some(s)) => s,
            Ok(None) => std::fs::read_to_string(self.data.join(CLONED_GTID))
                .ok()
                .and_then(|t| GtidSet::parse(&t).ok())
                .unwrap_or_default(),
            Err(e) => return Err(Fail::new(e)),
        };
        if include_relay {
            let relay = offline_relay_gtids(&self.data, RELAY_LOG_INDEX);
            set = set.union(&relay);
        }
        Ok(set)
    }

    /// Floor position read from files on disk while `mysqld` is stopped,
    /// attached to `retry` errors from `prepare`.
    fn offline_position(&self) -> Option<Position> {
        if !self.has_database() || self.cut_short() {
            return None;
        }
        let term = self.stored_epoch();
        let gtids = self.offline_gtids(true).ok()?;
        let offset = gtids.count();
        (term > 0 || offset > 0).then_some(Position { term, offset })
    }

    /// Ensures any finished or remaining binary logs are spooled and
    /// shipped by Legion before replacing the data directory (reclone).
    fn keep_unshipped(&self) -> R<()> {
        if !self.req.archive {
            return Ok(());
        }
        let spool = spool_dir(&self.data);
        std::fs::create_dir_all(&spool)
            .map_err(|e| Fail::new(format!("{}: {e}", spool.display())))?;
        let uuid = auto_cnf_uuid(&self.data).unwrap_or_default();
        let epoch = self.stored_epoch().max(self.req.epoch);
        archive_binlogs(&self.data, &spool, &uuid, epoch, true)
            .map_err(|e| Fail::code(spi::RETRY, e))?;
        let held = spooled(&spool);
        if held > 0 {
            return Err(Fail::code(
                spi::RETRY,
                format!(
                    "{held} archived binary logs in {} not shipped yet: they would go with the data directory",
                    spool.display()
                ),
            ));
        }
        Ok(())
    }

    /// Writes `legion-replication.cnf`, ensures `my.cnf` includes it, and
    /// writes the `0600` local client (and optional replication client)
    /// option files.
    fn configure_files(&self, as_replica: bool) -> R<()> {
        if self.req.archive {
            let spool = spool_dir(&self.data);
            std::fs::create_dir_all(&spool)
                .map_err(|e| Fail::new(format!("{}: {e}", spool.display())))?;
        }
        let text = conf(
            &self.o,
            &self.data,
            &self.req.me,
            as_replica,
            self.req.archive,
        );
        self.write(CONF, &text, false)?;

        let include_line = format!("!include {}/{CONF}", self.data.display());
        let main = self.data.join("my.cnf");
        let current = std::fs::read_to_string(&main).unwrap_or_default();
        if !current.lines().any(|l| l.trim() == include_line) {
            let mut c = current;
            if !c.is_empty() && !c.ends_with('\n') {
                c.push('\n');
            }
            c.push_str(&include_line);
            c.push('\n');
            self.write("my.cnf", &c, false)?;
        }

        let admin_pw = self.admin_password()?;
        self.write(
            CLIENT_CNF,
            &client_cnf(
                &self.o.admin_user,
                admin_pw.as_deref(),
                Some(&self.o.socket),
            ),
            true,
        )?;
        if as_replica {
            let repl_pw = self.repl_password()?;
            self.write(
                REPL_CNF,
                &client_cnf(&self.o.replication_user, Some(&repl_pw), None),
                true,
            )?;
        }
        Ok(())
    }

    /// Runs a SQL statement against the local `mysqld` over its Unix socket.
    fn mysql_local(&mut self, sql: &str) -> R<String> {
        let cnf = self.data.join(CLIENT_CNF);
        if !cnf.exists() {
            let admin_pw = self.admin_password()?;
            self.write(
                CLIENT_CNF,
                &client_cnf(
                    &self.o.admin_user,
                    admin_pw.as_deref(),
                    Some(&self.o.socket),
                ),
                true,
            )?;
        }
        let args = vec![
            format!("--defaults-file={}", cnf.display()),
            "--protocol=SOCKET".into(),
            "-N".into(),
            "-B".into(),
            "-e".into(),
            sql.into(),
        ];
        let out = self.run("mysql", &args, &[], None)?;
        if !out.ok {
            let code = if unreachable(&out.stderr) {
                spi::RETRY
            } else {
                "failed"
            };
            return Err(Fail::code(code, format!("mysql: {}", tail(&out.stderr))));
        }
        Ok(out.stdout.trim_end_matches(['\r', '\n']).to_owned())
    }

    /// Queries the named primary over TCP as the replication user to verify
    /// reachability and fetch its GTID executed/purged sets and cluster ID.
    fn identify_primary(&mut self, p: &Member) -> R<PrimaryIdentity> {
        let host = if p.address.is_empty() {
            p.dns.clone()
        } else {
            p.address.clone()
        };
        let repl_pw = self.repl_password()?;
        self.write(
            REPL_CNF,
            &client_cnf(&self.o.replication_user, Some(&repl_pw), None),
            true,
        )?;
        let cnf = self.data.join(REPL_CNF);
        let sql = "SELECT \
             @@global.server_uuid, \
             REPLACE(REPLACE(@@global.gtid_executed, '\\n', ''), '\\r', ''), \
             REPLACE(REPLACE(@@global.gtid_purged, '\\n', ''), '\\r', ''), \
             COALESCE((SELECT id FROM _legion.cluster LIMIT 1), ''), \
             COALESCE((SELECT MAX(epoch) FROM _legion.epoch), 0)";
        let args = vec![
            format!("--defaults-file={}", cnf.display()),
            "--protocol=TCP".into(),
            "-h".into(),
            host,
            "-P".into(),
            self.o.port.to_string(),
            "--connect-timeout=5".into(),
            "--get-server-public-key".into(),
            "-N".into(),
            "-B".into(),
            "-e".into(),
            sql.into(),
        ];
        let out = self.run("mysql", &args, &[], None)?;
        if !out.ok {
            let code = if unreachable(&out.stderr) {
                spi::RETRY
            } else {
                "failed"
            };
            return Err(Fail::code(
                code,
                format!("the primary {}: {}", p.member, tail(&out.stderr)),
            ));
        }
        let raw = out.stdout.trim_end_matches(['\r', '\n']);
        let f: Vec<&str> = raw.split('\t').collect();
        if f.len() != 5 || f[0].is_empty() {
            return Err(Fail::new(format!("identify primary said {raw:?}")));
        }
        let gtid_executed =
            GtidSet::parse(f[1]).map_err(|e| Fail::new(format!("primary gtid_executed: {e}")))?;
        let gtid_purged =
            GtidSet::parse(f[2]).map_err(|e| Fail::new(format!("primary gtid_purged: {e}")))?;
        let epoch: u64 = f[4].parse().unwrap_or(0);
        Ok(PrimaryIdentity {
            server_uuid: f[0].trim().to_ascii_lowercase(),
            gtid_executed,
            gtid_purged,
            cluster_id: f[3].trim().to_owned(),
            epoch,
        })
    }

    /// Waits for an ephemeral local `mysqld` listening on `socket` to
    /// answer `mysqladmin ping`.
    fn wait_ephemeral(&mut self, child: &mut Box<dyn Child>, client_cnf: &Path) -> R<()> {
        let ping_args = vec![
            format!("--defaults-file={}", client_cnf.display()),
            "--protocol=SOCKET".into(),
            "ping".into(),
            "--silent".into(),
        ];
        for _ in 0..120 {
            if let Some(ok) = child.try_exited()? {
                // Give the stderr reader thread a moment to flush the final error lines.
                std::thread::sleep(std::time::Duration::from_millis(50));
                let detail = tail(&child.stderr());
                let suffix = if detail.is_empty() {
                    String::new()
                } else {
                    format!(": {detail}")
                };
                return Err(Fail::new(format!(
                    "ephemeral mysqld exited before becoming ready (ok={ok}){suffix}"
                )));
            }
            let out = self.run("mysqladmin", &ping_args, &[], None)?;
            if out.ok {
                return Ok(());
            }
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
        let detail = tail(&child.stderr());
        let suffix = if detail.is_empty() {
            String::new()
        } else {
            format!(": {detail}")
        };
        Err(Fail::new(format!(
            "ephemeral mysqld did not become ready in time{suffix}"
        )))
    }

    /// Gracefully shuts down an ephemeral local `mysqld` and kills it if it
    /// lingers.
    fn stop_ephemeral(&mut self, child: &mut Box<dyn Child>, client_cnf: &Path) {
        let args = vec![
            format!("--defaults-file={}", client_cnf.display()),
            "--protocol=SOCKET".into(),
            "shutdown".into(),
        ];
        let _ = self.run("mysqladmin", &args, &[], None);
        for _ in 0..80 {
            if matches!(child.try_exited(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
        child.kill();
    }

    /// Provisions an empty replica data directory from the primary using
    /// MySQL's native `CLONE` plugin (`CLONE INSTANCE FROM ... DATA DIRECTORY`).
    fn clone_from_primary(&mut self, p: &Member, primary_id: &PrimaryIdentity) -> R<()> {
        let host = if p.address.is_empty() {
            p.dns.clone()
        } else {
            p.address.clone()
        };
        let repl_pw = self.repl_password()?;
        let init_dir = self.data.join(CLONE_INIT_DIR);
        let staging_dir = self.data.join(CLONE_DATA_DIR);
        let _ = std::fs::remove_dir_all(&init_dir);
        let _ = std::fs::remove_dir_all(&staging_dir);
        std::fs::create_dir_all(&init_dir)
            .map_err(|e| Fail::new(format!("{}: {e}", init_dir.display())))?;

        let result = (|| -> R<()> {
            // 1. Initialize a minimal ephemeral datadir to host the clone
            //    recipient process.
            let init_args = vec![
                "--no-defaults".to_owned(),
                "--initialize-insecure".into(),
                format!("--datadir={}", init_dir.display()),
                "--innodb-buffer-pool-size=32M".into(),
            ];
            let out = self.run("mysqld", &init_args, &[], None)?;
            if !out.ok {
                return Err(Fail::new(format!(
                    "initializing clone helper: {}",
                    tail(&out.stderr)
                )));
            }

            let sock = init_dir.join("clone.sock");
            let pid = init_dir.join("clone.pid");
            let helper_cnf = init_dir.join("client.cnf");
            std::fs::write(
                &helper_cnf,
                client_cnf("root", None, Some(&sock.display().to_string())),
            )
            .map_err(|e| Fail::new(format!("{}: {e}", helper_cnf.display())))?;

            // 2. Start ephemeral mysqld with mysql_clone.so loaded.
            let spawn_args = vec![
                "--no-defaults".to_owned(),
                format!("--datadir={}", init_dir.display()),
                format!("--socket={}", sock.display()),
                format!("--pid-file={}", pid.display()),
                "--skip-networking".into(),
                "--mysqlx=0".into(),
                "--skip-log-bin".into(),
                "--innodb-buffer-pool-size=32M".into(),
                "--plugin-load-add=mysql_clone.so".into(),
            ];
            let mut child = self.h.spawn("mysqld", &spawn_args, &[])?;

            let cloned = (|| -> R<()> {
                self.wait_ephemeral(&mut child, &helper_cnf)?;

                // 3. Execute CLONE INSTANCE into staging_dir (which must not
                //    exist yet; MySQL creates and populates it on the same
                //    filesystem as datadir for an instant move afterwards).
                let donor = donor_addr(&host, self.o.port);
                let clone_sql = format!(
                    "SET GLOBAL clone_valid_donor_list = {}; \
                     CLONE INSTANCE FROM {}@{}:{} IDENTIFIED BY {} DATA DIRECTORY = {};",
                    sql_literal(&donor),
                    sql_literal(&self.o.replication_user),
                    sql_literal(&host),
                    self.o.port,
                    sql_literal(&repl_pw),
                    sql_literal(&staging_dir.display().to_string()),
                );
                let mysql_args = vec![
                    format!("--defaults-file={}", helper_cnf.display()),
                    "--protocol=SOCKET".into(),
                    "-N".into(),
                    "-B".into(),
                    "-e".into(),
                    clone_sql,
                ];
                let poll_args = vec![
                    format!("--defaults-file={}", helper_cnf.display()),
                    "--protocol=SOCKET".into(),
                    "-N".into(),
                    "-B".into(),
                    "-e".into(),
                    "SELECT STAGE, STATE, COALESCE(ESTIMATE, 0), COALESCE(DATA, 0) \
                     FROM performance_schema.clone_progress \
                     WHERE STATE = 'In Progress' ORDER BY STAGE DESC LIMIT 1"
                        .into(),
                ];
                let out = self.h.run_with_progress(
                    "mysql",
                    &mysql_args,
                    &[],
                    None,
                    Some(("mysql", &poll_args)),
                    self.req.deadline,
                )?;
                if !out.ok {
                    let code = if unreachable(&out.stderr) {
                        spi::RETRY
                    } else {
                        "failed"
                    };
                    return Err(Fail::code(
                        code,
                        format!("CLONE INSTANCE from {}: {}", p.member, tail(&out.stderr)),
                    ));
                }
                Ok(())
            })();

            self.stop_ephemeral(&mut child, &helper_cnf);
            cloned
        })();

        let _ = std::fs::remove_dir_all(&init_dir);
        if let Err(e) = result {
            let _ = std::fs::remove_dir_all(&staging_dir);
            return Err(e);
        }

        // Remove the donor's auto.cnf if present so this replica generates
        // its own unique server_uuid when it starts.
        let _ = std::fs::remove_file(staging_dir.join("auto.cnf"));

        // Move cloned files from staging_dir into datadir (same filesystem).
        self.write(CLONING_MARKER, "", false)?;
        if staging_dir.exists() {
            let entries = std::fs::read_dir(&staging_dir)
                .map_err(|e| Fail::new(format!("{}: {e}", staging_dir.display())))?;
            for e in entries.flatten() {
                let src = e.path();
                let dst = self.data.join(e.file_name());
                std::fs::rename(&src, &dst)
                    .map_err(|err| Fail::new(format!("moving {}: {err}", src.display())))?;
            }
            let _ = std::fs::remove_dir_all(&staging_dir);
        }
        let _ = std::fs::remove_file(self.data.join(CLONING_MARKER));

        // Record donor's GTID set and cluster identity for offline checks
        // before this replica writes its first binary log.
        if !primary_id.gtid_executed.is_empty() {
            self.write(
                CLONED_GTID,
                &format!("{}\n", primary_id.gtid_executed),
                false,
            )?;
        }
        if !primary_id.cluster_id.is_empty() {
            self.write(CLUSTER_ID, &format!("{}\n", primary_id.cluster_id), false)?;
        }
        self.record_epoch(primary_id.epoch.max(self.req.epoch));
        Ok(())
    }

    /// Replays archived binary logs from `r.log` (and the member's own
    /// spool) up to `r.to` (UTC) on a restored backup using an ephemeral
    /// local `mysqld` and `mysqlbinlog`. Runs at most once per `r.id`.
    fn run_restore(&mut self, r: &spi::Restore) -> R<bool> {
        plain("restore.log", &r.log)?;
        if let Some(to) = &r.to {
            plain("restore.to", to)?;
        }
        if self.restored_as().as_deref() == Some(r.id.as_str()) {
            return Ok(false);
        }
        if !self.has_database() {
            return Err(Fail::new(format!(
                "restore: {} holds no database: the backup restored is not of this data directory",
                self.data.display()
            )));
        }

        // Collect archived binlog files from both the fetched restore log
        // directory and this Volume's own spool, deduplicated by filename
        // and ordered chronologically (by `<epoch>-<uuid>-<seq>` name).
        let mut by_name: BTreeMap<String, PathBuf> = BTreeMap::new();
        for dir in [PathBuf::from(&r.log), spool_dir(&self.data)] {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for e in entries.flatten() {
                if !e.file_type().is_ok_and(|t| t.is_file()) {
                    continue;
                }
                let name = e.file_name().to_string_lossy().into_owned();
                if name.starts_with('.') || name.ends_with(".part") {
                    continue;
                }
                by_name.entry(name).or_insert_with(|| e.path());
            }
        }
        let log_files: Vec<PathBuf> = by_name.into_values().collect();

        // A restored backup gets a fresh server_uuid (a history of its own)
        // and starts as a primary even if the backup came from a replica.
        let _ = std::fs::remove_file(self.data.join("auto.cnf"));
        let _ = std::fs::remove_file(self.data.join(REPLICA_SIGNAL));
        self.clean_stale_runtime_files(false);
        self.configure_files(false)?;

        let sock = self.data.join(".legion_restore.sock");
        let pid = self.data.join(".legion_restore.pid");
        let restore_cnf = self.data.join(".legion_restore_client.cnf");
        let admin_pw = self.admin_password()?;
        self.write(
            ".legion_restore_client.cnf",
            &client_cnf(
                &self.o.admin_user,
                admin_pw.as_deref(),
                Some(&sock.display().to_string()),
            ),
            true,
        )?;

        let spawn_args = vec![
            format!("--defaults-file={}", self.data.join("my.cnf").display()),
            "--skip-networking".into(),
            "--mysqlx=0".into(),
            format!("--socket={}", sock.display()),
            format!("--pid-file={}", pid.display()),
            "--read-only=OFF".into(),
            "--super-read-only=OFF".into(),
            "--skip-replica-start=ON".into(),
            "--event-scheduler=OFF".into(),
        ];
        let mut child = self.h.spawn("mysqld", &spawn_args, &[])?;

        let replayed = (|| -> R<()> {
            self.wait_ephemeral(&mut child, &restore_cnf)?;

            // Clear any replica metadata copied from the backed-up member.
            let reset_args = vec![
                format!("--defaults-file={}", restore_cnf.display()),
                "--protocol=SOCKET".into(),
                "-e".into(),
                "STOP REPLICA; RESET REPLICA ALL;".into(),
            ];
            let _ = self.run("mysql", &reset_args, &[], None)?;

            // Replay archived binlogs up to `r.to` in UTC. GTID mode
            // automatically skips transactions already in the backup.
            if !log_files.is_empty() {
                eprintln!(
                    "{}mysqlbinlog: replaying {} archived binary log files",
                    spi::PROGRESS,
                    log_files.len()
                );
                let mut mbl_args = vec!["--no-defaults".to_owned()];
                if let Some(to) = &r.to {
                    mbl_args.push(format!("--stop-datetime={}", mysql_time(to)));
                }
                for f in &log_files {
                    mbl_args.push(f.display().to_string());
                }
                let mysql_args = vec![
                    format!("--defaults-file={}", restore_cnf.display()),
                    "--protocol=SOCKET".into(),
                    "--init-command=SET SESSION time_zone = '+00:00'".into(),
                ];
                let tz = [("TZ", "UTC".to_owned())];
                let out = self.h.run_pipe(
                    ("mysqlbinlog", &mbl_args, &tz),
                    ("mysql", &mysql_args, &[]),
                    self.req.deadline,
                )?;
                if !out.ok {
                    return Err(Fail::new(format!(
                        "replaying binary logs: {}",
                        tail(&out.stderr)
                    )));
                }
            }

            // Ensure replication credentials and epoch are ready for the
            // restored Service's own replicas.
            let repl_pw = self.repl_password()?;
            let mut setup_sql = replication_user_sql(&self.o.replication_user, &repl_pw);
            setup_sql.push_str(&format!(
                "CREATE DATABASE IF NOT EXISTS _legion;\n\
                 CREATE TABLE IF NOT EXISTS _legion.cluster (id VARCHAR(64) PRIMARY KEY) ENGINE=InnoDB;\n\
                 CREATE TABLE IF NOT EXISTS _legion.epoch (epoch BIGINT UNSIGNED PRIMARY KEY, at TIMESTAMP DEFAULT CURRENT_TIMESTAMP) ENGINE=InnoDB;\n\
                 INSERT IGNORE INTO _legion.epoch (epoch) VALUES ({});\n\
                 GRANT SELECT ON _legion.* TO {}@'%';\n\
                 FLUSH PRIVILEGES;\n",
                self.req.epoch,
                sql_literal(&self.o.replication_user),
            ));
            let setup_args = vec![
                format!("--defaults-file={}", restore_cnf.display()),
                "--protocol=SOCKET".into(),
                "-e".into(),
                setup_sql,
            ];
            let out = self.run("mysql", &setup_args, &[], None)?;
            if !out.ok {
                return Err(Fail::new(format!(
                    "finalizing restored database: {}",
                    tail(&out.stderr)
                )));
            }
            Ok(())
        })();

        self.stop_ephemeral(&mut child, &restore_cnf);
        let _ = std::fs::remove_file(&restore_cnf);
        let _ = std::fs::remove_file(&sock);
        let _ = std::fs::remove_file(&pid);

        replayed?;
        self.write(RESTORE_ID, &format!("{}\n", r.id), false)?;
        self.record_epoch(self.req.epoch);
        Ok(true)
    }

    /// Finalizes a replica data directory seeded from a crash-consistent ZFS
    /// snapshot of a healthy donor: removes `auto.cnf` so this member generates
    /// a fresh `server_uuid`, clears stale runtime/relay files, runs ephemeral
    /// `mysqld` for InnoDB recovery + `RESET REPLICA ALL`, records recovered
    /// `gtid_executed`, and stamps `SEEDED_MARKER` for this member.
    fn finalize_seeded_replica(&mut self, primary_id: &PrimaryIdentity) -> R<GtidSet> {
        let _ = std::fs::remove_file(self.data.join("auto.cnf"));
        let _ = std::fs::remove_file(self.data.join(REPLICA_SIGNAL));
        let _ = std::fs::remove_file(self.data.join(CLONED_GTID));
        let _ = std::fs::remove_file(self.data.join(RESTORE_ID));
        self.clean_stale_runtime_files(true);
        self.configure_files(true)?;

        let sock = self.data.join(".legion_seed.sock");
        let pid = self.data.join(".legion_seed.pid");
        let seed_cnf = self.data.join(".legion_seed_client.cnf");
        let admin_pw = self.admin_password()?;
        self.write(
            ".legion_seed_client.cnf",
            &client_cnf(
                &self.o.admin_user,
                admin_pw.as_deref(),
                Some(&sock.display().to_string()),
            ),
            true,
        )?;

        let spawn_args = vec![
            format!("--defaults-file={}", self.data.join("my.cnf").display()),
            "--skip-networking".into(),
            "--mysqlx=0".into(),
            format!("--socket={}", sock.display()),
            format!("--pid-file={}", pid.display()),
            "--read-only=OFF".into(),
            "--super-read-only=OFF".into(),
            "--skip-replica-start=ON".into(),
            "--relay-log-recovery=ON".into(),
            "--event-scheduler=OFF".into(),
        ];
        let mut child = self.h.spawn("mysqld", &spawn_args, &[])?;

        let recovered = (|| -> R<GtidSet> {
            self.wait_ephemeral(&mut child, &seed_cnf)?;
            let reset_args = vec![
                format!("--defaults-file={}", seed_cnf.display()),
                "--protocol=SOCKET".into(),
                "-e".into(),
                "STOP REPLICA; RESET REPLICA ALL;".into(),
            ];
            let _ = self.run("mysql", &reset_args, &[], None)?;

            let gtid_args = vec![
                format!("--defaults-file={}", seed_cnf.display()),
                "--protocol=SOCKET".into(),
                "-N".into(),
                "-B".into(),
                "-e".into(),
                "SELECT REPLACE(REPLACE(@@global.gtid_executed, '\n', ''), '\r', '')".into(),
            ];
            let out = self.run("mysql", &gtid_args, &[], None)?;
            if !out.ok {
                return Err(Fail::new(format!(
                    "reading recovered gtid_executed after snapshot seed: {}",
                    tail(&out.stderr)
                )));
            }
            GtidSet::parse(out.stdout.trim())
                .map_err(|e| Fail::new(format!("recovered gtid_executed: {e}")))
        })();

        self.stop_ephemeral(&mut child, &seed_cnf);
        let _ = std::fs::remove_file(&seed_cnf);
        let _ = std::fs::remove_file(&sock);
        let _ = std::fs::remove_file(&pid);

        let gtids = recovered?;
        if !gtids.is_empty() {
            self.write(CLONED_GTID, &format!("{gtids}\n"), false)?;
        }
        if !primary_id.cluster_id.is_empty() {
            self.write(CLUSTER_ID, &format!("{}\n", primary_id.cluster_id), false)?;
        }
        self.record_epoch(primary_id.epoch.max(self.req.epoch));
        self.write(SEEDED_MARKER, &format!("{}\n", self.req.me.member), false)?;
        Ok(gtids)
    }

    fn prepare(&mut self) -> R<Value> {
        let prepared = match self.req.role {
            Some(Role::Primary) => self.prepare_primary(),
            Some(Role::Replica) => self.prepare_replica(),
            _ => Err(Fail::new("prepare needs a role")),
        };
        prepared.map_err(|mut f| {
            if f.code == spi::RETRY {
                f.position = self.offline_position();
            }
            f
        })
    }

    fn prepare_primary(&mut self) -> R<Value> {
        let mut action = "none";
        if let Some(r) = self.req.restore.clone()
            && self.run_restore(&r)?
        {
            action = "restored";
        }
        if !self.has_database() {
            let empty = std::fs::read_dir(&self.data).map_or(true, |mut d| d.next().is_none());
            if !empty {
                return Err(Fail::code(
                    spi::DIVERGED,
                    format!("{} holds files but no database", self.data.display()),
                ));
            }
            let repl_pw = self.repl_password()?;
            let admin_pw = self.admin_password()?;
            // Write the init SQL privately and remove it immediately after
            // initialization completes so plaintext credentials never linger.
            let init_file = self.data.join(".legion-init.sql");
            let sql = init_sql(&self.o, &repl_pw, admin_pw.as_deref(), self.req.epoch);
            self.write(".legion-init.sql", &sql, true)?;

            let mut args = vec![
                "--no-defaults".to_owned(),
                format!("--datadir={}", self.data.display()),
                "--initialize-insecure".into(),
                format!("--init-file={}", init_file.display()),
            ];
            args.extend(self.o.init_args.iter().cloned());
            let out = self.run("mysqld", &args, &[], None);
            let _ = std::fs::remove_file(&init_file);
            let out = out?;
            if !out.ok {
                return Err(Fail::new(format!(
                    "mysqld --initialize: {}",
                    tail(&out.stderr)
                )));
            }
            self.record_epoch(self.req.epoch);
            let _ = self.write(
                REPL_USER_FINGERPRINT,
                &fingerprint(&[&self.o.replication_user, &repl_pw]),
                false,
            );
            action = "initialized";
        }
        // A replica named primary while stopped keeps its replica signal so
        // it starts read-only (skip-replica-start + super-read-only); Legion
        // then calls `promote`, which drains its relay log and writes the
        // new epoch.
        let start_as_replica = self.data.join(REPLICA_SIGNAL).exists();
        self.configure_files(start_as_replica)?;
        Ok(json!({ "action": action }))
    }

    fn prepare_replica(&mut self) -> R<Value> {
        let Some(p) = self.req.topology.primary.clone() else {
            return Err(Fail::code(spi::RETRY, "no primary named yet"));
        };
        if self.is_me(Some(&p)) {
            return Err(Fail::new("this member is the named primary, not a replica"));
        }
        let _ = self.repl_password()?;
        if self.req.reclone {
            self.keep_unshipped()?;
            self.empty()?;
        }

        // Clean up leftover clone staging directories from an interrupted
        // initial clone if no database files exist yet.
        if !self.has_database() && !self.data.join("ibdata1").exists() {
            let _ = std::fs::remove_dir_all(self.data.join(CLONE_INIT_DIR));
            let _ = std::fs::remove_dir_all(self.data.join(CLONE_DATA_DIR));
            let _ = std::fs::remove_file(self.data.join(CLONING_MARKER));
            let _ = std::fs::remove_file(self.data.join(REPL_CNF));
        }

        let action = if !self.has_database() {
            if self.cut_short() {
                return Err(Fail::code(
                    spi::DIVERGED,
                    format!(
                        "{} holds a database cut short: its copy did not finish",
                        self.data.display()
                    ),
                ));
            }
            let empty = std::fs::read_dir(&self.data).map_or(true, |mut d| d.next().is_none());
            if !empty {
                return Err(Fail::code(
                    spi::DIVERGED,
                    format!("{} holds files but no database", self.data.display()),
                ));
            }
            let primary_id = self.identify_primary(&p)?;
            self.clone_from_primary(&p, &primary_id)?;
            "cloned"
        } else {
            if self.cut_short() {
                return Err(Fail::code(
                    spi::DIVERGED,
                    format!(
                        "{} holds a database cut short: its copy did not finish",
                        self.data.display()
                    ),
                ));
            }
            let primary_id = self.identify_primary(&p)?;
            let needs_seed_fixup = self.req.seeded
                && self.seeded_for().as_deref() != Some(self.req.me.member.as_str());
            let seeded_gtids = if needs_seed_fixup {
                Some(self.finalize_seeded_replica(&primary_id)?)
            } else {
                None
            };
            if let Some(local_cluster) = self.stored_cluster_id()
                && !primary_id.cluster_id.is_empty()
                && local_cluster != primary_id.cluster_id
            {
                return Err(Fail::code(
                    spi::DIVERGED,
                    format!(
                        "this data is of cluster {local_cluster}, the primary's of {}",
                        primary_id.cluster_id
                    ),
                ));
            }
            let local_gtids = match seeded_gtids {
                Some(s) => s,
                None => self.offline_gtids(false)?,
            };
            let errant = local_gtids.subtract(&primary_id.gtid_executed);
            if !errant.is_empty() {
                return Err(Fail::code(
                    spi::DIVERGED,
                    format!(
                        "this member has errant GTIDs not on primary {}: {errant}",
                        p.member
                    ),
                ));
            }
            let missing_purged = primary_id.gtid_purged.subtract(&local_gtids);
            if !missing_purged.is_empty() {
                return Err(Fail::code(
                    spi::DIVERGED,
                    format!(
                        "primary {} already purged GTIDs needed by this replica: {missing_purged}",
                        p.member
                    ),
                ));
            }
            if !primary_id.cluster_id.is_empty() && self.stored_cluster_id().is_none() {
                let _ = self.write(CLUSTER_ID, &format!("{}\n", primary_id.cluster_id), false);
            }
            if needs_seed_fixup { "seeded" } else { "none" }
        };

        self.write(REPLICA_SIGNAL, "", false)?;
        self.configure_files(true)?;
        Ok(json!({ "action": action }))
    }

    fn status(&mut self) -> R<Status> {
        let line = self.mysql_local(STATUS_SQL)?;
        let parsed = parse_status(&line, &self.req.topology.members)?;
        let mut s = parsed.status;
        if self.req.archive {
            let spool = spool_dir(&self.data);
            let epoch = parsed.term.max(self.req.epoch);
            let _ = archive_binlogs(&self.data, &spool, &parsed.server_uuid, epoch, false);
            s.spool = Some(spool_of(&self.data));
        }
        Ok(s)
    }

    fn is_read_only(&mut self) -> R<bool> {
        let out = self.mysql_local("SELECT @@global.read_only, @@global.super_read_only")?;
        let mut parts = out.split('\t');
        let ro = parts.next().unwrap_or("0");
        let sro = parts.next().unwrap_or("0");
        Ok(ro == "1"
            || ro.eq_ignore_ascii_case("ON")
            || sro == "1"
            || sro.eq_ignore_ascii_case("ON"))
    }

    fn promote(&mut self) -> R<Value> {
        if !self.is_me(self.req.topology.primary.as_ref()) {
            return Err(Fail::new("promote: the topology names another primary"));
        }
        if self.is_read_only()? {
            // Stop the receiver thread first, then wait for the SQL applier
            // to apply every GTID already received into the relay log so
            // zero semi-sync acknowledged transactions are lost.
            self.mysql_local("STOP REPLICA IO_THREAD")?;
            let received = self.mysql_local(
                "SELECT COALESCE(REPLACE(REPLACE(RECEIVED_TRANSACTION_SET, '\\n', ''), '\\r', ''), '') \
                 FROM performance_schema.replication_connection_status WHERE CHANNEL_NAME = ''",
            )?;
            let received = received.trim();
            if !received.is_empty() {
                let waited = self.mysql_local(&format!(
                    "SELECT WAIT_FOR_EXECUTED_GTID_SET({}, 45)",
                    sql_literal(received)
                ))?;
                if waited.trim() != "0" {
                    return Err(Fail::code(
                        spi::RETRY,
                        "relay log did not finish applying within 45 s",
                    ));
                }
            }
            self.mysql_local("STOP REPLICA; RESET REPLICA ALL;")?;
            self.set_semi_sync_replica(false)?;
            self.mysql_local("SET GLOBAL super_read_only = OFF; SET GLOBAL read_only = OFF;")?;
        }
        let _ = std::fs::remove_file(self.data.join(REPLICA_SIGNAL));
        self.ensure_epoch()?;
        self.configure_files(false)?;
        self.configure_primary()?;
        let s = self.status()?;
        Ok(json!({ "position": s.position }))
    }

    fn configure(&mut self) -> R<Value> {
        let is_replica = self.is_read_only()?;
        let primary = self.req.topology.primary.clone();
        if self.is_me(primary.as_ref()) {
            if is_replica {
                return Err(Fail::new(
                    "named primary but not promoted: promote it first",
                ));
            }
            self.configure_files(false)?;
            self.configure_primary()?;
        } else if !is_replica {
            return Err(Fail::code(
                spi::RESTART,
                "this member runs as a primary; it must start again as a replica",
            ));
        } else if let Some(p) = primary {
            self.configure_files(true)?;
            self.configure_replica(&p)?;
        }
        Ok(json!({}))
    }

    /// Ensures `_legion.epoch` holds at least `self.req.epoch` without
    /// emitting DDL or duplicate GTIDs when already recorded.
    fn ensure_epoch(&mut self) -> R<()> {
        let current: u64 = self
            .mysql_local("SELECT COALESCE((SELECT MAX(epoch) FROM _legion.epoch), 0)")?
            .trim()
            .parse()
            .unwrap_or(0);
        if current < self.req.epoch {
            self.mysql_local(&format!(
                "INSERT IGNORE INTO _legion.epoch (epoch) VALUES ({})",
                self.req.epoch
            ))?;
        }
        self.record_epoch(self.req.epoch.max(current));
        Ok(())
    }

    fn global_var(&mut self, name: &str) -> R<Option<String>> {
        let v = self.mysql_local(&format!(
            "SELECT COALESCE((SELECT VARIABLE_VALUE FROM performance_schema.global_variables WHERE VARIABLE_NAME = {}), '')",
            sql_literal(name)
        ))?;
        Ok((!v.is_empty()).then_some(v))
    }

    fn set_semi_sync_replica(&mut self, on: bool) -> R<bool> {
        let Some(cur) = self.global_var("rpl_semi_sync_replica_enabled")? else {
            return Ok(false);
        };
        let want = if on { "ON" } else { "OFF" };
        if !cur.eq_ignore_ascii_case(want) {
            self.mysql_local(&format!(
                "SET GLOBAL rpl_semi_sync_replica_enabled = {want}"
            ))?;
            return Ok(true);
        }
        Ok(false)
    }

    /// Configures a running primary: replication credentials (if rotated),
    /// epoch record, binary log retention, semi-synchronous source quorum,
    /// and periodic binlog rotation event when archiving.
    fn configure_primary(&mut self) -> R<()> {
        let repl_pw = self.repl_password()?;
        let fp = fingerprint(&[&self.o.replication_user, &repl_pw]);
        let have_fp =
            std::fs::read_to_string(self.data.join(REPL_USER_FINGERPRINT)).unwrap_or_default();
        if have_fp != fp {
            let mut sql = replication_user_sql(&self.o.replication_user, &repl_pw);
            sql.push_str(&format!(
                "GRANT SELECT ON _legion.* TO {}@'%'; FLUSH PRIVILEGES;",
                sql_literal(&self.o.replication_user),
            ));
            self.mysql_local(&sql)?;
            let _ = self.write(REPL_USER_FINGERPRINT, &fp, false);
        }

        self.ensure_epoch()?;
        self.mysql_local(&format!(
            "SET GLOBAL binlog_expire_logs_seconds = {}",
            self.o.binlog_expire_seconds
        ))?;
        self.set_semi_sync_replica(false)?;

        // Semi-synchronous replication quorum (`AFTER_SYNC`).
        let want_count = self
            .req
            .topology
            .synchronous
            .as_ref()
            .filter(|s| s.count > 0 && !s.members.is_empty())
            .map(|s| s.count);
        let cur_source = self.global_var("rpl_semi_sync_source_enabled")?;
        match (want_count, cur_source.as_deref()) {
            (Some(_), None) => {
                return Err(Fail::new(
                    "synchronous replication requested, but rpl_semi_sync_source plugin is not loaded",
                ));
            }
            (Some(count), Some(_)) => {
                self.mysql_local(&format!(
                    "SET GLOBAL rpl_semi_sync_source_wait_point = AFTER_SYNC; \
                     SET GLOBAL rpl_semi_sync_source_timeout = {}; \
                     SET GLOBAL rpl_semi_sync_source_wait_for_replica_count = {count}; \
                     SET GLOBAL rpl_semi_sync_source_enabled = ON;",
                    self.o.semi_sync_timeout_ms,
                ))?;
            }
            (None, Some(v)) if !v.eq_ignore_ascii_case("OFF") => {
                self.mysql_local("SET GLOBAL rpl_semi_sync_source_enabled = OFF")?;
            }
            (None, _) => {}
        }

        // Archive rotation event: rotates binary log once a minute when
        // active so quiet databases still ship to the BackupTarget.
        if self.req.archive {
            self.mysql_local("SET GLOBAL event_scheduler = ON")?;
            let has_event = self.mysql_local(
                "SELECT COUNT(*) FROM information_schema.events \
                 WHERE event_schema = '_legion' AND event_name = 'rotate_binlog'",
            )?;
            if has_event.trim() == "0" {
                self.mysql_local(
                    "CREATE EVENT IF NOT EXISTS _legion.rotate_binlog \
                     ON SCHEDULE EVERY 60 SECOND DO FLUSH BINARY LOGS",
                )?;
            }
        }
        Ok(())
    }

    /// Configures a running replica to follow `p` via GTID auto-position
    /// and semi-synchronous replication without disrupting an already
    /// matching, running channel.
    fn configure_replica(&mut self, p: &Member) -> R<()> {
        let host = if p.address.is_empty() {
            p.dns.clone()
        } else {
            p.address.clone()
        };
        let repl_pw = self.repl_password()?;
        let port_s = self.o.port.to_string();
        let fp = fingerprint(&[&host, &port_s, &self.o.replication_user, &repl_pw]);
        let have_fp =
            std::fs::read_to_string(self.data.join(REPL_SOURCE_FINGERPRINT)).unwrap_or_default();

        // Ensure semi-sync source is OFF on replicas, and replica side ON.
        if let Some(src) = self.global_var("rpl_semi_sync_source_enabled")?
            && !src.eq_ignore_ascii_case("OFF")
        {
            self.mysql_local("SET GLOBAL rpl_semi_sync_source_enabled = OFF")?;
        }
        let toggled_semi = self.set_semi_sync_replica(true)?;

        let cur = self.mysql_local(
            "SELECT \
             COALESCE((SELECT HOST FROM performance_schema.replication_connection_configuration WHERE CHANNEL_NAME = ''), ''), \
             COALESCE((SELECT PORT FROM performance_schema.replication_connection_configuration WHERE CHANNEL_NAME = ''), 0), \
             COALESCE((SELECT USER FROM performance_schema.replication_connection_configuration WHERE CHANNEL_NAME = ''), ''), \
             COALESCE((SELECT AUTO_POSITION FROM performance_schema.replication_connection_configuration WHERE CHANNEL_NAME = ''), 0), \
             COALESCE((SELECT SERVICE_STATE FROM performance_schema.replication_connection_status WHERE CHANNEL_NAME = ''), ''), \
             COALESCE((SELECT SERVICE_STATE FROM performance_schema.replication_applier_status WHERE CHANNEL_NAME = ''), ''), \
             COALESCE((SELECT VARIABLE_VALUE FROM performance_schema.global_status WHERE VARIABLE_NAME = 'Rpl_semi_sync_replica_status'), '')",
        )?;
        let f: Vec<&str> = cur.split('\t').collect();
        let same_target = f.len() == 7
            && f[0] == host
            && f[1] == port_s
            && f[2] == self.o.replication_user
            && f[3] == "1"
            && have_fp == fp;
        let running =
            f.len() == 7 && f[4].eq_ignore_ascii_case("ON") && f[5].eq_ignore_ascii_case("ON");
        let semi_active = f.len() == 7 && f[6].eq_ignore_ascii_case("ON");
        let want_sync = self
            .req
            .topology
            .synchronous
            .as_ref()
            .is_some_and(|s| s.count > 0 && !s.members.is_empty());

        if same_target && running && !toggled_semi && (!want_sync || semi_active) {
            return Ok(());
        }
        if same_target && (toggled_semi || (running && want_sync && !semi_active)) {
            // Turning semi-sync replica ON, or activating it once the
            // primary enables rpl_semi_sync_source, requires bouncing the IO
            // receiver thread so it re-handshakes semi-sync with the source.
            self.mysql_local("STOP REPLICA IO_THREAD; START REPLICA;")?;
            return Ok(());
        }
        if same_target {
            self.mysql_local("START REPLICA")?;
            return Ok(());
        }

        let sql = format!(
            "STOP REPLICA; \
             CHANGE REPLICATION SOURCE TO \
             SOURCE_HOST = {}, \
             SOURCE_PORT = {}, \
             SOURCE_USER = {}, \
             SOURCE_PASSWORD = {}, \
             SOURCE_AUTO_POSITION = 1, \
             SOURCE_CONNECT_RETRY = 5, \
             SOURCE_RETRY_COUNT = 0, \
             GET_SOURCE_PUBLIC_KEY = 1; \
             START REPLICA;",
            sql_literal(&host),
            self.o.port,
            sql_literal(&self.o.replication_user),
            sql_literal(&repl_pw),
        );
        self.mysql_local(&sql)?;
        let _ = self.write(REPL_SOURCE_FINGERPRINT, &fp, false);
        Ok(())
    }

    /// Conformance check marker in `_legion.probe`: written on the primary
    /// as any committed transaction (so semi-sync `AFTER_SYNC` replicas
    /// confirm it), read on any member.
    fn probe(&mut self) -> R<Value> {
        let Some(p) = self.req.probe.clone() else {
            return Err(Fail::new("probe: say what to write or read"));
        };
        let key = p.key();
        if key.is_empty()
            || key.len() > 64
            || !key
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return Err(Fail::new(format!("probe: bad key {key:?}")));
        }
        let has_table = self.mysql_local(
            "SELECT COUNT(*) FROM information_schema.tables \
             WHERE table_schema = '_legion' AND table_name = 'probe'",
        )? != "0";
        let found = match &p {
            spi::Probe::Write(k) => {
                if !has_table {
                    self.mysql_local(
                        "CREATE DATABASE IF NOT EXISTS _legion; \
                         CREATE TABLE IF NOT EXISTS _legion.probe \
                         (k VARCHAR(64) PRIMARY KEY, at TIMESTAMP DEFAULT CURRENT_TIMESTAMP) ENGINE=InnoDB;",
                    )?;
                }
                self.mysql_local(&format!(
                    "INSERT IGNORE INTO _legion.probe (k) VALUES ({})",
                    sql_literal(k)
                ))?;
                true
            }
            spi::Probe::Read(k) => {
                has_table
                    && self.mysql_local(&format!(
                        "SELECT COUNT(*) FROM _legion.probe WHERE k = {}",
                        sql_literal(k)
                    ))? != "0"
            }
        };
        Ok(json!({ "found": found }))
    }
}

#[cfg(test)]
mod tests;
