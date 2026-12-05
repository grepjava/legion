use std::collections::{BTreeMap, VecDeque};

use legion_api::replication::spi::{
    self, Describe, Member, Position, Probe, Probed, Request, Restore, Role, ServiceRef, Status,
    Synchronous, Topology,
};
use serde_json::{Map, Value, json};
use tempfile::TempDir;

use super::*;
use crate::gtid::{Gtid, GtidState, scan_log_file};

#[derive(Debug, Clone)]
struct RecordedRun {
    program: String,
    args: Vec<String>,
    stdin: Option<String>,
}

struct FakeChild {
    polls: usize,
    exited: Option<bool>,
}

impl Child for FakeChild {
    fn try_exited(&mut self) -> R<Option<bool>> {
        self.polls += 1;
        if self.polls >= 2 {
            self.exited = Some(true);
        }
        Ok(self.exited)
    }

    fn kill(&mut self) {
        self.exited = Some(true);
    }
}

struct FakeHost {
    runs: VecDeque<R<Output>>,
    pipes: VecDeque<R<Output>>,
    recorded_runs: Vec<RecordedRun>,
    recorded_pipes: Vec<(String, Vec<String>, String, Vec<String>)>,
    recorded_pipe_skips: Vec<GtidState>,
    spawns: Vec<(String, Vec<String>)>,
    env: BTreeMap<String, String>,
}

impl FakeHost {
    fn new() -> Self {
        FakeHost {
            runs: VecDeque::new(),
            pipes: VecDeque::new(),
            recorded_runs: Vec::new(),
            recorded_pipes: Vec::new(),
            recorded_pipe_skips: Vec::new(),
            spawns: Vec::new(),
            env: BTreeMap::new(),
        }
    }

    fn push_ok(&mut self, stdout: impl Into<String>) {
        self.runs.push_back(Ok(Output {
            ok: true,
            stdout: stdout.into(),
            stderr: String::new(),
        }));
    }

    fn push_pipe_ok(&mut self) {
        self.pipes.push_back(Ok(Output {
            ok: true,
            stdout: String::new(),
            stderr: String::new(),
        }));
    }
}

impl Host for FakeHost {
    fn run(
        &mut self,
        program: &str,
        args: &[String],
        _env: &[(&str, String)],
        stdin: Option<&str>,
        _deadline: i64,
    ) -> R<Output> {
        self.recorded_runs.push(RecordedRun {
            program: program.to_owned(),
            args: args.to_vec(),
            stdin: stdin.map(ToOwned::to_owned),
        });
        self.runs
            .pop_front()
            .unwrap_or_else(|| Err(Fail::new(format!("unexpected run({program}) in test"))))
    }

    fn spawn(
        &mut self,
        program: &str,
        args: &[String],
        _env: &[(&str, String)],
    ) -> R<Box<dyn Child>> {
        self.spawns.push((program.to_owned(), args.to_vec()));
        Ok(Box::new(FakeChild {
            polls: 0,
            exited: None,
        }))
    }

    fn run_pipe(
        &mut self,
        left: (&str, &[String], &[(&str, String)]),
        right: (&str, &[String], &[(&str, String)]),
        _deadline: i64,
    ) -> R<Output> {
        self.recorded_pipes.push((
            left.0.to_owned(),
            left.1.to_vec(),
            right.0.to_owned(),
            right.1.to_vec(),
        ));
        self.pipes
            .pop_front()
            .unwrap_or_else(|| Err(Fail::new("unexpected run_pipe in test")))
    }

    fn run_pipe_filtered(
        &mut self,
        left: (&str, &[String], &[(&str, String)]),
        right: (&str, &[String], &[(&str, String)]),
        skip_gtids: &GtidState,
        deadline: i64,
    ) -> R<Output> {
        self.recorded_pipe_skips.push(skip_gtids.clone());
        self.run_pipe(left, right, deadline)
    }

    fn env(&self, key: &str) -> Option<String> {
        self.env.get(key).cloned()
    }
}

fn member(ordinal: u32) -> Member {
    Member {
        member: format!("maria-{ordinal}"),
        ordinal,
        address: format!("10.200.0.{}", ordinal + 10),
        dns: format!("maria-{ordinal}.maria.default.legion"),
    }
}

fn base_req(operation: &str, me: u32, primary: Option<u32>, dir: &Path, pw: &Path) -> Request {
    let mut options = Map::new();
    options.insert("datadir".into(), json!(dir.display().to_string()));
    options.insert(
        "replicationPasswordFile".into(),
        json!(pw.display().to_string()),
    );
    Request {
        spi_version: spi::VERSION.into(),
        operation: operation.into(),
        deadline: 0,
        service: ServiceRef {
            namespace: "default".into(),
            name: "maria".into(),
        },
        epoch: 1,
        me: member(me),
        topology: Topology {
            primary: primary.map(member),
            members: vec![member(0), member(1), member(2)],
            synchronous: None,
        },
        options,
        role: None,
        reclone: false,
        seeded: false,
        probe: None,
        archive: false,
        restore: None,
    }
}

fn run_op(req: &Request, h: &mut FakeHost) -> R<Value> {
    let input = serde_json::to_string(req).unwrap();
    let out = handle(&req.operation, &input, h)?;
    Ok(serde_json::from_str(&out).unwrap())
}

fn seed_db_markers(dir: &Path) {
    std::fs::create_dir_all(dir.join("mysql")).unwrap();
    std::fs::write(dir.join("ibdata1"), b"innodb").unwrap();
}

/// Builds a synthetic MariaDB binary log file containing a `GTID_LIST_EVENT`
/// (163) and a list of `GTID_EVENT` (162) records.
fn write_synthetic_binlog(path: &Path, list: &[Gtid], events: &[Gtid]) {
    let mut buf = Vec::new();
    buf.extend_from_slice(&[0xfe, b'b', b'i', b'n']);

    // GTID_LIST_EVENT (163)
    if !list.is_empty() {
        let payload_len = 4 + list.len() * 16;
        let event_size = (19 + payload_len) as u32;
        buf.extend_from_slice(&0u32.to_le_bytes()); // timestamp
        buf.push(163u8); // GTID_LIST_EVENT
        buf.extend_from_slice(&1u32.to_le_bytes()); // server_id
        buf.extend_from_slice(&event_size.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes()); // log_pos
        buf.extend_from_slice(&0u16.to_le_bytes()); // flags
        buf.extend_from_slice(&(list.len() as u32).to_le_bytes());
        for g in list {
            buf.extend_from_slice(&g.domain_id.to_le_bytes());
            buf.extend_from_slice(&g.server_id.to_le_bytes());
            buf.extend_from_slice(&g.seq_no.to_le_bytes());
        }
    }

    // GTID_EVENT (162)
    for g in events {
        let payload_len = 13usize;
        let event_size = (19 + payload_len) as u32;
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.push(162u8); // GTID_EVENT
        buf.extend_from_slice(&g.server_id.to_le_bytes());
        buf.extend_from_slice(&event_size.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&g.seq_no.to_le_bytes());
        buf.extend_from_slice(&g.domain_id.to_le_bytes());
        buf.push(0u8); // flags
    }
    std::fs::write(path, buf).unwrap();
}

#[test]
fn mariadb_gtid_math_and_binlog_scanner() {
    let primary = GtidState::parse("0-1-10,0-2-15").unwrap();
    assert_eq!(primary.position_string(), "0-2-15");
    assert_eq!(primary.offset(), 15);

    // Old primary with 0-1-10 has zero errant GTIDs against primary's state
    let old_primary_ok = GtidState::parse("0-1-10").unwrap();
    assert!(old_primary_ok.errant_against(&primary).is_empty());

    // Old primary with an unreplicated write 0-1-11 is errant!
    let old_primary_errant = GtidState::parse("0-1-11").unwrap();
    let errant = old_primary_errant.errant_against(&primary);
    assert_eq!(
        errant,
        vec![Gtid {
            domain_id: 0,
            server_id: 1,
            seq_no: 11
        }]
    );

    // Purged history check (bracketed Gtid_list format)
    let purged = GtidState::parse("[0-1-20]").unwrap();
    assert_eq!(
        old_primary_ok.missing_purged(&purged),
        vec![Gtid {
            domain_id: 0,
            server_id: 1,
            seq_no: 20
        }]
    );

    // Binary log scanning of GTID_LIST_EVENT + GTID_EVENT
    let dir = TempDir::new().unwrap();
    let binlog = dir.path().join("legion-bin.000001");
    write_synthetic_binlog(
        &binlog,
        &[Gtid {
            domain_id: 0,
            server_id: 1,
            seq_no: 5,
        }],
        &[
            Gtid {
                domain_id: 0,
                server_id: 2,
                seq_no: 6,
            },
            Gtid {
                domain_id: 0,
                server_id: 2,
                seq_no: 7,
            },
        ],
    );
    let mut scanned = GtidState::default();
    scan_log_file(&binlog, &mut scanned).unwrap();
    assert_eq!(scanned.to_string(), "0-1-5,0-2-7");
    assert_eq!(scanned.offset(), 7);
}

#[test]
fn describe_reports_mariadb_capabilities() {
    let mut h = FakeHost::new();
    let raw = handle("describe", "", &mut h).unwrap();
    let d: Describe = serde_json::from_str(&raw).unwrap();
    assert_eq!(d.spi_versions, vec!["1"]);
    assert_eq!(d.database, "mariadb");
    assert!(d.capabilities.synchronous);
    assert!(d.capabilities.readable_replicas);
    assert!(d.capabilities.probe);
    assert!(d.capabilities.archive);
    assert!(d.capabilities.restore);
    assert!(!d.capabilities.rewind);
    assert!(d.capabilities.seed_from_snapshot);
}

#[test]
fn prepare_primary_bootstraps_and_writes_mariadb_conf() {
    let dir = TempDir::new().unwrap();
    let data = dir.path().join("data");
    let pw = dir.path().join("repl.pw");
    std::fs::write(&pw, "repl-secret\n").unwrap();

    let mut h = FakeHost::new();
    // 1. mariadb-install-db
    h.push_ok("");
    // 2. mariadb-admin ping (ephemeral)
    h.push_ok("mysqld is alive");
    // 3. mariadb bootstrap SQL
    h.push_ok("");
    // 4. mariadb-admin shutdown
    h.push_ok("");

    let mut req = base_req("prepare", 0, Some(0), &data, &pw);
    req.role = Some(Role::Primary);
    let out = run_op(&req, &mut h).unwrap();
    assert_eq!(out["action"], "initialized");

    let conf = std::fs::read_to_string(data.join(CONF)).unwrap();
    assert!(conf.contains("[mariadbd]"));
    assert!(conf.contains("server-id = 1"));
    assert!(conf.contains("gtid-strict-mode = ON"));
    assert!(conf.contains("rpl-semi-sync-master-wait-point = AFTER_SYNC"));
    assert!(conf.contains("read-only = OFF"));
    assert!(!conf.contains("super-read-only"));
    assert!(data.join(CLUSTER_ID).is_file());
    assert_eq!(
        std::fs::read_to_string(data.join(EPOCH_FILE)).unwrap(),
        "1\n"
    );
    assert_eq!(h.recorded_runs[0].program, "mariadb-install-db");
    assert!(
        h.recorded_runs[2]
            .stdin
            .as_deref()
            .unwrap()
            .contains("CREATE TABLE IF NOT EXISTS _legion.epoch")
    );
}

#[test]
fn prepare_replica_clones_checks_divergence_and_reports_offline_position() {
    let dir = TempDir::new().unwrap();
    let data = dir.path().join("data");
    let pw = dir.path().join("repl.pw");
    std::fs::write(&pw, "repl-secret\n").unwrap();

    let mut h = FakeHost::new();

    // 1. Empty datadir: seeds from primary via mariadb-dump | mariadb pipe.
    let mut req = base_req("prepare", 1, Some(0), &data, &pw);
    req.role = Some(Role::Replica);
    // query_primary_identity: scalar, SHOW BINARY LOGS, SHOW BINLOG EVENTS, SHOW DATABASES
    h.push_ok("0-1-12\t0-1-12\tcluster-aaa\t1\n");
    h.push_ok("legion-bin.000001\t1024\n");
    h.push_ok("legion-bin.000001\t256\tGtid_list\t1\t300\t[]\n");
    h.push_ok("information_schema\nmysql\nperformance_schema\n_legion\nappdb\n");
    // seed_replica: install_db, ping, user_setup, pipe, select gtid_slave_pos, shutdown
    h.push_ok("");
    h.push_ok("mysqld is alive");
    h.push_ok("");
    h.push_pipe_ok();
    h.push_ok("0-1-12\n");
    h.push_ok("");

    let out = run_op(&req, &mut h).unwrap();
    assert_eq!(out["action"], "cloned");
    assert!(data.join(REPLICA_SIGNAL).is_file());
    assert_eq!(
        std::fs::read_to_string(data.join(CLONED_GTID)).unwrap(),
        "0-1-12\n"
    );
    assert_eq!(h.recorded_pipes.len(), 1);
    assert_eq!(h.recorded_pipes[0].0, "mariadb-dump");
    assert!(h.recorded_pipes[0].1.contains(&"--gtid".to_owned()));
    assert!(h.recorded_pipes[0].1.contains(&"appdb".to_owned()));
    assert!(!h.recorded_pipes[0].1.contains(&"mysql".to_owned()));

    // 2. Waiting with no primary reports offline position from cloned.gtid + epoch
    seed_db_markers(&data);
    let mut wait_req = base_req("prepare", 1, None, &data, &pw);
    wait_req.role = Some(Role::Replica);
    let err = run_op(&wait_req, &mut h).unwrap_err();
    assert_eq!(err.code, spi::RETRY);
    assert_eq!(
        err.position,
        Some(Position {
            term: 1,
            offset: 12
        })
    );

    // 3. Existing datadir with errant GTID -> DIVERGED
    std::fs::write(data.join(CLONED_GTID), "0-1-15\n").unwrap();
    h.push_ok("0-1-12,0-2-14\t0-2-14\tcluster-aaa\t2\n");
    h.push_ok("legion-bin.000001\t1024\n");
    h.push_ok("legion-bin.000001\t256\tGtid_list\t1\t300\t[]\n");
    h.push_ok("_legion\n");
    let err = run_op(&req, &mut h).unwrap_err();
    assert_eq!(err.code, spi::DIVERGED);
    assert!(err.message.contains("errant GTIDs"));

    // 4. Existing datadir with matching cluster and clean GTIDs -> action: "none"
    std::fs::write(data.join(CLONED_GTID), "0-1-12\n").unwrap();
    h.push_ok("0-1-12,0-2-14\t0-2-14\tcluster-aaa\t2\n");
    h.push_ok("legion-bin.000001\t1024\n");
    h.push_ok("legion-bin.000001\t256\tGtid_list\t1\t300\t[]\n");
    h.push_ok("_legion\n");
    let out = run_op(&req, &mut h).unwrap();
    assert_eq!(out["action"], "none");
}

#[test]
fn status_reports_primary_and_received_replica_position_with_archive() {
    let dir = TempDir::new().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let pw = dir.path().join("repl.pw");
    std::fs::write(&pw, "repl-secret\n").unwrap();

    // Seed two binlog files in index so archive spools the closed one
    std::fs::write(data.join("legion-bin.000001"), b"bin1").unwrap();
    std::fs::write(data.join("legion-bin.000002"), b"bin2").unwrap();
    std::fs::write(
        data.join(BINLOG_INDEX),
        "./legion-bin.000001\n./legion-bin.000002\n",
    )
    .unwrap();

    let mut h = FakeHost::new();

    // Primary with archive enabled
    let mut req_p = base_req("status", 0, Some(0), &data, &pw);
    req_p.archive = true;
    h.push_ok("0\t1\t0-1-42\t\t2\tOFF\t1\n");
    let st: Status = serde_json::from_value(run_op(&req_p, &mut h).unwrap()).unwrap();
    assert_eq!(st.role, Role::Primary);
    assert!(st.healthy);
    assert_eq!(
        st.position,
        Some(Position {
            term: 2,
            offset: 42
        })
    );
    assert!(st.spool.is_some());
    assert!(
        data.join(SPOOL)
            .join("00000002-s1-legion-bin.000001")
            .is_file()
    );
    assert!(
        !data
            .join(SPOOL)
            .join("00000002-s1-legion-bin.000002")
            .exists()
    );

    // Replica where Gtid_IO_Pos (42) is ahead of applied gtid_slave_pos (40)
    let req_r = base_req("status", 1, Some(0), &data, &pw);
    h.push_ok("1\t2\t0-1-40\t0-1-40\t2\tON\t0\n");
    h.push_ok(
        "*************************** 1. row ***************************\n\
         Master_Host: 10.200.0.10\n\
         Master_Port: 3306\n\
         Slave_IO_Running: Yes\n\
         Slave_SQL_Running: Yes\n\
         Seconds_Behind_Master: 0\n\
         Using_Gtid: Slave_Pos\n\
         Gtid_IO_Pos: 0-1-42\n\
         Last_IO_Error: \n\
         Last_SQL_Error: \n",
    );
    let st: Status = serde_json::from_value(run_op(&req_r, &mut h).unwrap()).unwrap();
    assert_eq!(st.role, Role::Replica);
    assert!(st.healthy);
    assert!(st.streaming);
    assert!(st.synchronous);
    assert_eq!(st.upstream.as_deref(), Some("maria-0"));
    assert_eq!(
        st.position,
        Some(Position {
            term: 2,
            offset: 42
        })
    );
    assert_eq!(st.lag.unwrap().seconds, Some(0.0));
}

#[test]
fn promote_drains_gtid_io_pos_and_is_idempotent() {
    let dir = TempDir::new().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join(REPLICA_SIGNAL), "").unwrap();
    let pw = dir.path().join("repl.pw");
    std::fs::write(&pw, "repl-secret\n").unwrap();
    std::fs::write(
        data.join(REPL_USER_FINGERPRINT),
        fingerprint(&["replicator", "repl-secret"]),
    )
    .unwrap();

    let mut h = FakeHost::new();
    let mut req = base_req("promote", 1, Some(1), &data, &pw);
    req.epoch = 2;
    req.topology.synchronous = Some(Synchronous {
        count: 1,
        members: vec!["maria-2".into()],
    });

    // is_read_only -> 1
    h.push_ok("1\n");
    // STOP SLAVE IO_THREAD
    h.push_ok("");
    // SHOW SLAVE STATUS
    h.push_ok("Gtid_IO_Pos: 0-1-50\n");
    // MASTER_GTID_WAIT('0-1-50', 45) -> 0
    h.push_ok("0\n");
    // STOP SLAVE; RESET SLAVE ALL; ... read_only = OFF
    h.push_ok("");
    // ensure_epoch (promote) -> SELECT MAX(epoch) = 1 -> INSERT epoch 2
    h.push_ok("1\n");
    h.push_ok("");
    // configure_primary -> ensure_epoch (already 2) + SET GLOBAL semi-sync ON
    h.push_ok("2\n");
    h.push_ok("");
    // final status()
    h.push_ok("0\t2\t0-2-51\t0-1-50\t2\tOFF\t1\n");

    let out = run_op(&req, &mut h).unwrap();
    assert_eq!(out["position"]["term"], 2);
    assert_eq!(out["position"]["offset"], "51");
    assert!(!data.join(REPLICA_SIGNAL).exists());
    assert!(h.recorded_runs.iter().any(|r| {
        r.args
            .iter()
            .any(|a| a.contains("MASTER_GTID_WAIT('0-1-50', 45)"))
    }));
}

#[test]
fn configure_handles_demotion_and_old_primary_rejoin_slave_pos_sync() {
    let dir = TempDir::new().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let pw = dir.path().join("repl.pw");
    std::fs::write(&pw, "repl-secret\n").unwrap();

    let mut h = FakeHost::new();

    // 1. Demoted primary (read_only=0 when another leads) -> spi::RESTART
    let req_demote = base_req("configure", 0, Some(1), &data, &pw);
    h.push_ok("0\n");
    let err = run_op(&req_demote, &mut h).unwrap_err();
    assert_eq!(err.code, spi::RESTART);

    // 2. Old primary restarted as replica (gtid_current_pos=0-1-10, gtid_slave_pos=""):
    //    configure_replica advances gtid_slave_pos = gtid_current_pos before CHANGE MASTER TO!
    h.recorded_runs.clear();
    let mut req_rejoin = base_req("configure", 0, Some(1), &data, &pw);
    req_rejoin.topology.synchronous = Some(Synchronous {
        count: 1,
        members: vec!["maria-0".into()],
    });
    // is_read_only -> 1
    h.push_ok("1\n");
    // scalar status
    h.push_ok("1\t1\t0-1-10\t\t1\tOFF\t0\n");
    // SHOW SLAVE STATUS (empty — not yet configured)
    h.push_ok("");
    // STOP SLAVE; SET GLOBAL gtid_slave_pos = @@global.gtid_current_pos; ... CHANGE MASTER TO ...
    h.push_ok("");

    let out = run_op(&req_rejoin, &mut h).unwrap();
    assert_eq!(out, json!({}));
    let change_sql = h.recorded_runs.last().unwrap().args.last().unwrap();
    assert!(change_sql.contains("SET GLOBAL gtid_slave_pos = @@global.gtid_current_pos;"));
    assert!(change_sql.contains("MASTER_USE_GTID = slave_pos"));
    assert!(change_sql.contains("MASTER_HOST = '10.200.0.11'"));
}

#[test]
fn probe_write_read_and_restore_replay() {
    let dir = TempDir::new().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let pw = dir.path().join("repl.pw");
    std::fs::write(&pw, "repl-secret\n").unwrap();

    let mut h = FakeHost::new();

    // Probe write
    let mut req_w = base_req("probe", 0, Some(0), &data, &pw);
    req_w.probe = Some(Probe::Write("marker-1".into()));
    h.push_ok("");
    let p: Probed = serde_json::from_value(run_op(&req_w, &mut h).unwrap()).unwrap();
    assert!(p.found);

    // Probe read
    let mut req_r = base_req("probe", 1, Some(0), &data, &pw);
    req_r.probe = Some(Probe::Read("marker-1".into()));
    h.push_ok("1\n");
    let p: Probed = serde_json::from_value(run_op(&req_r, &mut h).unwrap()).unwrap();
    assert!(p.found);

    // Restore PITR
    seed_db_markers(&data);
    let log_dir = dir.path().join("restore_logs");
    std::fs::create_dir_all(&log_dir).unwrap();
    std::fs::write(log_dir.join("00000001-s1-legion-bin.000001"), b"bin").unwrap();

    let mut req_res = base_req("prepare", 0, Some(0), &data, &pw);
    req_res.role = Some(Role::Primary);
    req_res.restore = Some(Restore {
        id: "maria@2026-12-05T07:00:00Z".into(),
        log: log_dir.display().to_string(),
        to: Some("2026-12-05T07:00:00Z".into()),
    });
    // ping, reset slave, SELECT @@global.gtid_current_pos, pipe(mariadb-binlog | mariadb), finalize sql, shutdown
    h.push_ok("mysqld is alive");
    h.push_ok("");
    h.push_ok("0-1-10\n");
    h.push_pipe_ok();
    h.push_ok("");
    h.push_ok("");

    let out = run_op(&req_res, &mut h).unwrap();
    assert_eq!(out["action"], "restored");
    let pipe = h.recorded_pipes.last().unwrap();
    assert_eq!(pipe.0, "mariadb-binlog");
    assert!(pipe.1.contains(&"--no-defaults".to_owned()));
    assert!(
        pipe.1
            .contains(&"--stop-datetime=2026-12-05 07:00:00".to_owned())
    );
    assert!(
        pipe.3
            .contains(&"--init-command=SET SESSION time_zone = '+00:00'".to_owned())
    );
    assert_eq!(
        h.recorded_pipe_skips.last().unwrap().position_string(),
        "0-1-10"
    );
    assert_eq!(
        std::fs::read_to_string(data.join(RESTORE_ID))
            .unwrap()
            .trim(),
        "maria@2026-12-05T07:00:00Z"
    );
}

#[test]
fn mariadb_time_and_filter_binlog_gtids_skip_overlapping_backup_transactions() {
    assert_eq!(
        mariadb_time("2026-12-05T07:00:00.250Z"),
        "2026-12-05 07:00:00"
    );
    assert_eq!(mariadb_time("2026-12-05T07:00:00Z"), "2026-12-05 07:00:00");

    let stream = "/*!50530 SET @@SESSION.PSEUDO_SLAVE_MODE=1*/;
DELIMITER /*!*/;
# at 4
#261205 07:00:00 server id 1  end_log_pos 256 CRC32 0x11111111 	Start: binlog v 4, server v 11.4.3-MariaDB
BINLOG '
FORMAT_DESC_FILE_1
'/*!*/;
# at 256
#261205 07:00:00 server id 1  end_log_pos 299 CRC32 0x22222222 	Gtid list [0-1-4]
# at 299
#261205 07:00:01 server id 1  end_log_pos 341 CRC32 0x33333333 	GTID 0-1-5 trans
/*!100002 SET @@session.gtid_seq_no=5*//*!*/;
START TRANSACTION
/*!*/;
INSERT INTO t VALUES (5);
COMMIT/*!*/;
# at 400
#261205 07:00:02 server id 1  end_log_pos 442 CRC32 0x44444444 	GTID 0-1-10 ddl
CREATE TABLE dup_in_backup (id INT);
# at 500
#261205 07:00:03 server id 1  end_log_pos 544 CRC32 0x55555555 	Rotate to legion-bin.000002  pos: 4
# at 4
#261205 07:00:03 server id 1  end_log_pos 256 CRC32 0x66666666 	Start: binlog v 4, server v 11.4.3-MariaDB
BINLOG '
FORMAT_DESC_FILE_2
'/*!*/;
# at 256
#261205 07:00:04 server id 1  end_log_pos 300 CRC32 0x77777777 	GTID 0-1-10 trans
INSERT INTO t VALUES (10);
COMMIT/*!*/;
# at 300
#261205 07:00:05 server id 1  end_log_pos 344 CRC32 0x88888888 	GTID 0-1-11 trans
/*!100002 SET @@session.gtid_seq_no=11*//*!*/;
INSERT INTO t VALUES (11);
COMMIT/*!*/;
# at 344
#261205 07:00:06 server id 2  end_log_pos 388 CRC32 0x99999999 	GTID 0-2-12 trans
/*!100002 SET @@session.gtid_seq_no=12*//*!*/;
INSERT INTO t VALUES (12);
COMMIT/*!*/;
DELIMITER ;
# End of log file
/*!50530 SET @@SESSION.PSEUDO_SLAVE_MODE=0*/;
";

    let already = GtidState::parse("0-1-10").unwrap();
    let mut out = Vec::new();
    let skipped = filter_binlog_gtids(stream.as_bytes(), &mut out, &already).unwrap();
    let filtered = String::from_utf8(out).unwrap();
    assert_eq!(skipped, 3);
    assert!(filtered.contains("FORMAT_DESC_FILE_1"));
    assert!(filtered.contains("FORMAT_DESC_FILE_2"));
    assert!(!filtered.contains("VALUES (5)"));
    assert!(!filtered.contains("dup_in_backup"));
    assert!(!filtered.contains("VALUES (10)"));
    assert!(filtered.contains("VALUES (11)"));
    assert!(filtered.contains("VALUES (12)"));
    assert!(filtered.contains("PSEUDO_SLAVE_MODE=0"));
}

#[test]
fn seeded_replica_recovers_sets_gtid_slave_pos_and_is_idempotent() {
    let dir = TempDir::new().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    seed_db_markers(&data);
    let pw = dir.path().join("repl.pw");
    std::fs::write(&pw, "repl-secret\n").unwrap();

    // Donor runtime leftovers that must be stripped before recovery.
    std::fs::write(data.join("mariadbd.pid"), "123\n").unwrap();
    std::fs::write(data.join("mysql.sock"), "").unwrap();
    std::fs::write(data.join("master.info"), "donor").unwrap();
    std::fs::write(data.join("relay-log.info"), "donor").unwrap();
    std::fs::write(data.join(RELAY_LOG_INDEX), "./legion-relay-bin.000001\n").unwrap();
    std::fs::write(data.join(format!("{RELAY_LOG_BASE}.000001")), b"relay").unwrap();
    std::fs::create_dir_all(spool_dir(&data)).unwrap();
    std::fs::write(
        spool_dir(&data).join("00000001-s1-legion-bin.000001"),
        b"bin",
    )
    .unwrap();
    std::fs::write(data.join(SEEDED_MARKER), "maria-0\n").unwrap();

    let mut req = base_req("prepare", 1, Some(0), &data, &pw);
    req.role = Some(Role::Replica);
    req.seeded = true;

    let mut h = FakeHost::new();
    // query_primary_identity: scalar row, SHOW BINARY LOGS, SHOW DATABASES
    h.push_ok("0-1-50\t0-1-50\tcluster-m\t1\n");
    h.push_ok("");
    h.push_ok("_legion\napp\n");
    // finalize_seeded_replica ephemeral: ping, RESET SLAVE ALL, SELECT gtid_current_pos, SET GLOBAL gtid_slave_pos, shutdown
    h.push_ok("mysqld is alive");
    h.push_ok("");
    h.push_ok("0-1-42\n");
    h.push_ok("");
    h.push_ok("");

    let out = run_op(&req, &mut h).unwrap();
    assert_eq!(out["action"], "seeded");
    assert!(
        h.recorded_pipes.is_empty(),
        "seeded replica must not run mariadb-dump"
    );
    assert!(h.recorded_runs.iter().any(|r| {
        r.args
            .iter()
            .any(|a| a.contains("SET GLOBAL gtid_slave_pos = '0-1-42'"))
    }));
    assert!(!data.join("mariadbd.pid").exists());
    assert!(!data.join("master.info").exists());
    assert!(!data.join(RELAY_LOG_INDEX).exists());
    assert!(!spool_dir(&data).exists());
    assert_eq!(
        std::fs::read_to_string(data.join(CLONED_GTID))
            .unwrap()
            .trim(),
        "0-1-42"
    );
    assert_eq!(
        std::fs::read_to_string(data.join(SEEDED_MARKER))
            .unwrap()
            .trim(),
        "maria-1"
    );
    assert!(data.join(REPLICA_SIGNAL).exists());

    // Idempotent second prepare for maria-1 skips ephemeral recovery.
    let mut h2 = FakeHost::new();
    h2.push_ok("0-1-50\t0-1-50\tcluster-m\t1\n");
    h2.push_ok("");
    h2.push_ok("_legion\napp\n");
    let out2 = run_op(&req, &mut h2).unwrap();
    assert_eq!(out2["action"], "none");
    assert!(h2.spawns.is_empty());
}
