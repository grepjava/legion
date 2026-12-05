use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::*;
use crate::gtid::{GtidSet, offline_binlog_gtids, offline_relay_gtids, scan_binlog};
use legion_api::replication::spi::{ServiceRef, Synchronous, Topology};

const UUID_0: &str = "3e11fa47-71ca-11e1-9e33-c80aa9429560";
const UUID_1: &str = "3e11fa47-71ca-11e1-9e33-c80aa9429561";
const UUID_0_BYTES: [u8; 16] = [
    0x3e, 0x11, 0xfa, 0x47, 0x71, 0xca, 0x11, 0xe1, 0x9e, 0x33, 0xc8, 0x0a, 0xa9, 0x42, 0x95, 0x60,
];
const UUID_1_BYTES: [u8; 16] = [
    0x3e, 0x11, 0xfa, 0x47, 0x71, 0xca, 0x11, 0xe1, 0x9e, 0x33, 0xc8, 0x0a, 0xa9, 0x42, 0x95, 0x61,
];

/// A dummy child process for [`Fake`].
struct FakeChild {
    exited: Arc<AtomicBool>,
}

impl Child for FakeChild {
    fn try_exited(&mut self) -> R<Option<bool>> {
        if self.exited.load(Ordering::SeqCst) {
            Ok(Some(true))
        } else {
            Ok(None)
        }
    }

    fn kill(&mut self) {
        self.exited.store(true, Ordering::SeqCst);
    }
}

struct PipedCall {
    left_prog: String,
    left_args: Vec<String>,
    left_env: Vec<(String, String)>,
    right_prog: String,
    #[allow(dead_code)]
    right_args: Vec<String>,
}

/// A host whose commands answer from a script, recording everything run.
#[derive(Default)]
struct Fake {
    ran: Vec<(String, Vec<String>, Option<String>)>,
    spawned: Vec<(String, Vec<String>)>,
    children: Vec<Arc<AtomicBool>>,
    piped: Vec<PipedCall>,
    polled: Vec<String>,
    answers: Vec<(String, Output)>,
    env: Vec<(String, String)>,
}

impl Fake {
    fn on(&mut self, key: &str, ok: bool, stdout: &str, stderr: &str) {
        self.answers.push((
            key.into(),
            Output {
                ok,
                stdout: stdout.into(),
                stderr: stderr.into(),
            },
        ));
    }

    fn line(p: &str, args: &[String]) -> String {
        format!("{p} {}", args.join(" "))
    }

    fn ran(&self, key: &str) -> bool {
        self.ran
            .iter()
            .any(|(p, a, _)| Self::line(p, a).contains(key))
    }

    fn answer(&self, line: &str) -> Output {
        self.answers
            .iter()
            .find(|(k, _)| line.contains(k.as_str()))
            .map(|(_, o)| o.clone())
            .unwrap_or(Output {
                ok: true,
                ..Default::default()
            })
    }
}

impl Host for Fake {
    fn run(
        &mut self,
        program: &str,
        args: &[String],
        _env: &[(&str, String)],
        stdin: Option<&str>,
        _deadline: i64,
    ) -> R<Output> {
        self.ran
            .push((program.into(), args.to_vec(), stdin.map(str::to_owned)));
        if program == "mysqladmin" && args.iter().any(|a| a == "shutdown") {
            for c in &self.children {
                c.store(true, Ordering::SeqCst);
            }
        }
        let line = Self::line(program, args);
        Ok(self.answer(&line))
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
        if let Some((p, _)) = poll {
            self.polled.push(p.into());
        }
        self.run(program, args, env, stdin, deadline)
    }

    fn spawn(
        &mut self,
        program: &str,
        args: &[String],
        _env: &[(&str, String)],
    ) -> R<Box<dyn Child>> {
        self.spawned.push((program.into(), args.to_vec()));
        let exited = Arc::new(AtomicBool::new(false));
        self.children.push(exited.clone());
        Ok(Box::new(FakeChild { exited }))
    }

    fn run_pipe(
        &mut self,
        left: (&str, &[String], &[(&str, String)]),
        right: (&str, &[String], &[(&str, String)]),
        _deadline: i64,
    ) -> R<Output> {
        self.piped.push(PipedCall {
            left_prog: left.0.into(),
            left_args: left.1.to_vec(),
            left_env: left
                .2
                .iter()
                .map(|(k, v)| ((*k).into(), v.clone()))
                .collect(),
            right_prog: right.0.into(),
            right_args: right.1.to_vec(),
        });
        let line = format!(
            "{} | {}",
            Self::line(left.0, left.1),
            Self::line(right.0, right.1)
        );
        Ok(self.answer(&line))
    }

    fn env(&self, key: &str) -> Option<String> {
        self.env
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.clone())
    }
}

fn member(n: u32) -> Member {
    Member {
        member: format!("mysql-{n}"),
        ordinal: n,
        address: format!("10.200.{n}.9"),
        dns: format!("mysql-{n}.mysql.data"),
    }
}

struct Setup {
    _dir: tempfile::TempDir,
    data: PathBuf,
    secret: PathBuf,
    admin_secret: PathBuf,
}

fn setup() -> Setup {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir(&data).unwrap();
    let secret = dir.path().join("repl-pw");
    std::fs::write(&secret, "s3cr\\'\"t\n").unwrap();
    let admin_secret = dir.path().join("admin-pw");
    std::fs::write(&admin_secret, "adm1n-pw\n").unwrap();
    Setup {
        data,
        secret,
        admin_secret,
        _dir: dir,
    }
}

fn fwd(p: &Path) -> String {
    p.display().to_string().replace('\\', "/")
}

fn usable(s: &Setup) -> bool {
    plain("datadir", &fwd(&s.data)).is_ok()
}

fn make_db(data: &Path) {
    std::fs::write(data.join("mysql.ibd"), "dd").unwrap();
    std::fs::write(data.join("ibdata1"), "sys").unwrap();
}

fn request(s: &Setup, me: u32, primary: Option<u32>, role: Option<Role>) -> String {
    let mut options = serde_json::Map::new();
    options.insert("datadir".into(), json!(fwd(&s.data)));
    options.insert("replicationPasswordFile".into(), json!(fwd(&s.secret)));
    let r = Request {
        spi_version: "1".into(),
        operation: String::new(),
        deadline: i64::MAX,
        service: ServiceRef {
            namespace: "data".into(),
            name: "mysql".into(),
        },
        epoch: 2,
        me: member(me),
        topology: Topology {
            primary: primary.map(member),
            members: (0..3).map(member).collect(),
            synchronous: Some(Synchronous {
                count: 1,
                members: vec!["mysql-1".into(), "mysql-2".into()],
            }),
        },
        options,
        role,
        reclone: false,
        seeded: false,
        probe: None,
        archive: false,
        restore: None,
    };
    serde_json::to_string(&r).unwrap()
}

/// Builds a synthetic MySQL v4 binary log file containing an optional
/// `PREVIOUS_GTIDS_LOG_EVENT` and a list of `GTID_LOG_EVENT`s plus dummy
/// row events with CRC32 trailers.
type PrevEntry<'a> = ([u8; 16], &'a [(u64, u64)]);

fn build_binlog(prev: &[PrevEntry<'_>], gtids: &[([u8; 16], u64)]) -> Vec<u8> {
    let mut buf = Vec::new();
    buf.extend_from_slice(&[0xfe, 0x62, 0x69, 0x6e]); // \xfe"bin"

    let push_event = |buf: &mut Vec<u8>, ev_type: u8, payload: &[u8]| {
        let total_len = (19 + payload.len() + 4) as u32; // +4 CRC32
        buf.extend_from_slice(&0u32.to_le_bytes()); // timestamp
        buf.push(ev_type);
        buf.extend_from_slice(&1u32.to_le_bytes()); // server_id
        buf.extend_from_slice(&total_len.to_le_bytes());
        buf.extend_from_slice(&(buf.len() as u32 + total_len).to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes()); // flags
        buf.extend_from_slice(payload);
        buf.extend_from_slice(&[0xde, 0xad, 0xbe, 0xef]); // dummy crc32
    };

    // Format_description_log_event (type 15)
    push_event(&mut buf, 15, &[0u8; 40]);

    if !prev.is_empty() {
        let mut p = Vec::new();
        p.extend_from_slice(&(prev.len() as u64).to_le_bytes());
        for (uuid, intervals) in prev {
            p.extend_from_slice(uuid);
            p.extend_from_slice(&(intervals.len() as u64).to_le_bytes());
            for &(start, end_incl) in *intervals {
                p.extend_from_slice(&start.to_le_bytes());
                p.extend_from_slice(&(end_incl + 1).to_le_bytes()); // exclusive end
            }
        }
        push_event(&mut buf, 35, &p);
    }

    for &(uuid, gno) in gtids {
        let mut p = Vec::new();
        p.push(0); // gtid_flags
        p.extend_from_slice(&uuid);
        p.extend_from_slice(&gno.to_le_bytes());
        push_event(&mut buf, 33, &p);
        // Dummy WRITE_ROWS event (type 30) that scanner must seek past.
        push_event(&mut buf, 30, &[0xaa; 64]);
    }
    buf
}

#[test]
fn describe_advertises_mysql_spi_1_and_capabilities() {
    let v: Value =
        serde_json::from_str(&handle("describe", "", &mut Fake::default()).unwrap()).unwrap();
    assert_eq!(v["spiVersions"], json!(["1"]));
    assert_eq!(v["database"], "mysql");
    assert_eq!(v["capabilities"]["synchronous"], true);
    assert_eq!(v["capabilities"]["readableReplicas"], true);
    assert_eq!(v["capabilities"]["rewind"], false);
    assert_eq!(v["capabilities"]["seedFromSnapshot"], true);
    assert_eq!(v["capabilities"]["probe"], true);
    assert_eq!(v["capabilities"]["archive"], true);
    assert_eq!(v["capabilities"]["restore"], true);
}

#[test]
fn gtid_sets_parse_merge_count_union_and_subtract() {
    let a = GtidSet::parse(&format!("{UUID_0}:1-5:6-10,\n{UUID_1}:1:3-5")).unwrap();
    assert_eq!(a.count(), 14);
    assert_eq!(a.to_string(), format!("{UUID_0}:1-10,{UUID_1}:1:3-5"));

    let b = GtidSet::parse(&format!("{UUID_0}:1-8,{UUID_1}:1-4")).unwrap();
    assert_eq!(a.union(&b).count(), 15); // UUID_0:1-10 (10) + UUID_1:1-5 (5)
    assert_eq!(
        a.subtract(&b).to_string(),
        format!("{UUID_0}:9-10,{UUID_1}:5")
    );
    assert_eq!(b.subtract(&a).to_string(), format!("{UUID_1}:2"));

    // Tagged GTIDs (MySQL 8.3+)
    let tagged = GtidSet::parse(&format!("{UUID_0}:app:1-3:5")).unwrap();
    assert_eq!(tagged.count(), 4);
    assert_eq!(tagged.to_string(), format!("{UUID_0}:app:1-3:5"));

    assert!(GtidSet::parse("").unwrap().is_empty());
    assert!(GtidSet::parse("not-a-uuid:1-5").is_err());
    assert!(GtidSet::parse(&format!("{UUID_0}:10-5")).is_err());
}

#[test]
fn binlog_scanner_reads_previous_gtids_and_events_offline() {
    let dir = tempfile::tempdir().unwrap();
    let b1 = build_binlog(&[], &[(UUID_0_BYTES, 1), (UUID_0_BYTES, 2)]);
    let mut b2 = build_binlog(
        &[(UUID_0_BYTES, &[(1, 2)])],
        &[(UUID_0_BYTES, 3), (UUID_1_BYTES, 1)],
    );
    // Append a truncated tail as a crashed server might leave.
    b2.extend_from_slice(&[0u8; 10]);

    std::fs::write(dir.path().join("legion-bin.000001"), &b1).unwrap();
    std::fs::write(dir.path().join("legion-bin.000002"), &b2).unwrap();
    std::fs::write(
        dir.path().join(BINLOG_INDEX),
        "./legion-bin.000001\n./legion-bin.000002\n",
    )
    .unwrap();

    let (saw_prev, set) = scan_binlog(&dir.path().join("legion-bin.000002")).unwrap();
    assert!(saw_prev);
    assert_eq!(set.count(), 4);
    assert_eq!(set.to_string(), format!("{UUID_0}:1-3,{UUID_1}:1"));

    let offline = offline_binlog_gtids(dir.path(), BINLOG_INDEX)
        .unwrap()
        .unwrap();
    assert_eq!(offline, set);

    // Relay logs add received-not-yet-applied transactions.
    let relay = build_binlog(&[], &[(UUID_1_BYTES, 2), (UUID_1_BYTES, 3)]);
    std::fs::write(dir.path().join("legion-relay-bin.000001"), &relay).unwrap();
    std::fs::write(
        dir.path().join(RELAY_LOG_INDEX),
        "./legion-relay-bin.000001\n",
    )
    .unwrap();
    let r = offline_relay_gtids(dir.path(), RELAY_LOG_INDEX);
    assert_eq!(r.to_string(), format!("{UUID_1}:2-3"));
    assert_eq!(offline.union(&r).count(), 6);
}

#[test]
fn a_new_primary_is_initialized_configured_and_idempotent() {
    let s = setup();
    if !usable(&s) {
        return;
    }
    let mut req: Request =
        serde_json::from_str(&request(&s, 0, Some(0), Some(Role::Primary))).unwrap();
    req.options
        .insert("adminPasswordFile".into(), json!(fwd(&s.admin_secret)));
    let req_str = serde_json::to_string(&req).unwrap();

    let mut h = Fake::default();
    let out = handle("prepare", &req_str, &mut h).unwrap();
    assert!(out.contains("initialized"), "{out}");
    assert!(h.ran("mysqld --no-defaults"));
    assert!(h.ran("--initialize-insecure"));
    assert!(h.ran("--init-file="));
    assert!(
        !s.data.join(".legion-init.sql").exists(),
        "init SQL with credentials is removed after init"
    );

    let c = std::fs::read_to_string(s.data.join(CONF)).unwrap();
    assert!(c.contains("gtid-mode = ON"), "{c}");
    assert!(c.contains("enforce-gtid-consistency = ON"), "{c}");
    assert!(c.contains("server-id = 1"), "{c}");
    assert!(c.contains("report-host = mysql-0"), "{c}");
    assert!(c.contains("read-only = OFF"), "{c}");
    assert!(c.contains("super-read-only = OFF"), "{c}");
    assert!(c.contains("plugin-load-add = mysql_clone.so"), "{c}");
    assert!(c.contains("rpl_semi_sync_source=semisync_source.so"), "{c}");
    assert!(
        c.contains("loose-rpl-semi-sync-source-wait-point = AFTER_SYNC"),
        "{c}"
    );

    let main = std::fs::read_to_string(s.data.join("my.cnf")).unwrap();
    assert_eq!(main.matches("!include ").count(), 1);
    let client = std::fs::read_to_string(s.data.join(CLIENT_CNF)).unwrap();
    assert!(client.contains("adm1n-pw"), "{client}");

    // Existing database, previously a replica: keeps replica signal and
    // starts read-only so Legion calls `promote`.
    make_db(&s.data);
    std::fs::write(s.data.join(REPLICA_SIGNAL), "").unwrap();
    let mut h = Fake::default();
    let out = handle("prepare", &req_str, &mut h).unwrap();
    assert!(out.contains("\"none\""), "{out}");
    assert!(!h.ran("--initialize-insecure"));
    assert!(s.data.join(REPLICA_SIGNAL).exists());
    let c = std::fs::read_to_string(s.data.join(CONF)).unwrap();
    assert!(c.contains("read-only = ON"), "{c}");
    assert!(c.contains("super-read-only = ON"), "{c}");
    let main = std::fs::read_to_string(s.data.join("my.cnf")).unwrap();
    assert_eq!(main.matches("!include ").count(), 1);
}

#[test]
fn a_primary_refuses_non_empty_directory_without_database() {
    let s = setup();
    if !usable(&s) {
        return;
    }
    std::fs::write(s.data.join("stray"), "x").unwrap();
    let e = handle(
        "prepare",
        &request(&s, 0, Some(0), Some(Role::Primary)),
        &mut Fake::default(),
    )
    .unwrap_err();
    assert_eq!(e.code, spi::DIVERGED);
}

#[test]
fn a_waiting_replica_reports_offline_position_from_binlogs_and_relay_logs() {
    let s = setup();
    if !usable(&s) {
        return;
    }
    // Empty datadir: waits with no position.
    let e = handle(
        "prepare",
        &request(&s, 1, None, Some(Role::Replica)),
        &mut Fake::default(),
    )
    .unwrap_err();
    assert_eq!((e.code, e.position), (spi::RETRY, None));

    // Initialized DB with epoch 2, 3 executed GTIDs and 2 received relay GTIDs.
    make_db(&s.data);
    std::fs::write(s.data.join(EPOCH_FILE), "2\n").unwrap();
    let b = build_binlog(&[(UUID_0_BYTES, &[(1, 2)])], &[(UUID_0_BYTES, 3)]);
    let r = build_binlog(&[], &[(UUID_0_BYTES, 4), (UUID_0_BYTES, 5)]);
    std::fs::write(s.data.join("legion-bin.000001"), &b).unwrap();
    std::fs::write(s.data.join(BINLOG_INDEX), "./legion-bin.000001\n").unwrap();
    std::fs::write(s.data.join("legion-relay-bin.000001"), &r).unwrap();
    std::fs::write(s.data.join(RELAY_LOG_INDEX), "./legion-relay-bin.000001\n").unwrap();

    let e = handle(
        "prepare",
        &request(&s, 1, None, Some(Role::Replica)),
        &mut Fake::default(),
    )
    .unwrap_err();
    assert_eq!(e.code, spi::RETRY);
    assert_eq!(e.position, Some(Position { term: 2, offset: 5 }));
}

#[test]
fn replica_prepare_clones_rejoins_cleanly_detects_divergence_and_reclones() {
    let s = setup();
    if !usable(&s) {
        return;
    }
    let req = request(&s, 1, Some(0), Some(Role::Replica));

    // 1. Primary unreachable -> RETRY.
    let mut h = Fake::default();
    h.on(
        "@@global.server_uuid",
        false,
        "",
        "ERROR 2003 (HY000): Can't connect to MySQL server on '10.200.0.9:3306' (111)",
    );
    assert_eq!(
        handle("prepare", &req, &mut h).unwrap_err().code,
        spi::RETRY
    );

    // 2. Empty directory -> CLONE INSTANCE via ephemeral mysqld.
    let mut h = Fake::default();
    h.on(
        "@@global.server_uuid",
        true,
        &format!("{UUID_0}\t{UUID_0}:1-10\t\tcluster-abc\t2\n"),
        "",
    );
    let out = handle("prepare", &req, &mut h).unwrap();
    assert!(out.contains("cloned"), "{out}");
    assert!(h.ran("--initialize-insecure"));
    assert!(
        h.spawned
            .iter()
            .any(|(p, a)| p == "mysqld" && a.iter().any(|x| x.contains("mysql_clone.so")))
    );
    assert!(h.ran("SET GLOBAL clone_valid_donor_list = '10.200.0.9:3306'"));
    assert!(h.ran("CLONE INSTANCE FROM 'replicator'@'10.200.0.9':3306"));
    assert_eq!(h.polled, ["mysql"]);
    assert!(s.data.join(REPLICA_SIGNAL).exists());
    assert_eq!(
        std::fs::read_to_string(s.data.join(CLONED_GTID))
            .unwrap()
            .trim(),
        format!("{UUID_0}:1-10")
    );
    assert_eq!(
        std::fs::read_to_string(s.data.join(CLUSTER_ID))
            .unwrap()
            .trim(),
        "cluster-abc"
    );
    let c = std::fs::read_to_string(s.data.join(CONF)).unwrap();
    assert!(c.contains("server-id = 2"), "{c}");
    assert!(c.contains("read-only = ON"), "{c}");
    assert!(c.contains("super-read-only = ON"), "{c}");
    assert!(
        c.contains("loose-rpl-semi-sync-replica-enabled = ON"),
        "{c}"
    );

    // 3. Existing database with subset of primary GTIDs (e.g. caught-up old
    //    primary) -> rejoins with action "none" via GTID auto-position!
    make_db(&s.data);
    let b = build_binlog(&[(UUID_0_BYTES, &[(1, 10)])], &[]);
    std::fs::write(s.data.join("legion-bin.000001"), &b).unwrap();
    std::fs::write(s.data.join(BINLOG_INDEX), "./legion-bin.000001\n").unwrap();
    let mut h = Fake::default();
    h.on(
        "@@global.server_uuid",
        true,
        &format!("{UUID_1}\t{UUID_0}:1-10,{UUID_1}:1-5\t\tcluster-abc\t3\n"),
        "",
    );
    let out = handle("prepare", &req, &mut h).unwrap();
    assert!(out.contains("\"none\""), "{out}");
    assert!(!h.ran("CLONE INSTANCE"));

    // 4. Errant GTID on local member not present on primary -> DIVERGED.
    let errant_bin = build_binlog(
        &[(UUID_0_BYTES, &[(1, 10)])],
        &[(UUID_0_BYTES, 11)], // errant tx 11!
    );
    std::fs::write(s.data.join("legion-bin.000001"), &errant_bin).unwrap();
    let mut h = Fake::default();
    h.on(
        "@@global.server_uuid",
        true,
        &format!("{UUID_1}\t{UUID_0}:1-10,{UUID_1}:1-5\t\tcluster-abc\t3\n"),
        "",
    );
    let e = handle("prepare", &req, &mut h).unwrap_err();
    assert_eq!(e.code, spi::DIVERGED);
    assert!(e.message.contains("errant GTIDs"), "{}", e.message);

    // 5. Primary already purged GTIDs this replica needs -> DIVERGED.
    std::fs::write(s.data.join("legion-bin.000001"), &b).unwrap();
    let mut h = Fake::default();
    h.on(
        "@@global.server_uuid",
        true,
        &format!(
            "{UUID_1}\t{UUID_0}:1-10,{UUID_1}:1-50\t{UUID_0}:1-10,{UUID_1}:1-20\tcluster-abc\t3\n"
        ),
        "",
    );
    let e = handle("prepare", &req, &mut h).unwrap_err();
    assert_eq!(e.code, spi::DIVERGED);
    assert!(e.message.contains("purged GTIDs"), "{}", e.message);

    // 6. Different cluster identity -> DIVERGED.
    let mut h = Fake::default();
    h.on(
        "@@global.server_uuid",
        true,
        &format!("{UUID_1}\t{UUID_0}:1-10\t\tother-cluster\t3\n"),
        "",
    );
    let e = handle("prepare", &req, &mut h).unwrap_err();
    assert_eq!(e.code, spi::DIVERGED);
    assert!(e.message.contains("other-cluster"), "{}", e.message);

    // 7. `reclone: true` empties datadir and runs CLONE INSTANCE.
    let mut reclone_req: Request = serde_json::from_str(&req).unwrap();
    reclone_req.reclone = true;
    let mut h = Fake::default();
    h.on(
        "@@global.server_uuid",
        true,
        &format!("{UUID_1}\t{UUID_1}:1-50\t{UUID_1}:1-20\tcluster-abc\t3\n"),
        "",
    );
    let out = handle(
        "prepare",
        &serde_json::to_string(&reclone_req).unwrap(),
        &mut h,
    )
    .unwrap();
    assert!(out.contains("cloned"), "{out}");
    assert!(!s.data.join("legion-bin.000001").exists());
    assert!(h.ran("CLONE INSTANCE"));
}

#[test]
fn cut_short_copy_is_reported_as_diverged() {
    let s = setup();
    if !usable(&s) {
        return;
    }
    // ibdata1 present without mysql.ibd -> cut short.
    std::fs::write(s.data.join("ibdata1"), "partial").unwrap();
    let e = handle(
        "prepare",
        &request(&s, 1, Some(0), Some(Role::Replica)),
        &mut Fake::default(),
    )
    .unwrap_err();
    assert_eq!(e.code, spi::DIVERGED);
    assert!(e.message.contains("cut short"), "{}", e.message);
}

#[test]
fn status_reads_gtid_position_semi_sync_upstream_and_lag() {
    let members: Vec<Member> = (0..3).map(member).collect();
    // Replica with 10 applied and 12 received (2 unapplied in relay log), semi-sync ON.
    let row = format!(
        "1\t1\t2\t{UUID_0}:1-10\t{UUID_0}:1-12\tON\tON\t10.200.0.9\tON\t0\t0.25\t\t\t{UUID_1}\n"
    );
    let r = parse_status(&row, &members).unwrap().status;
    assert_eq!(r.role, Role::Replica);
    assert!(r.healthy);
    assert!(r.streaming);
    assert!(r.synchronous);
    assert_eq!(r.upstream.as_deref(), Some("mysql-0"));
    assert_eq!(
        r.position,
        Some(Position {
            term: 2,
            offset: 12
        })
    );
    assert_eq!(r.lag.as_ref().unwrap().bytes, Some(2));
    assert_eq!(r.lag.as_ref().unwrap().seconds, Some(0.25));

    // Replica with SQL applier error -> unhealthy.
    let bad_row = format!(
        "1\t1\t2\t{UUID_0}:1-10\t{UUID_0}:1-12\tON\tOFF\t10.200.0.9\tOFF\t0\t\t\tDuplicate entry\t{UUID_1}\n"
    );
    let bad = parse_status(&bad_row, &members).unwrap().status;
    assert!(!bad.healthy);
    assert_eq!(bad.detail["sqlError"], "Duplicate entry");

    // Primary with 2 semi-sync clients connected.
    let prow = format!("0\t0\t3\t{UUID_0}:1-10,{UUID_1}:1-5\t\t\t\t\tOFF\t2\t\t\t\t{UUID_1}\n");
    let p = parse_status(&prow, &members).unwrap().status;
    assert_eq!(p.role, Role::Primary);
    assert!(p.healthy);
    assert_eq!(
        p.position,
        Some(Position {
            term: 3,
            offset: 15
        })
    );
    assert!(p.upstream.is_none() && p.lag.is_none());
    assert_eq!(p.detail["semiSyncClients"], 2);

    assert!(parse_status("garbage", &members).is_err());
}

#[test]
fn promote_drains_relay_log_enables_writes_and_is_idempotent() {
    let s = setup();
    if !usable(&s) {
        return;
    }
    std::fs::write(s.data.join(REPLICA_SIGNAL), "").unwrap();
    let req = request(&s, 1, Some(1), None);

    // 1. Replica promoted: waits for RECEIVED_TRANSACTION_SET, stops/resets
    //    replica, disables read_only/super_read_only, inserts epoch 2,
    //    enables semi-sync source.
    let mut h = Fake::default();
    // STATUS_SQL also begins with `SELECT @@global.read_only, @@global.super_read_only`,
    // so register the more specific `@@global.server_uuid` rule first.
    h.on(
        "@@global.server_uuid",
        true,
        &format!("0\t0\t2\t{UUID_0}:1-10,{UUID_1}:1\t\t\t\t\tOFF\t1\t\t\t\t{UUID_1}\n"),
        "",
    );
    h.on(
        "SELECT @@global.read_only, @@global.super_read_only",
        true,
        "1\t1\n",
        "",
    );
    h.on(
        "RECEIVED_TRANSACTION_SET",
        true,
        &format!("{UUID_0}:1-10\n"),
        "",
    );
    h.on("WAIT_FOR_EXECUTED_GTID_SET", true, "0\n", "");
    h.on("MAX(epoch) FROM _legion.epoch", true, "1\n", "");
    h.on("rpl_semi_sync_replica_enabled", true, "ON\n", "");
    h.on("rpl_semi_sync_source_enabled", true, "OFF\n", "");

    let out = handle("promote", &req, &mut h).unwrap();
    assert!(h.ran("STOP REPLICA IO_THREAD"));
    assert!(h.ran(&format!("WAIT_FOR_EXECUTED_GTID_SET('{UUID_0}:1-10', 45)")));
    assert!(h.ran("STOP REPLICA; RESET REPLICA ALL;"));
    assert!(h.ran("SET GLOBAL super_read_only = OFF; SET GLOBAL read_only = OFF;"));
    assert!(h.ran("INSERT IGNORE INTO _legion.epoch (epoch) VALUES (2)"));
    assert!(h.ran("SET GLOBAL rpl_semi_sync_source_wait_for_replica_count = 1"));
    assert!(h.ran("SET GLOBAL rpl_semi_sync_source_enabled = ON"));
    assert!(!s.data.join(REPLICA_SIGNAL).exists());
    assert!(
        out.contains("\"term\":2") && out.contains("\"offset\":\"11\""),
        "{out}"
    );

    // 2. Timed out draining relay log -> RETRY.
    let mut h = Fake::default();
    h.on(
        "SELECT @@global.read_only, @@global.super_read_only",
        true,
        "1\t1\n",
        "",
    );
    h.on(
        "RECEIVED_TRANSACTION_SET",
        true,
        &format!("{UUID_0}:1-10\n"),
        "",
    );
    h.on("WAIT_FOR_EXECUTED_GTID_SET", true, "1\n", "");
    assert_eq!(
        handle("promote", &req, &mut h).unwrap_err().code,
        spi::RETRY
    );

    // 3. Already primary: idempotent, no STOP REPLICA or duplicate epoch insert.
    let mut h = Fake::default();
    h.on(
        "@@global.server_uuid",
        true,
        &format!("0\t0\t2\t{UUID_0}:1-10,{UUID_1}:1\t\t\t\t\tOFF\t1\t\t\t\t{UUID_1}\n"),
        "",
    );
    h.on(
        "SELECT @@global.read_only, @@global.super_read_only",
        true,
        "0\t0\n",
        "",
    );
    h.on("MAX(epoch) FROM _legion.epoch", true, "2\n", "");
    h.on("rpl_semi_sync_replica_enabled", true, "OFF\n", "");
    h.on("rpl_semi_sync_source_enabled", true, "ON\n", "");
    handle("promote", &req, &mut h).unwrap();
    assert!(!h.ran("STOP REPLICA"));
    assert!(!h.ran("INSERT IGNORE INTO _legion.epoch"));

    // 4. Not the named primary -> refused.
    assert!(
        handle(
            "promote",
            &request(&s, 1, Some(0), None),
            &mut Fake::default()
        )
        .is_err()
    );
}

#[test]
fn configure_manages_semisync_gtid_autoposition_and_restart_on_demotion() {
    let s = setup();
    if !usable(&s) {
        return;
    }

    // 1. Primary with synchronous count 1 -> enables AFTER_SYNC semi-sync.
    let mut h = Fake::default();
    h.on(
        "SELECT @@global.read_only, @@global.super_read_only",
        true,
        "0\t0\n",
        "",
    );
    h.on("MAX(epoch) FROM _legion.epoch", true, "2\n", "");
    h.on("rpl_semi_sync_replica_enabled", true, "OFF\n", "");
    h.on("rpl_semi_sync_source_enabled", true, "OFF\n", "");
    handle("configure", &request(&s, 0, Some(0), None), &mut h).unwrap();
    assert!(h.ran("SET GLOBAL rpl_semi_sync_source_wait_point = AFTER_SYNC"));
    assert!(h.ran("SET GLOBAL rpl_semi_sync_source_wait_for_replica_count = 1"));
    assert!(h.ran("SET GLOBAL rpl_semi_sync_source_enabled = ON"));

    // 2. Primary with no synchronous replicas -> disables semi-sync.
    let mut async_req: Request = serde_json::from_str(&request(&s, 0, Some(0), None)).unwrap();
    async_req.topology.synchronous = None;
    let mut h = Fake::default();
    h.on(
        "SELECT @@global.read_only, @@global.super_read_only",
        true,
        "0\t0\n",
        "",
    );
    h.on("MAX(epoch) FROM _legion.epoch", true, "2\n", "");
    h.on("rpl_semi_sync_replica_enabled", true, "OFF\n", "");
    h.on("rpl_semi_sync_source_enabled", true, "ON\n", "");
    handle(
        "configure",
        &serde_json::to_string(&async_req).unwrap(),
        &mut h,
    )
    .unwrap();
    assert!(h.ran("SET GLOBAL rpl_semi_sync_source_enabled = OFF"));
    assert!(!h.ran("CREATE USER"), "unchanged credentials skip DDL");

    // 3. Primary told another member leads -> RESTART.
    let mut h = Fake::default();
    h.on(
        "SELECT @@global.read_only, @@global.super_read_only",
        true,
        "0\t0\n",
        "",
    );
    let e = handle("configure", &request(&s, 0, Some(1), None), &mut h).unwrap_err();
    assert_eq!(e.code, spi::RESTART);

    // 4. Replica pointed at primary -> CHANGE REPLICATION SOURCE TO with
    //    SOURCE_AUTO_POSITION = 1 and START REPLICA.
    let mut h = Fake::default();
    h.on(
        "SELECT @@global.read_only, @@global.super_read_only",
        true,
        "1\t1\n",
        "",
    );
    h.on("rpl_semi_sync_source_enabled", true, "OFF\n", "");
    h.on("rpl_semi_sync_replica_enabled", true, "ON\n", "");
    h.on(
        "replication_connection_configuration",
        true,
        "\t0\t\t0\tOFF\tOFF\tOFF\n",
        "",
    );
    handle("configure", &request(&s, 2, Some(1), None), &mut h).unwrap();
    assert!(h.ran("CHANGE REPLICATION SOURCE TO"));
    assert!(h.ran("SOURCE_HOST = '10.200.1.9'"));
    assert!(h.ran("SOURCE_AUTO_POSITION = 1"));
    assert!(h.ran("GET_SOURCE_PUBLIC_KEY = 1"));
    assert!(h.ran("START REPLICA;"));

    // 5. Repeated configure on replica already streaming from same primary
    //    with semi-sync active: zero disruption!
    let mut h = Fake::default();
    h.on(
        "SELECT @@global.read_only, @@global.super_read_only",
        true,
        "1\t1\n",
        "",
    );
    h.on("rpl_semi_sync_source_enabled", true, "OFF\n", "");
    h.on("rpl_semi_sync_replica_enabled", true, "ON\n", "");
    h.on(
        "replication_connection_configuration",
        true,
        "10.200.1.9\t3306\treplicator\t1\tON\tON\tON\n",
        "",
    );
    handle("configure", &request(&s, 2, Some(1), None), &mut h).unwrap();
    assert!(!h.ran("STOP REPLICA"));
    assert!(!h.ran("CHANGE REPLICATION SOURCE"));

    // 6. Replica streaming from same primary, synchronous requested, but
    //    semi-sync not yet active (e.g. primary just enabled it): bounces
    //    IO_THREAD to re-handshake without running CHANGE REPLICATION SOURCE.
    let mut h = Fake::default();
    h.on(
        "SELECT @@global.read_only, @@global.super_read_only",
        true,
        "1\t1\n",
        "",
    );
    h.on("rpl_semi_sync_source_enabled", true, "OFF\n", "");
    h.on("rpl_semi_sync_replica_enabled", true, "ON\n", "");
    h.on(
        "replication_connection_configuration",
        true,
        "10.200.1.9\t3306\treplicator\t1\tON\tON\tOFF\n",
        "",
    );
    handle("configure", &request(&s, 2, Some(1), None), &mut h).unwrap();
    assert!(h.ran("STOP REPLICA IO_THREAD; START REPLICA;"));
    assert!(!h.ran("CHANGE REPLICATION SOURCE"));

    // 7. Password rotation on replica triggers CHANGE REPLICATION SOURCE TO.
    std::fs::write(&s.secret, "rotated-pw\n").unwrap();
    let mut h = Fake::default();
    h.on(
        "SELECT @@global.read_only, @@global.super_read_only",
        true,
        "1\t1\n",
        "",
    );
    h.on("rpl_semi_sync_source_enabled", true, "OFF\n", "");
    h.on("rpl_semi_sync_replica_enabled", true, "ON\n", "");
    h.on(
        "replication_connection_configuration",
        true,
        "10.200.1.9\t3306\treplicator\t1\tON\tON\tON\n",
        "",
    );
    handle("configure", &request(&s, 2, Some(1), None), &mut h).unwrap();
    assert!(h.ran("CHANGE REPLICATION SOURCE TO"));
    assert!(h.ran("SOURCE_PASSWORD = 'rotated-pw'"));

    // 8. Primary asked for synchronous replication without semi-sync plugin loaded -> fails.
    let mut h = Fake::default();
    h.on(
        "SELECT @@global.read_only, @@global.super_read_only",
        true,
        "0\t0\n",
        "",
    );
    h.on("MAX(epoch) FROM _legion.epoch", true, "2\n", "");
    h.on("rpl_semi_sync_replica_enabled", true, "", "");
    h.on("rpl_semi_sync_source_enabled", true, "", "");
    let e = handle("configure", &request(&s, 0, Some(0), None), &mut h).unwrap_err();
    assert!(
        e.message
            .contains("rpl_semi_sync_source plugin is not loaded"),
        "{}",
        e.message
    );
}

#[test]
fn probe_writes_and_reads_markers_and_rejects_bad_keys() {
    let s = setup();
    if !usable(&s) {
        return;
    }
    let with = |probe: spi::Probe| {
        let mut r: Request = serde_json::from_str(&request(&s, 0, Some(0), None)).unwrap();
        r.probe = Some(probe);
        serde_json::to_string(&r).unwrap()
    };

    let mut h = Fake::default();
    h.on("information_schema.tables", true, "1\n", "");
    let out = handle("probe", &with(spi::Probe::Write("k-1".into())), &mut h).unwrap();
    assert_eq!(out, r#"{"found":true}"#);
    assert!(h.ran("INSERT IGNORE INTO _legion.probe (k) VALUES ('k-1')"));

    // No table yet -> not found, no SELECT on _legion.probe.
    let mut h = Fake::default();
    h.on("information_schema.tables", true, "0\n", "");
    let out = handle("probe", &with(spi::Probe::Read("k-1".into())), &mut h).unwrap();
    assert_eq!(out, r#"{"found":false}"#);
    assert!(!h.ran("FROM _legion.probe"));

    // Found on replica.
    let mut h = Fake::default();
    h.on("information_schema.tables", true, "1\n", "");
    h.on("FROM _legion.probe WHERE k = 'k-1'", true, "1\n", "");
    let out = handle("probe", &with(spi::Probe::Read("k-1".into())), &mut h).unwrap();
    assert_eq!(out, r#"{"found":true}"#);

    // SQL injection attempt refused.
    let e = handle(
        "probe",
        &with(spi::Probe::Write("x'); DROP".into())),
        &mut Fake::default(),
    )
    .unwrap_err();
    assert!(e.message.contains("bad key"), "{}", e.message);
}

#[test]
fn archive_spools_closed_binlogs_and_reclone_waits_for_unshipped_spool() {
    let s = setup();
    if !usable(&s) {
        return;
    }
    make_db(&s.data);
    std::fs::write(
        s.data.join("auto.cnf"),
        format!("[auto]\nserver-uuid={UUID_0}\n"),
    )
    .unwrap();
    std::fs::write(s.data.join("legion-bin.000001"), b"bin1").unwrap();
    std::fs::write(s.data.join("legion-bin.000002"), b"bin2").unwrap();
    std::fs::write(s.data.join("legion-bin.000003"), b"active").unwrap();
    std::fs::write(
        s.data.join(BINLOG_INDEX),
        "./legion-bin.000001\n./legion-bin.000002\n./legion-bin.000003\n",
    )
    .unwrap();

    // While running (`include_last = false`), only closed binlogs 1 and 2 are spooled.
    let spool = spool_dir(&s.data);
    let n = archive_binlogs(&s.data, &spool, UUID_0, 2, false).unwrap();
    assert_eq!(n, 2);
    let f1 = format!("00000002-{UUID_0}-legion-bin.000001");
    let f2 = format!("00000002-{UUID_0}-legion-bin.000002");
    let f3 = format!("00000002-{UUID_0}-legion-bin.000003");
    assert_eq!(std::fs::read(spool.join(&f1)).unwrap(), b"bin1");
    assert_eq!(std::fs::read(spool.join(&f2)).unwrap(), b"bin2");
    assert!(
        !spool.join(&f3).exists(),
        "active binlog stays out of spool"
    );

    // Repeated call skips already-archived files via `.cursor`.
    std::fs::remove_file(spool.join(&f1)).unwrap();
    std::fs::remove_file(spool.join(&f2)).unwrap();
    assert_eq!(
        archive_binlogs(&s.data, &spool, UUID_0, 2, false).unwrap(),
        0
    );
    assert!(
        !spool.join(&f1).exists(),
        "shipped binlog is not re-spooled"
    );

    // Before reclone with `archive: true`, remaining final binlog (3) is
    // spooled and reclone waits (`retry`) until Legion ships it.
    let mut req: Request =
        serde_json::from_str(&request(&s, 1, Some(0), Some(Role::Replica))).unwrap();
    req.archive = true;
    req.reclone = true;
    let req_str = serde_json::to_string(&req).unwrap();
    let e = handle("prepare", &req_str, &mut Fake::default()).unwrap_err();
    assert_eq!(e.code, spi::RETRY);
    assert!(
        e.message.contains("1 archived binary logs"),
        "{}",
        e.message
    );
    assert!(spool.join(&f3).exists());

    // Once Legion ships f3, reclone proceeds.
    std::fs::remove_file(spool.join(&f3)).unwrap();
    let mut h = Fake::default();
    h.on(
        "@@global.server_uuid",
        true,
        &format!("{UUID_0}\t{UUID_0}:1-20\t\tcluster-abc\t3\n"),
        "",
    );
    let out = handle("prepare", &req_str, &mut h).unwrap();
    assert!(out.contains("cloned"), "{out}");
}

#[test]
fn restore_replays_archived_binlogs_in_utc_once_and_refuses_empty_dir() {
    let s = setup();
    if !usable(&s) {
        return;
    }
    let log_dir = s._dir.path().join("legion_restore");
    std::fs::create_dir(&log_dir).unwrap();
    std::fs::write(log_dir.join("00000001-u-legion-bin.000001"), b"b1").unwrap();
    std::fs::write(log_dir.join("00000002-u-legion-bin.000002"), b"b2").unwrap();
    std::fs::write(log_dir.join("00000002-u-legion-bin.000003.part"), b"half").unwrap();

    let restore = spi::Restore {
        id: "mysql@2026-11-25T10:00:00Z".into(),
        log: fwd(&log_dir),
        to: Some("2026-11-25T10:00:00Z".into()),
    };
    let mut req: Request =
        serde_json::from_str(&request(&s, 0, Some(0), Some(Role::Primary))).unwrap();
    req.restore = Some(restore);
    let req_str = serde_json::to_string(&req).unwrap();

    // No database -> refused, never initialized blank.
    let e = handle("prepare", &req_str, &mut Fake::default()).unwrap_err();
    assert!(e.message.contains("holds no database"), "{}", e.message);
    assert!(!s.data.join("mysql.ibd").exists());

    // Restored backup (of a replica, with auto.cnf and replica signal).
    make_db(&s.data);
    std::fs::write(
        s.data.join("auto.cnf"),
        format!("[auto]\nserver-uuid={UUID_1}\n"),
    )
    .unwrap();
    std::fs::write(s.data.join(REPLICA_SIGNAL), "").unwrap();
    let mut h = Fake::default();
    let out = handle("prepare", &req_str, &mut h).unwrap();
    assert!(out.contains("restored"), "{out}");
    assert!(
        !s.data.join("auto.cnf").exists(),
        "fresh server_uuid on restore"
    );
    assert!(!s.data.join(REPLICA_SIGNAL).exists());
    assert!(h.ran("STOP REPLICA; RESET REPLICA ALL;"));
    assert_eq!(h.piped.len(), 1);
    let call = &h.piped[0];
    assert_eq!(call.left_prog, "mysqlbinlog");
    assert_eq!(call.right_prog, "mysql");
    assert!(call.left_env.contains(&("TZ".into(), "UTC".into())));
    assert!(
        call.left_args
            .contains(&"--stop-datetime=2026-11-25 10:00:00".to_owned())
    );
    assert_eq!(
        call.left_args
            .iter()
            .filter(|a| a.contains("legion-bin."))
            .count(),
        2,
        ".part file skipped: {:?}",
        call.left_args
    );

    // Told the same restore id again -> carries on without replaying again.
    let mut h = Fake::default();
    let out = handle("prepare", &req_str, &mut h).unwrap();
    assert!(out.contains("\"none\""), "{out}");
    assert!(h.piped.is_empty());
}

#[test]
fn helpers_escape_and_format_safely() {
    assert_eq!(server_id(0), 1);
    assert_eq!(server_id(9), 10);
    assert_eq!(sql_literal(r#"a\'b"#), r#"'a\\\'b'"#);
    assert_eq!(cnf_value("a\"b\\c"), "\"a\\\"b\\\\c\"");
    assert_eq!(donor_addr("10.200.0.9", 3306), "10.200.0.9:3306");
    assert_eq!(donor_addr("2001:db8::1", 3306), "[2001:db8::1]:3306");
    assert_eq!(
        mysql_time("2026-11-25T10:00:00.250Z"),
        "2026-11-25 10:00:00"
    );
    assert_eq!(
        format_clone_progress("PAGE COPY\tIn Progress\t419430400\t125829120\n"),
        Some("progress: clone: PAGE COPY 120/400 MiB (30%)".into())
    );
    assert!(identifier("u", "replicator").is_ok());
    assert!(identifier("u", "Robert'); DROP").is_err());
    assert!(plain("x", "/var/db/mysql").is_ok());
    assert!(plain("x", "a b").is_err());
}
#[test]
fn status_with_archive_spools_closed_binlogs_and_reports_spool() {
    let s = setup();
    if !usable(&s) {
        return;
    }
    std::fs::write(s.data.join("legion-bin.000001"), b"closed").unwrap();
    std::fs::write(s.data.join("legion-bin.000002"), b"active").unwrap();
    std::fs::write(
        s.data.join(BINLOG_INDEX),
        "./legion-bin.000001\n./legion-bin.000002\n",
    )
    .unwrap();

    let mut req: Request = serde_json::from_str(&request(&s, 0, Some(0), None)).unwrap();
    req.archive = true;
    let mut h = Fake::default();
    h.on(
        "@@global.server_uuid",
        true,
        &format!("0\t0\t2\t{UUID_0}:1-5\t\t\t\t\tOFF\t1\t\t\t\t{UUID_0}\n"),
        "",
    );
    let out = handle("status", &serde_json::to_string(&req).unwrap(), &mut h).unwrap();
    let st: Status = serde_json::from_str(&out).unwrap();
    assert_eq!(st.role, Role::Primary);
    assert_eq!(
        st.spool.as_deref(),
        Some(format!("{}/{SPOOL}", fwd(&s.data)).as_str())
    );
    let archived = spool_dir(&s.data).join(format!("00000002-{UUID_0}-legion-bin.000001"));
    assert_eq!(std::fs::read(&archived).unwrap(), b"closed");
}

#[test]
fn resolve_program_checks_path_and_falls_back_to_extra_locations() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    let libexec = dir.path().join("libexec");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(&libexec).unwrap();

    let extra_mysqld = libexec.join("mysqld");
    std::fs::write(&extra_mysqld, b"").unwrap();

    // Not on PATH -> falls back to extra location (like /usr/local/libexec/mysqld).
    let empty_path = std::env::join_paths([&bin]).unwrap();
    assert_eq!(
        resolve_program_in("mysqld", Some(&empty_path), &[extra_mysqld.as_path()]),
        extra_mysqld
    );

    // Present on PATH -> prefers PATH.
    let path_mysqld = bin.join("mysqld");
    std::fs::write(&path_mysqld, b"").unwrap();
    assert_eq!(
        resolve_program_in("mysqld", Some(&empty_path), &[extra_mysqld.as_path()]),
        path_mysqld
    );

    // Explicit path is returned untouched.
    assert_eq!(
        resolve_program_in(
            "/custom/mysqld",
            Some(&empty_path),
            &[extra_mysqld.as_path()]
        ),
        PathBuf::from("/custom/mysqld")
    );
}

#[test]
fn seeded_replica_recovers_drops_donor_uuid_and_is_idempotent() {
    let s = setup();
    if !usable(&s) {
        return;
    }
    make_db(&s.data);
    std::fs::write(
        s.data.join("auto.cnf"),
        format!("[auto]\nserver-uuid={UUID_0}\n"),
    )
    .unwrap();
    std::fs::write(s.data.join("mysqld.pid"), "999\n").unwrap();
    std::fs::write(s.data.join("mysql.sock"), "").unwrap();
    std::fs::write(s.data.join(format!("{RELAY_LOG_BASE}.000001")), b"relay").unwrap();
    std::fs::write(s.data.join(RELAY_LOG_INDEX), "./legion-relay-bin.000001\n").unwrap();
    std::fs::create_dir_all(spool_dir(&s.data)).unwrap();
    std::fs::write(
        spool_dir(&s.data).join("00000001-old-legion-bin.000001"),
        b"bin",
    )
    .unwrap();
    // Simulate a chained replica-to-replica seed (donor was mysql-0).
    std::fs::write(s.data.join(SEEDED_MARKER), "mysql-0\n").unwrap();

    let mut req: Request =
        serde_json::from_str(&request(&s, 1, Some(0), Some(Role::Replica))).unwrap();
    req.seeded = true;
    let req_str = serde_json::to_string(&req).unwrap();

    let mut h = Fake::default();
    h.on(
        "@@global.gtid_purged",
        true,
        &format!("{UUID_0}\t{UUID_0}:1-10\t\tcluster-a\t2\n"),
        "",
    );
    h.on("mysqladmin", true, "", "");
    h.on("RESET REPLICA ALL", true, "", "");
    h.on(
        "@@global.gtid_executed",
        true,
        &format!("{UUID_0}:1-8\n"),
        "",
    );

    let out = handle("prepare", &req_str, &mut h).unwrap();
    assert!(out.contains("\"seeded\""), "{out}");
    assert!(
        !h.ran("CLONE INSTANCE"),
        "seeded replica must not run CLONE INSTANCE"
    );
    assert!(
        h.ran("RESET REPLICA ALL"),
        "donor replica channel must be reset"
    );
    assert!(
        h.spawned
            .iter()
            .any(|(p, a)| p == "mysqld" && a.iter().any(|x| x == "--relay-log-recovery=ON")),
        "ephemeral mysqld should crash-recover with relay-log-recovery: {:?}",
        h.spawned
    );
    assert!(
        !s.data.join("auto.cnf").exists(),
        "donor auto.cnf must be removed"
    );
    assert!(!s.data.join("mysqld.pid").exists(), "stale pid removed");
    assert!(!s.data.join("mysql.sock").exists(), "stale sock removed");
    assert!(
        !s.data.join(RELAY_LOG_INDEX).exists(),
        "donor relay log index removed"
    );
    assert!(!spool_dir(&s.data).exists(), "donor spool cleared");
    assert_eq!(
        std::fs::read_to_string(s.data.join(CLONED_GTID))
            .unwrap()
            .trim(),
        format!("{UUID_0}:1-8")
    );
    assert_eq!(
        std::fs::read_to_string(s.data.join(SEEDED_MARKER))
            .unwrap()
            .trim(),
        "mysql-1"
    );
    assert!(s.data.join(REPLICA_SIGNAL).exists());

    // Calling prepare again for the same member is idempotent: no second ephemeral recovery.
    let mut h2 = Fake::default();
    h2.on(
        "@@global.gtid_purged",
        true,
        &format!("{UUID_0}\t{UUID_0}:1-10\t\tcluster-a\t2\n"),
        "",
    );
    let out2 = handle("prepare", &req_str, &mut h2).unwrap();
    assert!(out2.contains("\"none\""), "{out2}");
    assert!(
        h2.spawned.is_empty(),
        "idempotent retry must not spawn mysqld"
    );
}
