//! The SPI v1 operations over a [`Host`] that drives MariaDB's own tools
//! (`mariadbd`, `mariadb`, `mariadb-admin`, `mariadb-install-db`,
//! `mariadb-dump`, `mariadb-binlog`): the real one ([`System`]) or a test's.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};

use legion_api::replication::spi::{
    self, Capabilities, Describe, Lag, Member, Position, Probe, Probed, Request, Role, Status,
};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::gtid::{GtidState, index_files, offline_log_gtids, parse_gtid};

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
/// MariaDB GTID position captured right after initial dump seeding, before
/// this replica has written any binary log of its own.
pub const CLONED_GTID: &str = "legion-cloned.gtid";
/// Cluster identity UUID recorded in the data directory.
pub const CLUSTER_ID: &str = "legion-cluster.id";
/// Last known replication epoch on disk, used to report an offline floor
/// position when `prepare` waits with `mariadbd` stopped.
pub const EPOCH_FILE: &str = "legion-epoch";
/// Completed point-in-time restore identifier (`restore.id`).
pub const RESTORE_ID: &str = "legion_restore.id";
/// Member name whose ZFS snapshot seed has been finalized.
pub const SEEDED_MARKER: &str = "legion-seeded";
/// Fingerprint of the last replication user/password applied on primary.
const REPL_USER_FINGERPRINT: &str = "legion-repl-user.fp";
/// Fingerprint of the last replication source/credentials applied on replica.
const REPL_SOURCE_FINGERPRINT: &str = "legion-repl-source.fp";
/// Binary log and relay log base names inside the data directory.
pub const BINLOG_BASE: &str = "legion-bin";
pub const BINLOG_INDEX: &str = "legion-bin.index";
pub const RELAY_LOG_BASE: &str = "legion-relay-bin";
pub const RELAY_LOG_INDEX: &str = "legion-relay-bin.index";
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

    pub fn code(code: &'static str, message: impl Into<String>) -> Self {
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

/// A spawned background child process (ephemeral `mariadbd` used during
/// initial bootstrap, replica dump seeding, or point-in-time replay).
pub trait Child {
    fn try_exited(&mut self) -> R<Option<bool>>;
    fn kill(&mut self);
    fn stderr(&self) -> String {
        String::new()
    }
}

/// Runs MariaDB's tools.
pub trait Host {
    fn run(
        &mut self,
        program: &str,
        args: &[String],
        env: &[(&str, String)],
        stdin: Option<&str>,
        deadline: i64,
    ) -> R<Output>;

    fn spawn(
        &mut self,
        program: &str,
        args: &[String],
        env: &[(&str, String)],
    ) -> R<Box<dyn Child>>;

    fn run_pipe(
        &mut self,
        left: (&str, &[String], &[(&str, String)]),
        right: (&str, &[String], &[(&str, String)]),
        deadline: i64,
    ) -> R<Output>;

    /// Pipes `left`'s stdout into `right`'s stdin while filtering out MariaDB
    /// binlog GTID transactions already covered by `skip_gtids`.
    fn run_pipe_filtered(
        &mut self,
        left: (&str, &[String], &[(&str, String)]),
        right: (&str, &[String], &[(&str, String)]),
        skip_gtids: &GtidState,
        deadline: i64,
    ) -> R<Output> {
        let _ = skip_gtids;
        self.run_pipe(left, right, deadline)
    }

    fn env(&self, key: &str) -> Option<String>;
}

/// Resolves a MariaDB tool name (trying both modern `mariadb*` and legacy
/// `mysql*` names) against `PATH` and standard non-`PATH` locations
/// (`/usr/local/libexec`, `/usr/sbin`, `/usr/local/sbin`, `/usr/libexec`).
pub fn resolve_program(program: &str) -> PathBuf {
    let candidates: &[&str] = match program {
        "mariadbd" => &["mariadbd", "mysqld"],
        "mariadb" => &["mariadb", "mysql"],
        "mariadb-admin" => &["mariadb-admin", "mysqladmin"],
        "mariadb-install-db" => &["mariadb-install-db", "mysql_install_db"],
        "mariadb-dump" => &["mariadb-dump", "mysqldump"],
        "mariadb-binlog" => &["mariadb-binlog", "mysqlbinlog"],
        other => return PathBuf::from(other),
    };
    let extras: &[&Path] = &[
        Path::new("/usr/local/libexec"),
        Path::new("/usr/local/bin"),
        Path::new("/usr/sbin"),
        Path::new("/usr/local/sbin"),
        Path::new("/usr/libexec"),
    ];
    resolve_program_in(candidates, std::env::var_os("PATH").as_deref(), extras)
}

pub fn resolve_program_in(
    candidates: &[&str],
    path_env: Option<&std::ffi::OsStr>,
    extras: &[&Path],
) -> PathBuf {
    for &prog in candidates {
        if prog.contains('/') || prog.contains('\\') {
            return PathBuf::from(prog);
        }
        if let Some(paths) = path_env {
            for dir in std::env::split_paths(paths) {
                let c = dir.join(prog);
                if c.is_file() {
                    return c;
                }
            }
        }
        for &dir in extras {
            let c = dir.join(prog);
            if c.is_file() {
                return c;
            }
        }
    }
    PathBuf::from(candidates[0])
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
            Err(e) => Err(Fail::new(format!("waiting for mariadbd: {e}"))),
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
        run_system(program, args, env, stdin, deadline)
    }

    fn spawn(
        &mut self,
        program: &str,
        args: &[String],
        env: &[(&str, String)],
    ) -> R<Box<dyn Child>> {
        let resolved = resolve_program(program);
        let mut cmd = std::process::Command::new(&resolved);
        cmd.args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped());
        for (k, v) in env {
            cmd.env(k, v);
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| Fail::new(format!("starting {}: {e}", resolved.display())))?;
        let stderr = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        if let Some(mut pipe) = child.stderr.take() {
            let sink = std::sync::Arc::clone(&stderr);
            std::thread::spawn(move || {
                let mut buf = [0u8; 4096];
                loop {
                    match std::io::Read::read(&mut pipe, &mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            let s = String::from_utf8_lossy(&buf[..n]);
                            if let Ok(mut g) = sink.lock()
                                && g.len() < 16_384
                            {
                                g.push_str(&s);
                            }
                        }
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
        run_pipe_system(left, right, deadline)
    }

    fn run_pipe_filtered(
        &mut self,
        left: (&str, &[String], &[(&str, String)]),
        right: (&str, &[String], &[(&str, String)]),
        skip_gtids: &GtidState,
        deadline: i64,
    ) -> R<Output> {
        run_pipe_filtered_system(left, right, skip_gtids, deadline)
    }

    fn env(&self, key: &str) -> Option<String> {
        std::env::var(key).ok()
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

fn run_system(
    program: &str,
    args: &[String],
    env: &[(&str, String)],
    stdin_text: Option<&str>,
    deadline: i64,
) -> R<Output> {
    let resolved = resolve_program(program);
    let mut cmd = std::process::Command::new(&resolved);
    cmd.args(args)
        .stdin(if stdin_text.is_some() {
            std::process::Stdio::piped()
        } else {
            std::process::Stdio::null()
        })
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    for (k, v) in env {
        cmd.env(k, v);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| Fail::new(format!("running {}: {e}", resolved.display())))?;

    if let Some(text) = stdin_text {
        let mut pipe = child.stdin.take().expect("piped");
        let bytes = text.as_bytes().to_vec();
        std::thread::spawn(move || {
            let _ = pipe.write_all(&bytes);
        });
    }

    let out_pipe = child.stdout.take().expect("piped");
    let err_pipe = child.stderr.take().expect("piped");
    let out_t = std::thread::spawn(move || {
        let mut s = String::new();
        let mut p = out_pipe;
        let _ = std::io::Read::read_to_string(&mut p, &mut s);
        s
    });
    let err_t = std::thread::spawn(move || {
        let mut s = String::new();
        let mut p = err_pipe;
        let _ = std::io::Read::read_to_string(&mut p, &mut s);
        s
    });

    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) => {
                if deadline > 0 && now_ms() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = out_t.join();
                    let _ = err_t.join();
                    return Err(Fail::code(
                        spi::RETRY,
                        format!("{program} exceeded the operation deadline"),
                    ));
                }
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            Err(e) => return Err(Fail::new(format!("waiting for {program}: {e}"))),
        }
    };
    let stdout = out_t.join().unwrap_or_default();
    let stderr = err_t.join().unwrap_or_default();
    Ok(Output {
        ok: status.success(),
        stdout,
        stderr,
    })
}

fn run_pipe_system(
    left: (&str, &[String], &[(&str, String)]),
    right: (&str, &[String], &[(&str, String)]),
    deadline: i64,
) -> R<Output> {
    let left_prog = resolve_program(left.0);
    let right_prog = resolve_program(right.0);

    let mut lcmd = std::process::Command::new(&left_prog);
    lcmd.args(left.1)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    for (k, v) in left.2 {
        lcmd.env(k, v);
    }
    let mut lchild = lcmd
        .spawn()
        .map_err(|e| Fail::new(format!("running {}: {e}", left_prog.display())))?;
    let lout = lchild.stdout.take().expect("piped");
    let lerr = lchild.stderr.take().expect("piped");

    let mut rcmd = std::process::Command::new(&right_prog);
    rcmd.args(right.1)
        .stdin(std::process::Stdio::from(lout))
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    for (k, v) in right.2 {
        rcmd.env(k, v);
    }
    let mut rchild = match rcmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            let _ = lchild.kill();
            let _ = lchild.wait();
            return Err(Fail::new(format!("running {}: {e}", right_prog.display())));
        }
    };
    let rout = rchild.stdout.take().expect("piped");
    let rerr = rchild.stderr.take().expect("piped");

    let lerr_t = std::thread::spawn(move || {
        let mut s = String::new();
        let mut p = lerr;
        let _ = std::io::Read::read_to_string(&mut p, &mut s);
        s
    });
    let rout_t = std::thread::spawn(move || {
        let mut s = String::new();
        let mut p = rout;
        let _ = std::io::Read::read_to_string(&mut p, &mut s);
        s
    });
    let rerr_t = std::thread::spawn(move || {
        let mut s = String::new();
        let mut p = rerr;
        let _ = std::io::Read::read_to_string(&mut p, &mut s);
        s
    });

    let mut lstatus = None;
    let mut rstatus = None;
    loop {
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
        if deadline > 0 && now_ms() >= deadline {
            let _ = lchild.kill();
            let _ = rchild.kill();
            let _ = lchild.wait();
            let _ = rchild.wait();
            let _ = lerr_t.join();
            let _ = rout_t.join();
            let _ = rerr_t.join();
            return Err(Fail::code(
                spi::RETRY,
                format!("{} | {} exceeded the operation deadline", left.0, right.0),
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }

    let ls = lstatus.unwrap();
    let rs = rstatus.unwrap();
    let le = lerr_t.join().unwrap_or_default();
    let ro = rout_t.join().unwrap_or_default();
    let re = rerr_t.join().unwrap_or_default();
    let mut stderr = String::new();
    if !le.trim().is_empty() {
        stderr.push_str(le.trim());
    }
    if !re.trim().is_empty() {
        if !stderr.is_empty() {
            stderr.push('\n');
        }
        stderr.push_str(re.trim());
    }
    Ok(Output {
        ok: ls.success() && rs.success(),
        stdout: ro,
        stderr,
    })
}

/// Converts an RFC 3339 UTC timestamp (`2026-11-25T10:00:00Z` or
/// `2026-11-25T10:00:00.250Z`) to the `YYYY-MM-DD HH:MM:SS` form accepted by
/// `mariadb-binlog --stop-datetime` (run with `TZ=UTC`).
pub fn mariadb_time(t: &str) -> String {
    let s = t.strip_suffix('Z').unwrap_or(t);
    let s = s.split('.').next().unwrap_or(s);
    s.replacen('T', " ", 1)
}

/// Filters `mariadb-binlog` SQL output line-by-line, omitting any GTID
/// transaction already covered by `already` while preserving binlog headers
/// (`Start: binlog v`, `Format_desc` `BINLOG '...'`), `Rotate` / `Gtid list`
/// comments, end-of-stream trailers (`DELIMITER ;`, `# End of log file`), and
/// every newer transaction. Returns the number of skipped GTID transactions.
pub fn filter_binlog_gtids<R: BufRead, W: Write>(
    mut reader: R,
    writer: &mut W,
    already: &GtidState,
) -> std::io::Result<usize> {
    if already.is_empty() {
        std::io::copy(&mut reader, writer)?;
        writer.flush()?;
        return Ok(0);
    }
    let mut line = Vec::new();
    let mut skipping = false;
    let mut skipped = 0usize;
    loop {
        line.clear();
        let n = reader.read_until(b'\n', &mut line)?;
        if n == 0 {
            break;
        }
        if let Ok(text) = std::str::from_utf8(&line) {
            let trimmed = text.trim();
            if trimmed == "DELIMITER ;" || trimmed.starts_with("# End of log file") {
                skipping = false;
            } else if trimmed.starts_with('#') {
                if let Some(after) = trimmed
                    .split_once("\tGTID ")
                    .or_else(|| trimmed.split_once(" GTID "))
                    .map(|(_, rest)| rest)
                {
                    if let Some(tok) = after.split_whitespace().next()
                        && let Ok(g) = parse_gtid(tok)
                    {
                        if already.covers(g) {
                            skipping = true;
                            skipped += 1;
                            continue;
                        }
                        skipping = false;
                    }
                } else if trimmed.contains("Start: binlog v")
                    || trimmed.contains("Rotate to ")
                    || trimmed.contains("Gtid list [")
                {
                    skipping = false;
                }
            }
        }
        if !skipping {
            writer.write_all(&line)?;
        }
    }
    writer.flush()?;
    Ok(skipped)
}

fn run_pipe_filtered_system(
    left: (&str, &[String], &[(&str, String)]),
    right: (&str, &[String], &[(&str, String)]),
    skip_gtids: &GtidState,
    deadline: i64,
) -> R<Output> {
    if skip_gtids.is_empty() {
        return run_pipe_system(left, right, deadline);
    }
    let left_prog = resolve_program(left.0);
    let right_prog = resolve_program(right.0);

    let mut lcmd = std::process::Command::new(&left_prog);
    lcmd.args(left.1)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    for (k, v) in left.2 {
        lcmd.env(k, v);
    }
    let mut lchild = lcmd
        .spawn()
        .map_err(|e| Fail::new(format!("running {}: {e}", left_prog.display())))?;
    let lout = lchild.stdout.take().expect("piped");
    let lerr = lchild.stderr.take().expect("piped");

    let mut rcmd = std::process::Command::new(&right_prog);
    rcmd.args(right.1)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    for (k, v) in right.2 {
        rcmd.env(k, v);
    }
    let mut rchild = match rcmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            let _ = lchild.kill();
            let _ = lchild.wait();
            return Err(Fail::new(format!("running {}: {e}", right_prog.display())));
        }
    };
    let rin = rchild.stdin.take().expect("piped");
    let rout = rchild.stdout.take().expect("piped");
    let rerr = rchild.stderr.take().expect("piped");

    let already = skip_gtids.clone();
    let pump_t = std::thread::spawn(move || {
        let reader = BufReader::new(lout);
        let mut writer = BufWriter::new(rin);
        filter_binlog_gtids(reader, &mut writer, &already)
    });
    let lerr_t = std::thread::spawn(move || {
        let mut s = String::new();
        let mut p = lerr;
        let _ = std::io::Read::read_to_string(&mut p, &mut s);
        s
    });
    let rout_t = std::thread::spawn(move || {
        let mut s = String::new();
        let mut p = rout;
        let _ = std::io::Read::read_to_string(&mut p, &mut s);
        s
    });
    let rerr_t = std::thread::spawn(move || {
        let mut s = String::new();
        let mut p = rerr;
        let _ = std::io::Read::read_to_string(&mut p, &mut s);
        s
    });

    let mut lstatus = None;
    let mut rstatus = None;
    loop {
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
        if deadline > 0 && now_ms() >= deadline {
            let _ = lchild.kill();
            let _ = rchild.kill();
            let _ = lchild.wait();
            let _ = rchild.wait();
            let _ = pump_t.join();
            let _ = lerr_t.join();
            let _ = rout_t.join();
            let _ = rerr_t.join();
            return Err(Fail::code(
                spi::RETRY,
                format!("{} | {} exceeded the operation deadline", left.0, right.0),
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }

    let ls = lstatus.unwrap();
    let rs = rstatus.unwrap();
    let pump_res = pump_t.join();
    let le = lerr_t.join().unwrap_or_default();
    let ro = rout_t.join().unwrap_or_default();
    let re = rerr_t.join().unwrap_or_default();
    let mut stderr = String::new();
    if !le.trim().is_empty() {
        stderr.push_str(le.trim());
    }
    if !re.trim().is_empty() {
        if !stderr.is_empty() {
            stderr.push('\n');
        }
        stderr.push_str(re.trim());
    }
    let pump_ok = match pump_res {
        Ok(Ok(_)) => true,
        Ok(Err(e)) => {
            if !stderr.is_empty() {
                stderr.push('\n');
            }
            stderr.push_str(&format!("filtering binlog stream: {e}"));
            false
        }
        Err(_) => false,
    };
    Ok(Output {
        ok: ls.success() && rs.success() && pump_ok,
        stdout: ro,
        stderr,
    })
}

/// `replication.options` accepted by this plugin.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Options {
    #[serde(default)]
    pub datadir: Option<String>,
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default = "default_socket")]
    pub socket: String,
    #[serde(default = "default_admin_user")]
    pub admin_user: String,
    #[serde(default)]
    pub admin_password_file: Option<String>,
    #[serde(default = "default_repl_user")]
    pub replication_user: String,
    #[serde(default)]
    pub replication_password_file: Option<String>,
    #[serde(default = "default_binlog_expire")]
    pub binlog_expire_seconds: u64,
    #[serde(default = "default_max_binlog_size")]
    pub max_binlog_size: String,
    #[serde(default = "default_semi_sync_timeout_ms")]
    pub semi_sync_timeout_ms: u64,
    #[serde(default)]
    pub init_args: Vec<String>,
    #[serde(default = "default_true")]
    pub allow_clients: bool,
}

fn default_port() -> u16 {
    3306
}

fn default_socket() -> String {
    "/tmp/mysql.sock".into()
}

fn default_admin_user() -> String {
    "root".into()
}

fn default_repl_user() -> String {
    "replicator".into()
}

fn default_binlog_expire() -> u64 {
    259_200 // 3 days
}

fn default_max_binlog_size() -> String {
    "64M".into()
}

fn default_semi_sync_timeout_ms() -> u64 {
    10_000_000
}

fn default_true() -> bool {
    true
}

fn identifier(field: &str, v: &str) -> R<()> {
    let ok = !v.is_empty()
        && v.len() <= 32
        && v.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    if !ok {
        return Err(Fail::new(format!(
            "replication.options.{field}: {v:?} (letters, digits, '_' and '-', up to 32)"
        )));
    }
    Ok(())
}

fn plain(field: &str, v: &str) -> R<()> {
    if v.is_empty() || v.bytes().any(|b| b == 0 || b == b'\r' || b == b'\n') {
        return Err(Fail::new(format!(
            "replication.options.{field}: must be a single non-empty line"
        )));
    }
    Ok(())
}

fn sql_literal(v: &str) -> String {
    let mut out = String::with_capacity(v.len() + 2);
    out.push('\'');
    for c in v.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("''"),
            '\0' => out.push_str("\\0"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            _ => out.push(c),
        }
    }
    out.push('\'');
    out
}

fn sql_ident(v: &str) -> String {
    format!("`{}`", v.replace('`', "``"))
}

fn cnf_value(v: &str) -> String {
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

fn strip_brackets(h: &str) -> &str {
    h.strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(h)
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

fn tail(s: &str) -> String {
    let lines: Vec<&str> = s.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let take = lines.len().saturating_sub(5);
    lines[take..].join(" / ")
}

fn valid_probe_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 64
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn sync_target(req: &Request) -> u32 {
    match &req.topology.synchronous {
        Some(s) if s.count > 0 && !s.members.is_empty() => s.count,
        _ => 0,
    }
}

fn new_cluster_uuid(ordinal: u32) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let pid = std::process::id();
    let a = (nanos as u64) ^ ((pid as u64) << 32) ^ (ordinal as u64);
    let b = ((nanos >> 64) as u64).wrapping_mul(0x9e3779b97f4a7c15) ^ a.rotate_left(17);
    format!(
        "{:08x}-{:04x}-4{:03x}-{:04x}-{:012x}",
        (a >> 32) as u32,
        (a >> 16) as u16,
        (a & 0x0fff) as u16,
        ((b >> 48) as u16 & 0x3fff) | 0x8000,
        b & 0x0000_ffff_ffff_ffff
    )
}

/// What this plugin tells Legion it supports (`describe`).
pub fn describe() -> Describe {
    Describe {
        spi_versions: vec![spi::VERSION.into()],
        database: "mariadb".into(),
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

/// Renders `legion-replication.cnf` for primary or replica mode.
pub fn render_conf(
    o: &Options,
    datadir: &Path,
    ordinal: u32,
    replica: bool,
    semi_sync: bool,
    archive: bool,
) -> String {
    let server_id = ordinal + 1;
    let mut lines = vec![
        "# Managed by Legion (legion-replication-mariadb). Do not edit.".to_owned(),
        "[mariadbd]".to_owned(),
        format!("datadir = {}", cnf_value(&datadir.display().to_string())),
        format!("port = {}", o.port),
        "bind-address = 0.0.0.0".to_owned(),
        format!("socket = {}", cnf_value(&o.socket)),
        format!("server-id = {server_id}"),
        "gtid-domain-id = 0".to_owned(),
        "gtid-strict-mode = ON".to_owned(),
        format!("log-bin = {BINLOG_BASE}"),
        format!("log-bin-index = {BINLOG_INDEX}"),
        format!("relay-log = {RELAY_LOG_BASE}"),
        format!("relay-log-index = {RELAY_LOG_INDEX}"),
        "binlog-format = ROW".to_owned(),
        "log-slave-updates = ON".to_owned(),
        "sync-binlog = 1".to_owned(),
        "innodb-flush-log-at-trx-commit = 1".to_owned(),
        "relay-log-recovery = ON".to_owned(),
        "skip-slave-start = ON".to_owned(),
        format!("binlog-expire-logs-seconds = {}", o.binlog_expire_seconds),
        format!("max-binlog-size = {}", o.max_binlog_size),
        "rpl-semi-sync-master-wait-point = AFTER_SYNC".to_owned(),
        format!("rpl-semi-sync-master-timeout = {}", o.semi_sync_timeout_ms),
        "rpl-semi-sync-master-wait-no-slave = ON".to_owned(),
        format!("read-only = {}", if replica { "ON" } else { "OFF" }),
        format!(
            "rpl-semi-sync-master-enabled = {}",
            if !replica && semi_sync { "ON" } else { "OFF" }
        ),
        format!(
            "rpl-semi-sync-slave-enabled = {}",
            if replica && semi_sync { "ON" } else { "OFF" }
        ),
        format!(
            "event-scheduler = {}",
            if !replica && archive { "ON" } else { "OFF" }
        ),
    ];
    lines.push(String::new());
    lines.join("\n")
}

fn client_cnf(user: &str, password: Option<&str>, socket: Option<&str>) -> String {
    let mut lines = vec!["[client]".to_owned(), format!("user = {}", cnf_value(user))];
    if let Some(pw) = password {
        lines.push(format!("password = {}", cnf_value(pw)));
    }
    if let Some(sock) = socket {
        lines.push(format!("socket = {}", cnf_value(sock)));
    }
    lines.push(String::new());
    lines.join("\n")
}

/// SQL run on an ephemeral local `mariadbd` right after `mariadb-install-db`
/// on the primary to create replication/admin accounts (unlogged) and the
/// `_legion` schema (logged so every replica inherits the same cluster ID and
/// epoch).
fn primary_bootstrap_sql(
    o: &Options,
    repl_pw: &str,
    admin_pw: Option<&str>,
    cluster_id: &str,
    epoch: u64,
) -> String {
    let mut sql = user_setup_sql(o, repl_pw, admin_pw);
    sql.push_str("SET SESSION sql_log_bin = 1;\n");
    sql.push_str("CREATE DATABASE IF NOT EXISTS _legion;\n");
    sql.push_str(
        "CREATE TABLE IF NOT EXISTS _legion.cluster (\
         id_pk TINYINT PRIMARY KEY, \
         id VARCHAR(64) NOT NULL\
         ) ENGINE=InnoDB;\n",
    );
    sql.push_str(
        "CREATE TABLE IF NOT EXISTS _legion.epoch (\
         epoch BIGINT UNSIGNED PRIMARY KEY\
         ) ENGINE=InnoDB;\n",
    );
    sql.push_str(
        "CREATE TABLE IF NOT EXISTS _legion.probe (\
         k VARCHAR(64) PRIMARY KEY, \
         v TINYINT NOT NULL\
         ) ENGINE=InnoDB;\n",
    );
    sql.push_str(&format!(
        "INSERT IGNORE INTO _legion.cluster (id_pk, id) VALUES (1, {});\n",
        sql_literal(cluster_id)
    ));
    sql.push_str(&format!(
        "INSERT IGNORE INTO _legion.epoch (epoch) VALUES ({epoch});\n"
    ));
    sql
}

/// Local user setup SQL (runs with `sql_log_bin = 0` so replicas initialized
/// fresh get matching accounts without generating local binlog GTIDs).
fn user_setup_sql(o: &Options, repl_pw: &str, admin_pw: Option<&str>) -> String {
    let ru = sql_literal(&o.replication_user);
    let rp = sql_literal(repl_pw);
    let au = sql_literal(&o.admin_user);
    let mut sql = String::new();
    sql.push_str("SET SESSION sql_log_bin = 0;\n");
    sql.push_str(&format!(
        "CREATE USER IF NOT EXISTS {ru}@'%' IDENTIFIED BY {rp};\n\
         ALTER USER {ru}@'%' IDENTIFIED BY {rp};\n\
         GRANT REPLICATION SLAVE, REPLICATION CLIENT, RELOAD, SELECT, SHOW VIEW, TRIGGER, EVENT, LOCK TABLES ON *.* TO {ru}@'%';\n"
    ));
    if let Some(ap) = admin_pw {
        let apl = sql_literal(ap);
        sql.push_str(&format!(
            "CREATE USER IF NOT EXISTS {au}@'localhost' IDENTIFIED BY {apl};\n\
             ALTER USER {au}@'localhost' IDENTIFIED BY {apl};\n\
             GRANT ALL PRIVILEGES ON *.* TO {au}@'localhost' WITH GRANT OPTION;\n"
        ));
        if o.allow_clients {
            sql.push_str(&format!(
                "CREATE USER IF NOT EXISTS {au}@'%' IDENTIFIED BY {apl};\n\
                 ALTER USER {au}@'%' IDENTIFIED BY {apl};\n\
                 GRANT ALL PRIVILEGES ON *.* TO {au}@'%' WITH GRANT OPTION;\n"
            ));
        }
    }
    sql.push_str("FLUSH PRIVILEGES;\n");
    sql
}

/// Parses `SHOW SLAVE STATUS\G` vertical output into a key->value map.
pub fn parse_vertical(text: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('*') {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            map.insert(k.trim().to_owned(), v.trim().to_owned());
        }
    }
    map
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

/// Parsed runtime status from scalar query + optional `SHOW SLAVE STATUS\G`.
#[derive(Debug, Clone)]
pub struct ParsedStatus {
    pub server_id: u32,
    pub term: u64,
    pub gtid_current_pos: GtidState,
    pub gtid_slave_pos: GtidState,
    pub status: Status,
}

const SCALAR_STATUS_SQL: &str = "\
SELECT @@global.read_only, \
       @@global.server_id, \
       @@global.gtid_current_pos, \
       @@global.gtid_slave_pos, \
       COALESCE((SELECT MAX(epoch) FROM _legion.epoch), 0), \
       COALESCE((SELECT VARIABLE_VALUE FROM information_schema.GLOBAL_STATUS WHERE VARIABLE_NAME = 'Rpl_semi_sync_slave_status'), ''), \
       COALESCE((SELECT VARIABLE_VALUE FROM information_schema.GLOBAL_STATUS WHERE VARIABLE_NAME = 'Rpl_semi_sync_master_clients'), '0')";

/// Combines the scalar status row and optional `SHOW SLAVE STATUS\G` output
/// into a Legion [`Status`].
pub fn parse_status(
    scalar_line: &str,
    slave_vertical: Option<&str>,
    members: &[Member],
) -> R<ParsedStatus> {
    let cols: Vec<&str> = scalar_line
        .trim_end_matches(['\r', '\n'])
        .split('\t')
        .collect();
    if cols.len() < 7 {
        return Err(Fail::new(format!(
            "unexpected MariaDB status row ({} columns): {scalar_line:?}",
            cols.len()
        )));
    }
    let read_only = cols[0] == "1" || cols[0].eq_ignore_ascii_case("ON");
    let server_id: u32 = cols[1].parse().unwrap_or(0);
    let gtid_current_pos = GtidState::parse(cols[2])
        .map_err(|e| Fail::new(format!("parsing gtid_current_pos: {e}")))?;
    let gtid_slave_pos =
        GtidState::parse(cols[3]).map_err(|e| Fail::new(format!("parsing gtid_slave_pos: {e}")))?;
    let epoch: u64 = cols[4].parse().unwrap_or(0);
    let semi_sync_slave = cols[5].eq_ignore_ascii_case("ON");
    let semi_sync_clients: u64 = cols[6].parse().unwrap_or(0);

    let mut detail = Map::new();
    detail.insert("serverId".into(), Value::from(server_id));
    if !gtid_current_pos.is_empty() {
        detail.insert(
            "gtidCurrentPos".into(),
            Value::String(gtid_current_pos.position_string()),
        );
    }

    if !read_only {
        detail.insert("semiSyncClients".into(), Value::from(semi_sync_clients));
        let status = Status {
            role: Role::Primary,
            healthy: true,
            position: Some(Position {
                term: epoch,
                offset: gtid_current_pos.offset(),
            }),
            upstream: None,
            streaming: false,
            synchronous: false,
            lag: None,
            detail,
            spool: None,
        };
        return Ok(ParsedStatus {
            server_id,
            term: epoch,
            gtid_current_pos,
            gtid_slave_pos,
            status,
        });
    }

    let kv = slave_vertical.map(parse_vertical).unwrap_or_default();
    let io_running = kv
        .get("Slave_IO_Running")
        .is_some_and(|v| v.eq_ignore_ascii_case("Yes"));
    let sql_running = kv
        .get("Slave_SQL_Running")
        .is_some_and(|v| v.eq_ignore_ascii_case("Yes"));
    let streaming = io_running && sql_running;

    let mut received = gtid_current_pos.clone();
    if let Some(io_pos_str) = kv
        .get("Gtid_IO_Pos")
        .filter(|s| !s.is_empty() && *s != "NULL")
    {
        if let Ok(io_state) = GtidState::parse(io_pos_str) {
            received.union_with(&io_state);
        }
        detail.insert("gtidIoPos".into(), Value::String(io_pos_str.clone()));
    }

    let upstream = kv
        .get("Master_Host")
        .filter(|s| !s.is_empty())
        .map(|h| resolve_upstream(h, members));

    let seconds_behind = kv
        .get("Seconds_Behind_Master")
        .and_then(|v| v.parse::<f64>().ok());
    let lag = seconds_behind.map(|s| Lag {
        bytes: None,
        seconds: Some(s),
    });

    if let Some(e) = kv.get("Last_IO_Error").filter(|s| !s.is_empty()) {
        detail.insert("lastIoError".into(), Value::String(e.clone()));
    }
    if let Some(e) = kv.get("Last_SQL_Error").filter(|s| !s.is_empty()) {
        detail.insert("lastSqlError".into(), Value::String(e.clone()));
    }
    if let Some(u) = kv.get("Using_Gtid").filter(|s| !s.is_empty()) {
        detail.insert("usingGtid".into(), Value::String(u.clone()));
    }

    let status = Status {
        role: Role::Replica,
        healthy: streaming,
        position: Some(Position {
            term: epoch,
            offset: received.offset(),
        }),
        upstream,
        streaming,
        synchronous: streaming && semi_sync_slave,
        lag,
        detail,
        spool: None,
    };
    Ok(ParsedStatus {
        server_id,
        term: epoch,
        gtid_current_pos,
        gtid_slave_pos,
        status,
    })
}

fn spool_dir(datadir: &Path) -> PathBuf {
    datadir.join(SPOOL)
}

fn spool_of(datadir: &Path) -> String {
    spool_dir(datadir).display().to_string()
}

fn spooled(spool: &Path) -> usize {
    std::fs::read_dir(spool).map_or(0, |entries| {
        entries
            .flatten()
            .filter(|e| {
                let n = e.file_name();
                let s = n.to_string_lossy();
                !s.starts_with('.') && !s.ends_with(".part")
            })
            .count()
    })
}

/// Hard-links closed binary logs from `datadir` into `spool`, named
/// `<epoch:08>-s<server_id>-<binlog_name>` for chronological ordering across
/// epochs and failovers.
pub fn archive_binlogs(
    datadir: &Path,
    spool: &Path,
    server_id: u32,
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
        let dst_name = format!("{epoch:08}-s{server_id}-{base}");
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
        let _ = std::fs::write(&aside, format!("{newest}\n"));
        let _ = std::fs::rename(&aside, &cursor_path);
    }
    Ok(archived)
}

#[derive(Debug, Clone)]
struct PrimaryIdentity {
    gtid_binlog_state: GtidState,
    gtid_current_pos: GtidState,
    gtid_purged: GtidState,
    cluster_id: String,
    epoch: u64,
    user_databases: Vec<String>,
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
    identifier("replicationUser", &o.replication_user)?;
    identifier("adminUser", &o.admin_user)?;
    plain("socket", &o.socket)?;
    plain("maxBinlogSize", &o.max_binlog_size)?;
    if o.port == 0 {
        return Err(Fail::new("replication.options.port: must be non-zero"));
    }
    let raw_data = o
        .datadir
        .clone()
        .or_else(|| h.env("MARIADB_DATADIR").filter(|s| !s.is_empty()))
        .or_else(|| h.env("MYSQL_DATADIR").filter(|s| !s.is_empty()))
        .unwrap_or_else(|| "/var/db/mysql/data".into());
    plain("datadir", &raw_data)?;
    let mut m = MariaDb {
        h,
        req,
        o,
        data: PathBuf::from(raw_data),
    };
    let v = match operation {
        "prepare" => m.prepare()?,
        "status" => serde_json::to_value(m.status()?).expect("serialises"),
        "promote" => m.promote()?,
        "configure" => m.configure()?,
        "probe" => serde_json::to_value(m.probe()?).expect("serialises"),
        other => return Err(Fail::new(format!("no operation {other:?}"))),
    };
    Ok(v.to_string())
}

struct MariaDb<'h, H: Host> {
    h: &'h mut H,
    req: Request,
    o: Options,
    data: PathBuf,
}

impl<H: Host> MariaDb<'_, H> {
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
        let raw = std::fs::read_to_string(path).map_err(|e| Fail::new(format!("{path}: {e}")))?;
        let trimmed = raw.trim_end_matches(['\r', '\n']).to_owned();
        if trimmed.is_empty() {
            return Err(Fail::new(format!("{path} is empty")));
        }
        Ok(trimmed)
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

    /// True if `datadir` holds an initialized MariaDB system database.
    fn has_database(&self) -> bool {
        self.data.join("mysql").is_dir() && self.data.join("ibdata1").is_file()
    }

    fn stored_cluster_id(&self) -> Option<String> {
        std::fs::read_to_string(self.data.join(CLUSTER_ID))
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
    }

    fn stored_epoch(&self) -> u64 {
        std::fs::read_to_string(self.data.join(EPOCH_FILE))
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(0)
    }

    fn record_epoch(&self, epoch: u64) {
        if epoch > self.stored_epoch() {
            let _ = self.write(EPOCH_FILE, &format!("{epoch}\n"), false);
        }
    }

    fn restored_as(&self) -> Option<String> {
        std::fs::read_to_string(self.data.join(RESTORE_ID))
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
    }

    fn offline_gtids(&self) -> GtidState {
        let mut g = GtidState::default();
        if let Ok(raw) = std::fs::read_to_string(self.data.join(CLONED_GTID))
            && let Ok(parsed) = GtidState::parse(&raw)
        {
            g.union_with(&parsed);
        }
        g.union_with(&offline_log_gtids(&self.data, BINLOG_INDEX));
        g.union_with(&offline_log_gtids(&self.data, RELAY_LOG_INDEX));
        g
    }

    fn offline_position(&self) -> Option<Position> {
        if !self.has_database() {
            return None;
        }
        let g = self.offline_gtids();
        let term = self.stored_epoch();
        if term == 0 && g.is_empty() {
            return None;
        }
        Some(Position {
            term,
            offset: g.offset(),
        })
    }

    fn ensure_my_cnf(&self) -> R<()> {
        let conf_path = self.data.join(CONF);
        let include_line = format!("!include {}", conf_path.display());
        let my_cnf = self.data.join("my.cnf");
        let existing = match std::fs::read_to_string(&my_cnf) {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(Fail::new(format!("{}: {e}", my_cnf.display()))),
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
        self.write("my.cnf", &updated, false)
    }

    fn configure_files(&self, replica: bool) -> R<()> {
        let semi_sync = sync_target(&self.req) > 0;
        let conf = render_conf(
            &self.o,
            &self.data,
            self.req.me.ordinal,
            replica,
            semi_sync,
            self.req.archive,
        );
        self.write(CONF, &conf, false)?;
        self.ensure_my_cnf()?;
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
        let repl_pw = self.repl_password()?;
        self.write(
            REPL_CNF,
            &client_cnf(&self.o.replication_user, Some(&repl_pw), None),
            true,
        )
    }

    fn mariadb_local(&mut self, sql: &str) -> R<String> {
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
            "--batch".into(),
            "--raw".into(),
            "--skip-column-names".into(),
            "-e".into(),
            sql.to_owned(),
        ];
        let out = self.run("mariadb", &args, &[], None)?;
        if !out.ok {
            let msg = tail(&out.stderr);
            if msg.contains("Can't connect") || msg.contains("2002") || msg.contains("starting up")
            {
                return Err(Fail::code(spi::RETRY, format!("mariadb: {msg}")));
            }
            return Err(Fail::new(format!("mariadb: {msg}")));
        }
        Ok(out.stdout)
    }

    fn mariadb_local_vertical(&mut self, sql: &str) -> R<String> {
        let cnf = self.data.join(CLIENT_CNF);
        let args = vec![
            format!("--defaults-file={}", cnf.display()),
            "--protocol=SOCKET".into(),
            "--vertical".into(),
            "-e".into(),
            sql.to_owned(),
        ];
        let out = self.run("mariadb", &args, &[], None)?;
        if !out.ok {
            return Err(Fail::new(format!("mariadb: {}", tail(&out.stderr))));
        }
        Ok(out.stdout)
    }

    fn mariadb_remote(&mut self, host: &str, sql: &str) -> R<String> {
        let repl_pw = self.repl_password()?;
        self.write(
            REPL_CNF,
            &client_cnf(&self.o.replication_user, Some(&repl_pw), None),
            true,
        )?;
        let cnf = self.data.join(REPL_CNF);
        let args = vec![
            format!("--defaults-file={}", cnf.display()),
            "--protocol=TCP".into(),
            format!("--host={host}"),
            format!("--port={}", self.o.port),
            "--connect-timeout=5".into(),
            "--batch".into(),
            "--raw".into(),
            "--skip-column-names".into(),
            "-e".into(),
            sql.to_owned(),
        ];
        let out = self.run("mariadb", &args, &[], None)?;
        if !out.ok {
            let msg = tail(&out.stderr);
            if msg.contains("Can't connect")
                || msg.contains("2002")
                || msg.contains("2003")
                || msg.contains("2005")
                || msg.contains("Lost connection")
            {
                return Err(Fail::code(
                    spi::RETRY,
                    format!("primary {host}:{} not reachable yet: {msg}", self.o.port),
                ));
            }
            return Err(Fail::new(format!("querying primary {host}: {msg}")));
        }
        Ok(out.stdout)
    }

    fn wait_ephemeral(&mut self, child: &mut Box<dyn Child>, client_cnf_path: &Path) -> R<()> {
        let started = std::time::Instant::now();
        let timeout = std::time::Duration::from_secs(30);
        let ping_args = vec![
            format!("--defaults-file={}", client_cnf_path.display()),
            "--protocol=SOCKET".into(),
            "ping".into(),
        ];
        loop {
            if let Some(ok) = child.try_exited()? {
                let err = tail(&child.stderr());
                return Err(Fail::new(format!(
                    "ephemeral mariadbd exited early (ok={ok}): {err}"
                )));
            }
            if let Ok(out) = self.run("mariadb-admin", &ping_args, &[], None)
                && out.ok
            {
                return Ok(());
            }
            if started.elapsed() >= timeout {
                let err = tail(&child.stderr());
                return Err(Fail::new(format!(
                    "ephemeral mariadbd did not become ready within 30s: {err}"
                )));
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
    }

    fn shutdown_ephemeral(&mut self, child: &mut Box<dyn Child>, client_cnf_path: &Path) {
        let stop_args = vec![
            format!("--defaults-file={}", client_cnf_path.display()),
            "--protocol=SOCKET".into(),
            "shutdown".into(),
        ];
        let _ = self.run("mariadb-admin", &stop_args, &[], None);
        let started = std::time::Instant::now();
        while started.elapsed() < std::time::Duration::from_secs(15) {
            if matches!(child.try_exited(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        child.kill();
    }

    fn install_db(&mut self) -> R<()> {
        let mut args = vec![
            "--no-defaults".to_owned(),
            format!("--datadir={}", self.data.display()),
            "--auth-root-authentication-method=normal".into(),
            "--skip-test-db".into(),
        ];
        args.extend(self.o.init_args.iter().cloned());
        let out = self.run("mariadb-install-db", &args, &[], None)?;
        if !out.ok {
            return Err(Fail::new(format!(
                "mariadb-install-db: {}",
                tail(&out.stderr)
            )));
        }
        Ok(())
    }

    fn run_ephemeral<T>(
        &mut self,
        tag: &str,
        unauth_socket: bool,
        f: impl FnOnce(&mut Self, &Path, &Path) -> R<T>,
    ) -> R<T> {
        let sock = self.data.join(format!(".legion_{tag}.sock"));
        let pid = self.data.join(format!(".legion_{tag}.pid"));
        let cnf_name = format!(".legion_{tag}_client.cnf");
        let cnf_path = self.data.join(&cnf_name);
        let admin_pw = if unauth_socket {
            None
        } else {
            self.admin_password()?
        };
        self.write(
            &cnf_name,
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
            format!("--socket={}", sock.display()),
            format!("--pid-file={}", pid.display()),
            "--read-only=OFF".into(),
            "--skip-slave-start=ON".into(),
            "--event-scheduler=OFF".into(),
            "--rpl-semi-sync-master-enabled=OFF".into(),
            "--rpl-semi-sync-slave-enabled=OFF".into(),
        ];
        let mut child = self.h.spawn("mariadbd", &spawn_args, &[])?;
        let res = (|| -> R<T> {
            self.wait_ephemeral(&mut child, &cnf_path)?;
            f(self, &sock, &cnf_path)
        })();
        // Refresh client cnf with real admin password if bootstrap just set it
        let final_pw = self.admin_password().ok().flatten();
        let _ = self.write(
            &cnf_name,
            &client_cnf(
                &self.o.admin_user,
                final_pw.as_deref(),
                Some(&sock.display().to_string()),
            ),
            true,
        );
        self.shutdown_ephemeral(&mut child, &cnf_path);
        let _ = std::fs::remove_file(&cnf_path);
        let _ = std::fs::remove_file(&sock);
        let _ = std::fs::remove_file(&pid);
        res
    }

    fn query_primary_identity(&mut self, host: &str) -> R<PrimaryIdentity> {
        let row = self.mariadb_remote(
            host,
            "SELECT @@global.gtid_binlog_state, \
                    @@global.gtid_current_pos, \
                    COALESCE((SELECT id FROM _legion.cluster WHERE id_pk = 1), ''), \
                    COALESCE((SELECT MAX(epoch) FROM _legion.epoch), 0)",
        )?;
        let line = row.lines().next().unwrap_or("");
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() < 4 {
            return Err(Fail::code(
                spi::RETRY,
                format!("primary {host} did not return identity row yet: {line:?}"),
            ));
        }
        let gtid_binlog_state = GtidState::parse(cols[0])
            .map_err(|e| Fail::new(format!("primary gtid_binlog_state: {e}")))?;
        let gtid_current_pos = GtidState::parse(cols[1])
            .map_err(|e| Fail::new(format!("primary gtid_current_pos: {e}")))?;
        let cluster_id = cols[2].trim().to_owned();
        let epoch: u64 = cols[3].trim().parse().unwrap_or(0);

        // Determine purged GTIDs from the Gtid_list event of the primary's
        // oldest surviving binary log.
        let mut gtid_purged = GtidState::default();
        if let Ok(logs) = self.mariadb_remote(host, "SHOW BINARY LOGS")
            && let Some(first_log) = logs.lines().next().and_then(|l| l.split('\t').next())
            && !first_log.is_empty()
            && first_log
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            && let Ok(events) = self.mariadb_remote(
                host,
                &format!("SHOW BINLOG EVENTS IN {} LIMIT 5", sql_literal(first_log)),
            )
        {
            for ev in events.lines() {
                let ev_cols: Vec<&str> = ev.split('\t').collect();
                if ev_cols.len() >= 6 && ev_cols[2].eq_ignore_ascii_case("Gtid_list") {
                    if let Ok(p) = GtidState::parse(ev_cols[5]) {
                        gtid_purged = p;
                    }
                    break;
                }
            }
        }

        // Collect all non-system databases (always includes _legion).
        let dbs_raw = self.mariadb_remote(host, "SHOW DATABASES")?;
        let mut user_databases: Vec<String> = dbs_raw
            .lines()
            .map(str::trim)
            .filter(|db| {
                !db.is_empty()
                    && !matches!(
                        *db,
                        "information_schema" | "performance_schema" | "mysql" | "sys"
                    )
            })
            .map(ToOwned::to_owned)
            .collect();
        if !user_databases.iter().any(|d| d == "_legion") {
            user_databases.push("_legion".into());
        }

        Ok(PrimaryIdentity {
            gtid_binlog_state,
            gtid_current_pos,
            gtid_purged,
            cluster_id,
            epoch,
            user_databases,
        })
    }

    fn keep_unshipped(&mut self) -> R<()> {
        if !self.req.archive {
            return Ok(());
        }
        let spool = spool_dir(&self.data);
        let server_id = self.req.me.ordinal + 1;
        let epoch = self.stored_epoch().max(self.req.epoch);
        archive_binlogs(&self.data, &spool, server_id, epoch, true).map_err(Fail::new)?;
        let pending = spooled(&spool);
        if pending > 0 {
            return Err(Fail::code(
                spi::RETRY,
                format!(
                    "waiting for Legion to ship {pending} archived binary log(s) before replacing data"
                ),
            ));
        }
        Ok(())
    }

    fn seed_replica(&mut self, primary_host: &str, primary_id: &PrimaryIdentity) -> R<()> {
        self.install_db()?;
        self.configure_files(false)?;

        let repl_pw = self.repl_password()?;
        let admin_pw = self.admin_password()?;
        let repl_cnf_path = self.data.join(REPL_CNF);
        let dbs = primary_id.user_databases.clone();
        let fallback_gtid = primary_id.gtid_current_pos.position_string();
        let port_str = self.o.port.to_string();
        let primary_host_owned = primary_host.to_owned();

        let captured_gtid = self.run_ephemeral("seed", true, |this, _sock, cnf_path| {
            // 1. Create local accounts with sql_log_bin = 0.
            let setup = user_setup_sql(&this.o, &repl_pw, admin_pw.as_deref());
            let setup_args = vec![
                format!("--defaults-file={}", cnf_path.display()),
                "--protocol=SOCKET".into(),
            ];
            let out = this.run("mariadb", &setup_args, &[], Some(&setup))?;
            if !out.ok {
                return Err(Fail::new(format!(
                    "configuring replica users: {}",
                    tail(&out.stderr)
                )));
            }

            // Update ephemeral client cnf with the new admin password.
            if let Some(ap) = admin_pw.as_deref() {
                let sock_path = this.data.join(".legion_seed.sock");
                this.write(
                    ".legion_seed_client.cnf",
                    &client_cnf(
                        &this.o.admin_user,
                        Some(ap),
                        Some(&sock_path.display().to_string()),
                    ),
                    true,
                )?;
            }

            // 2. Stream a consistent GTID snapshot from primary directly into
            //    the ephemeral local MariaDB without writing replica binlogs.
            let mut dump_args = vec![
                format!("--defaults-file={}", repl_cnf_path.display()),
                "--protocol=TCP".into(),
                format!("--host={primary_host_owned}"),
                format!("--port={port_str}"),
                "--single-transaction".into(),
                "--master-data=1".into(),
                "--gtid".into(),
                "--routines".into(),
                "--triggers".into(),
                "--events".into(),
                "--hex-blob".into(),
                "--quick".into(),
                "--databases".into(),
            ];
            dump_args.extend(dbs.iter().cloned());

            let load_args = vec![
                format!("--defaults-file={}", cnf_path.display()),
                "--protocol=SOCKET".into(),
                "--init-command=SET SESSION sql_log_bin=0;".into(),
            ];

            eprintln!(
                "progress: mariadb-dump: streaming consistent snapshot from {primary_host_owned}"
            );
            let piped = this.h.run_pipe(
                ("mariadb-dump", &dump_args, &[]),
                ("mariadb", &load_args, &[]),
                this.req.deadline,
            )?;
            if !piped.ok {
                return Err(Fail::new(format!(
                    "seeding replica via mariadb-dump: {}",
                    tail(&piped.stderr)
                )));
            }

            // 3. Read the exact snapshot gtid_slave_pos applied by the dump.
            let q_args = vec![
                format!("--defaults-file={}", cnf_path.display()),
                "--protocol=SOCKET".into(),
                "--batch".into(),
                "--raw".into(),
                "--skip-column-names".into(),
                "-e".into(),
                "SELECT @@global.gtid_slave_pos".into(),
            ];
            let q = this.run("mariadb", &q_args, &[], None)?;
            let mut gtid = q.stdout.trim().to_owned();
            if gtid.is_empty() && !fallback_gtid.is_empty() {
                let set_args = vec![
                    format!("--defaults-file={}", cnf_path.display()),
                    "--protocol=SOCKET".into(),
                    "-e".into(),
                    format!(
                        "SET GLOBAL gtid_slave_pos = {};",
                        sql_literal(&fallback_gtid)
                    ),
                ];
                let _ = this.run("mariadb", &set_args, &[], None)?;
                gtid = fallback_gtid;
            }
            Ok(gtid)
        })?;

        if !captured_gtid.is_empty() {
            self.write(CLONED_GTID, &format!("{captured_gtid}\n"), false)?;
        }
        if !primary_id.cluster_id.is_empty() {
            self.write(CLUSTER_ID, &format!("{}\n", primary_id.cluster_id), false)?;
        }
        self.record_epoch(primary_id.epoch.max(self.req.epoch));
        Ok(())
    }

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
        let _ = std::fs::remove_file(self.data.join(REPLICA_SIGNAL));
        self.clean_stale_runtime_files(false);
        self.configure_files(false)?;

        let repl_pw = self.repl_password()?;
        let admin_pw = self.admin_password()?;
        let to_stop = r.to.clone();
        let epoch = self.req.epoch;

        self.run_ephemeral("restore", false, |this, _sock, cnf_path| {
            let reset_args = vec![
                format!("--defaults-file={}", cnf_path.display()),
                "--protocol=SOCKET".into(),
                "-e".into(),
                "STOP SLAVE; RESET SLAVE ALL;".into(),
            ];
            let _ = this.run("mariadb", &reset_args, &[], None)?;

            if !log_files.is_empty() {
                let pos_args = vec![
                    format!("--defaults-file={}", cnf_path.display()),
                    "--protocol=SOCKET".into(),
                    "--batch".into(),
                    "--raw".into(),
                    "--skip-column-names".into(),
                    "-e".into(),
                    "SELECT @@global.gtid_current_pos".into(),
                ];
                let pos_out = this.run("mariadb", &pos_args, &[], None)?;
                let already = if pos_out.ok {
                    GtidState::parse(pos_out.stdout.trim()).unwrap_or_default()
                } else {
                    GtidState::default()
                };

                eprintln!(
                    "{}mariadb-binlog: replaying {} archived log file(s)",
                    spi::PROGRESS,
                    log_files.len()
                );
                let mut binlog_args = vec!["--no-defaults".to_owned()];
                if let Some(to) = &to_stop {
                    binlog_args.push(format!("--stop-datetime={}", mariadb_time(to)));
                }
                for f in &log_files {
                    binlog_args.push(f.display().to_string());
                }
                let apply_args = vec![
                    format!("--defaults-file={}", cnf_path.display()),
                    "--protocol=SOCKET".into(),
                    "--init-command=SET SESSION time_zone = '+00:00'".into(),
                ];
                let tz = [("TZ", "UTC".to_owned())];
                let piped = this.h.run_pipe_filtered(
                    ("mariadb-binlog", &binlog_args, &tz),
                    ("mariadb", &apply_args, &[]),
                    &already,
                    this.req.deadline,
                )?;
                if !piped.ok {
                    return Err(Fail::new(format!(
                        "replaying archived binlogs: {}",
                        tail(&piped.stderr)
                    )));
                }
            }

            // Refresh users, assign a fresh cluster identity for the restored
            // history, and record the current epoch.
            let fresh_cluster = new_cluster_uuid(this.req.me.ordinal);
            let mut fix_sql = user_setup_sql(&this.o, &repl_pw, admin_pw.as_deref());
            fix_sql.push_str("SET SESSION sql_log_bin = 1;\n");
            fix_sql.push_str(&format!(
                "CREATE DATABASE IF NOT EXISTS _legion;\n\
                 CREATE TABLE IF NOT EXISTS _legion.cluster (id_pk TINYINT PRIMARY KEY, id VARCHAR(64) NOT NULL) ENGINE=InnoDB;\n\
                 CREATE TABLE IF NOT EXISTS _legion.epoch (epoch BIGINT UNSIGNED PRIMARY KEY) ENGINE=InnoDB;\n\
                 CREATE TABLE IF NOT EXISTS _legion.probe (k VARCHAR(64) PRIMARY KEY, v TINYINT NOT NULL) ENGINE=InnoDB;\n\
                 REPLACE INTO _legion.cluster (id_pk, id) VALUES (1, {});\n\
                 INSERT IGNORE INTO _legion.epoch (epoch) VALUES ({epoch});\n",
                sql_literal(&fresh_cluster)
            ));
            let fix_args = vec![
                format!("--defaults-file={}", cnf_path.display()),
                "--protocol=SOCKET".into(),
            ];
            let out = this.run("mariadb", &fix_args, &[], Some(&fix_sql))?;
            if !out.ok {
                return Err(Fail::new(format!(
                    "finalizing restored database: {}",
                    tail(&out.stderr)
                )));
            }
            this.write(CLUSTER_ID, &format!("{fresh_cluster}\n"), false)?;
            Ok(())
        })?;

        self.write(RESTORE_ID, &format!("{}\n", r.id), false)?;
        self.record_epoch(self.req.epoch);
        Ok(true)
    }

    fn seeded_for(&self) -> Option<String> {
        std::fs::read_to_string(self.data.join(SEEDED_MARKER))
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
    }

    fn clean_stale_runtime_files(&self, clear_spool: bool) {
        let _ = std::fs::remove_file(self.data.join("master.info"));
        let _ = std::fs::remove_file(self.data.join("relay-log.info"));
        let _ = std::fs::remove_file(self.data.join(RELAY_LOG_INDEX));
        let _ = std::fs::remove_file(self.data.join(REPL_SOURCE_FINGERPRINT));
        let _ = std::fs::remove_file(self.data.join(REPL_USER_FINGERPRINT));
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

    /// Finalizes a replica data directory seeded from a crash-consistent ZFS
    /// snapshot of a healthy donor: clears stale runtime/relay files, runs an
    /// ephemeral local `mariadbd` for InnoDB recovery + `RESET SLAVE ALL`,
    /// advances `@@global.gtid_slave_pos` to `@@global.gtid_current_pos`,
    /// writes `CLONED_GTID`, and stamps `SEEDED_MARKER` for this member.
    fn finalize_seeded_replica(&mut self, primary_id: &PrimaryIdentity) -> R<GtidState> {
        let _ = std::fs::remove_file(self.data.join(REPLICA_SIGNAL));
        let _ = std::fs::remove_file(self.data.join(CLONED_GTID));
        let _ = std::fs::remove_file(self.data.join(RESTORE_ID));
        self.clean_stale_runtime_files(true);
        self.configure_files(true)?;

        let recovered = self.run_ephemeral("seed-snap", false, |this, _sock, cnf_path| {
            let reset_args = vec![
                format!("--defaults-file={}", cnf_path.display()),
                "--protocol=SOCKET".into(),
                "-e".into(),
                "STOP SLAVE; RESET SLAVE ALL;".into(),
            ];
            let _ = this.run("mariadb", &reset_args, &[], None)?;

            let q_args = vec![
                format!("--defaults-file={}", cnf_path.display()),
                "--protocol=SOCKET".into(),
                "--batch".into(),
                "--raw".into(),
                "--skip-column-names".into(),
                "-e".into(),
                "SELECT @@global.gtid_current_pos".into(),
            ];
            let out = this.run("mariadb", &q_args, &[], None)?;
            if !out.ok {
                return Err(Fail::new(format!(
                    "reading recovered gtid_current_pos after snapshot seed: {}",
                    tail(&out.stderr)
                )));
            }
            let pos_str = out.stdout.trim().to_owned();
            let state = GtidState::parse(&pos_str)
                .map_err(|e| Fail::new(format!("recovered gtid_current_pos: {e}")))?;
            if !pos_str.is_empty() {
                let set_args = vec![
                    format!("--defaults-file={}", cnf_path.display()),
                    "--protocol=SOCKET".into(),
                    "-e".into(),
                    format!("SET GLOBAL gtid_slave_pos = {};", sql_literal(&pos_str)),
                ];
                let set_out = this.run("mariadb", &set_args, &[], None)?;
                if !set_out.ok {
                    return Err(Fail::new(format!(
                        "setting gtid_slave_pos after snapshot seed: {}",
                        tail(&set_out.stderr)
                    )));
                }
            }
            Ok(state)
        })?;

        let pos = recovered.position_string();
        if !pos.is_empty() {
            self.write(CLONED_GTID, &format!("{pos}\n"), false)?;
        }
        if !primary_id.cluster_id.is_empty() {
            self.write(CLUSTER_ID, &format!("{}\n", primary_id.cluster_id), false)?;
        }
        self.record_epoch(primary_id.epoch.max(self.req.epoch));
        self.write(SEEDED_MARKER, &format!("{}\n", self.req.me.member), false)?;
        Ok(recovered)
    }

    fn prepare(&mut self) -> R<Value> {
        std::fs::create_dir_all(&self.data)
            .map_err(|e| Fail::new(format!("creating {}: {e}", self.data.display())))?;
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
            let cluster_id = new_cluster_uuid(self.req.me.ordinal);
            let epoch = self.req.epoch;

            self.install_db()?;
            self.configure_files(false)?;

            self.run_ephemeral("init", true, |this, _sock, cnf_path| {
                let sql = primary_bootstrap_sql(
                    &this.o,
                    &repl_pw,
                    admin_pw.as_deref(),
                    &cluster_id,
                    epoch,
                );
                let args = vec![
                    format!("--defaults-file={}", cnf_path.display()),
                    "--protocol=SOCKET".into(),
                ];
                let out = this.run("mariadb", &args, &[], Some(&sql))?;
                if !out.ok {
                    return Err(Fail::new(format!(
                        "bootstrapping primary: {}",
                        tail(&out.stderr)
                    )));
                }
                Ok(())
            })?;

            self.write(CLUSTER_ID, &format!("{cluster_id}\n"), false)?;
            self.record_epoch(epoch);
            let _ = self.write(
                REPL_USER_FINGERPRINT,
                &fingerprint(&[&self.o.replication_user, &repl_pw]),
                false,
            );
            action = "initialized";
        }
        let start_as_replica = self.data.join(REPLICA_SIGNAL).exists();
        self.configure_files(start_as_replica)?;
        Ok(json!({ "action": action }))
    }

    fn prepare_replica(&mut self) -> R<Value> {
        let Some(primary) = self.req.topology.primary.clone() else {
            return Err(Fail::code(spi::RETRY, "no primary named yet"));
        };
        if self.is_me(Some(&primary)) {
            return Err(Fail::new("this member is the named primary, not a replica"));
        }
        let _ = self.repl_password()?;
        if self.req.reclone {
            self.keep_unshipped()?;
            self.empty()?;
        }

        let primary_host = host_of(&primary)?;
        let primary_id = self.query_primary_identity(&primary_host)?;

        let action = if !self.has_database() {
            let empty = std::fs::read_dir(&self.data).map_or(true, |mut d| {
                !d.any(|e| {
                    e.ok()
                        .is_some_and(|e| !e.file_name().to_string_lossy().starts_with("legion-"))
                })
            });
            if !empty {
                return Err(Fail::code(
                    spi::DIVERGED,
                    format!("{} holds files but no database", self.data.display()),
                ));
            }
            self.seed_replica(&primary_host, &primary_id)?;
            if self.req.reclone {
                "recloned"
            } else {
                "cloned"
            }
        } else {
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
                        "cluster identity mismatch (local {local_cluster}, primary {})",
                        primary_id.cluster_id
                    ),
                ));
            }
            let local_gtids = match seeded_gtids {
                Some(s) => s,
                None => self.offline_gtids(),
            };
            let errant = local_gtids.errant_against(&primary_id.gtid_binlog_state);
            if !errant.is_empty() {
                let list = errant
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ");
                return Err(Fail::code(
                    spi::DIVERGED,
                    format!(
                        "this member has errant GTIDs not on primary {}: {list}",
                        primary.member
                    ),
                ));
            }
            let missing_purged = local_gtids.missing_purged(&primary_id.gtid_purged);
            if !missing_purged.is_empty() {
                let list = missing_purged
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ");
                return Err(Fail::code(
                    spi::DIVERGED,
                    format!(
                        "primary {} already purged GTIDs needed by this replica: {list}",
                        primary.member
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
        let scalar = self.mariadb_local(SCALAR_STATUS_SQL)?;
        let line = scalar.lines().next().unwrap_or("");
        let is_ro = line
            .split('\t')
            .next()
            .is_some_and(|c| c == "1" || c.eq_ignore_ascii_case("ON"));
        let slave_out = if is_ro {
            Some(self.mariadb_local_vertical("SHOW SLAVE STATUS")?)
        } else {
            None
        };
        let parsed = parse_status(line, slave_out.as_deref(), &self.req.topology.members)?;
        let mut s = parsed.status;
        if parsed.term > 0 {
            self.record_epoch(parsed.term);
        }
        if self.req.archive {
            let spool = spool_dir(&self.data);
            let epoch = parsed.term.max(self.req.epoch);
            let _ = archive_binlogs(&self.data, &spool, parsed.server_id, epoch, false);
            s.spool = Some(spool_of(&self.data));
        }
        Ok(s)
    }

    fn is_read_only(&mut self) -> R<bool> {
        let out = self.mariadb_local("SELECT @@global.read_only")?;
        let v = out.trim();
        Ok(v == "1" || v.eq_ignore_ascii_case("ON"))
    }

    fn promote(&mut self) -> R<Value> {
        if !self.is_me(self.req.topology.primary.as_ref()) {
            return Err(Fail::new("promote: the topology names another primary"));
        }
        if self.is_read_only()? {
            // Stop the IO thread first, then wait for the SQL thread to apply
            // every GTID already received into the relay log so zero semi-sync
            // acknowledged transactions are lost.
            self.mariadb_local("STOP SLAVE IO_THREAD")?;
            let slave_out = self.mariadb_local_vertical("SHOW SLAVE STATUS")?;
            let kv = parse_vertical(&slave_out);
            if let Some(io_pos) = kv
                .get("Gtid_IO_Pos")
                .map(|s| s.trim())
                .filter(|s| !s.is_empty() && *s != "NULL")
            {
                let waited = self.mariadb_local(&format!(
                    "SELECT MASTER_GTID_WAIT({}, 45)",
                    sql_literal(io_pos)
                ))?;
                if waited.trim() != "0" {
                    return Err(Fail::code(
                        spi::RETRY,
                        "relay log did not finish applying within 45 s",
                    ));
                }
            }
            self.mariadb_local(
                "STOP SLAVE; RESET SLAVE ALL; \
                 SET GLOBAL rpl_semi_sync_slave_enabled = OFF; \
                 SET GLOBAL rpl_semi_sync_master_enabled = OFF; \
                 SET GLOBAL read_only = OFF;",
            )?;
        }
        let _ = std::fs::remove_file(self.data.join(REPLICA_SIGNAL));
        self.ensure_epoch()?;
        self.configure_files(false)?;
        self.configure_primary()?;
        let st = self.status()?;
        Ok(json!({ "position": st.position }))
    }

    fn configure(&mut self) -> R<Value> {
        let is_ro = self.is_read_only()?;
        let primary = self.req.topology.primary.clone();
        if self.is_me(primary.as_ref()) {
            if is_ro {
                return Err(Fail::new(
                    "named primary but not promoted: promote it first",
                ));
            }
            self.configure_files(false)?;
            self.configure_primary()?;
        } else if !is_ro {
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

    fn ensure_epoch(&mut self) -> R<()> {
        let current: u64 = self
            .mariadb_local("SELECT COALESCE((SELECT MAX(epoch) FROM _legion.epoch), 0)")?
            .trim()
            .parse()
            .unwrap_or(0);
        if current < self.req.epoch {
            // Temporarily disable semi-sync wait so writing the new epoch
            // never blocks before replicas reconnect to this primary.
            self.mariadb_local(&format!(
                "SET GLOBAL rpl_semi_sync_master_enabled = OFF; \
                 INSERT IGNORE INTO _legion.epoch (epoch) VALUES ({});",
                self.req.epoch
            ))?;
        }
        self.record_epoch(self.req.epoch.max(current));
        Ok(())
    }

    fn configure_primary(&mut self) -> R<()> {
        let repl_pw = self.repl_password()?;
        let fp = fingerprint(&[&self.o.replication_user, &repl_pw]);
        let old_fp = std::fs::read_to_string(self.data.join(REPL_USER_FINGERPRINT)).ok();
        if old_fp.as_deref() != Some(fp.as_str()) {
            let ru = sql_literal(&self.o.replication_user);
            let rp = sql_literal(&repl_pw);
            self.mariadb_local(&format!(
                "SET SESSION sql_log_bin = 0; \
                 CREATE USER IF NOT EXISTS {ru}@'%' IDENTIFIED BY {rp}; \
                 ALTER USER {ru}@'%' IDENTIFIED BY {rp}; \
                 GRANT REPLICATION SLAVE, REPLICATION CLIENT, RELOAD, SELECT, SHOW VIEW, TRIGGER, EVENT, LOCK TABLES ON *.* TO {ru}@'%'; \
                 FLUSH PRIVILEGES;"
            ))?;
            let _ = self.write(REPL_USER_FINGERPRINT, &fp, false);
        }

        self.ensure_epoch()?;

        let sync_count = sync_target(&self.req);
        if sync_count > 1 {
            return Err(Fail::new(format!(
                "MariaDB native semi-synchronous replication waits for 1 replica (requested synchronous: {sync_count})"
            )));
        }

        let semi_on = if sync_count > 0 { "ON" } else { "OFF" };
        let mut sql = format!(
            "SET GLOBAL binlog_expire_logs_seconds = {}; \
             SET GLOBAL rpl_semi_sync_master_wait_point = AFTER_SYNC; \
             SET GLOBAL rpl_semi_sync_master_timeout = {}; \
             SET GLOBAL rpl_semi_sync_master_wait_no_slave = ON; \
             SET GLOBAL rpl_semi_sync_master_enabled = {semi_on};",
            self.o.binlog_expire_seconds, self.o.semi_sync_timeout_ms
        );
        if self.req.archive {
            sql.push_str(
                " SET GLOBAL event_scheduler = ON; \
                 CREATE EVENT IF NOT EXISTS _legion.rotate_binlog \
                 ON SCHEDULE EVERY 60 SECOND DO FLUSH BINARY LOGS;",
            );
        }
        self.mariadb_local(&sql)?;
        Ok(())
    }

    fn configure_replica(&mut self, primary: &Member) -> R<()> {
        let host = host_of(primary)?;
        let repl_pw = self.repl_password()?;
        let want_semi = sync_target(&self.req) > 0;
        let fp = fingerprint(&[
            &host,
            &self.o.port.to_string(),
            &self.o.replication_user,
            &repl_pw,
        ]);
        let old_fp = std::fs::read_to_string(self.data.join(REPL_SOURCE_FINGERPRINT)).ok();

        let scalar = self.mariadb_local(SCALAR_STATUS_SQL)?;
        let line = scalar.lines().next().unwrap_or("");
        let slave_out = self.mariadb_local_vertical("SHOW SLAVE STATUS")?;
        let kv = parse_vertical(&slave_out);
        let parsed = parse_status(line, Some(&slave_out), &self.req.topology.members)?;

        let cur_host = kv.get("Master_Host").map(|s| strip_brackets(s.trim()));
        let cur_port = kv.get("Master_Port").and_then(|s| s.parse::<u16>().ok());
        let same_source = parsed.status.streaming
            && cur_host.is_some_and(|h| h.eq_ignore_ascii_case(&host))
            && cur_port == Some(self.o.port)
            && old_fp.as_deref() == Some(fp.as_str());

        if same_source {
            if want_semi != parsed.status.synchronous {
                let flag = if want_semi { "ON" } else { "OFF" };
                self.mariadb_local(&format!(
                    "SET GLOBAL rpl_semi_sync_slave_enabled = {flag}; \
                     STOP SLAVE IO_THREAD; START SLAVE IO_THREAD;"
                ))?;
            }
            return Ok(());
        }

        let flag = if want_semi { "ON" } else { "OFF" };
        // If this member was previously a primary (gtid_current_pos ahead of
        // gtid_slave_pos), advance gtid_slave_pos to gtid_current_pos before
        // starting MASTER_USE_GTID=slave_pos so MariaDB resumes from its exact
        // committed position without replaying its own prior transactions.
        let sync_slave_pos = if parsed.gtid_current_pos.offset() > parsed.gtid_slave_pos.offset() {
            "SET GLOBAL gtid_slave_pos = @@global.gtid_current_pos; "
        } else {
            ""
        };

        let sql = format!(
            "STOP SLAVE; \
             {sync_slave_pos}\
             SET GLOBAL rpl_semi_sync_slave_enabled = {flag}; \
             CHANGE MASTER TO \
             MASTER_HOST = {}, \
             MASTER_PORT = {}, \
             MASTER_USER = {}, \
             MASTER_PASSWORD = {}, \
             MASTER_USE_GTID = slave_pos; \
             START SLAVE;",
            sql_literal(&host),
            self.o.port,
            sql_literal(&self.o.replication_user),
            sql_literal(&repl_pw),
        );
        self.mariadb_local(&sql)?;
        let _ = self.write(REPL_SOURCE_FINGERPRINT, &fp, false);
        Ok(())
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
        match probe {
            Probe::Write(k) => {
                self.mariadb_local(&format!(
                    "INSERT INTO {}.probe (k, v) VALUES ({}, 1) \
                     ON DUPLICATE KEY UPDATE v = 1",
                    sql_ident("_legion"),
                    sql_literal(&k)
                ))?;
                Ok(Probed { found: true })
            }
            Probe::Read(k) => {
                let out = self.mariadb_local(&format!(
                    "SELECT COUNT(*) FROM _legion.probe WHERE k = {}",
                    sql_literal(&k)
                ))?;
                let found = out.trim().parse::<u64>().unwrap_or(0) > 0;
                Ok(Probed { found })
            }
        }
    }
}

#[cfg(test)]
mod tests;
