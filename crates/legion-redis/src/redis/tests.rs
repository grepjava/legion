use std::collections::{BTreeMap, VecDeque};
use std::io::{BufReader, Cursor, Write};
use std::net::TcpListener;
use std::time::Duration;

use legion_api::replication::spi::{
    self, Describe, Member, Position, Probe, Probed, Request, Role, ServiceRef, Status,
    Synchronous, Topology,
};
use serde_json::{Map, Value, json};
use tempfile::TempDir;

use super::*;
use crate::resp::{decode_value, encode_command, execute_batch};

#[derive(Debug, Clone)]
struct RecordedCall {
    endpoint: Endpoint,
    auth: Option<(Option<String>, String)>,
    commands: Vec<Vec<String>>,
}

struct FakeHost {
    responses: VecDeque<Result<Vec<RespValue>, RespError>>,
    calls: Vec<RecordedCall>,
    env: BTreeMap<String, String>,
    sleeps: usize,
}

impl FakeHost {
    fn new() -> Self {
        FakeHost {
            responses: VecDeque::new(),
            calls: Vec::new(),
            env: BTreeMap::new(),
            sleeps: 0,
        }
    }

    fn push_ok(&mut self, values: Vec<RespValue>) {
        self.responses.push_back(Ok(values));
    }

    fn push_err(&mut self, err: RespError) {
        self.responses.push_back(Err(err));
    }
}

impl Host for FakeHost {
    fn batch(
        &mut self,
        endpoint: &Endpoint,
        auth: Option<(Option<&str>, &str)>,
        commands: &[Vec<String>],
        _timeout: Duration,
    ) -> Result<Vec<RespValue>, RespError> {
        self.calls.push(RecordedCall {
            endpoint: endpoint.clone(),
            auth: auth.map(|(u, p)| (u.map(ToOwned::to_owned), p.to_owned())),
            commands: commands.to_vec(),
        });
        self.responses
            .pop_front()
            .unwrap_or_else(|| Err(RespError::Protocol("unexpected batch call in test".into())))
    }

    fn env(&self, key: &str) -> Option<String> {
        self.env.get(key).cloned()
    }

    fn sleep(&mut self, _dur: Duration) {
        self.sleeps += 1;
    }
}

fn member(ordinal: u32) -> Member {
    Member {
        member: format!("cache-{ordinal}"),
        ordinal,
        address: format!("10.200.0.{}", ordinal + 10),
        dns: format!("cache-{ordinal}.cache.default.legion"),
    }
}

fn base_req(operation: &str, me: u32, primary: Option<u32>, dir: &Path) -> Request {
    let mut options = Map::new();
    options.insert("datadir".into(), json!(dir.display().to_string()));
    Request {
        spi_version: spi::VERSION.into(),
        operation: operation.into(),
        deadline: 0,
        service: ServiceRef {
            namespace: "default".into(),
            name: "cache".into(),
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

fn run(req: &Request, h: &mut FakeHost) -> R<Value> {
    let input = serde_json::to_string(req).unwrap();
    let out = handle(&req.operation, &input, h)?;
    Ok(serde_json::from_str(&out).unwrap())
}

const MASTER_INFO: &str = "# Replication\r\n\
role:master\r\n\
connected_slaves:2\r\n\
master_replid:8371b4fb1155b71f4a04d3e1bc3e18c4a990aeeb\r\n\
master_repl_offset:4096\r\n";

const REPLICA_STREAMING_INFO: &str = "# Replication\r\n\
role:slave\r\n\
master_host:10.200.0.10\r\n\
master_port:6379\r\n\
master_link_status:up\r\n\
master_last_io_seconds_ago:1\r\n\
master_sync_in_progress:0\r\n\
slave_read_repl_offset:4096\r\n\
slave_repl_offset:4000\r\n\
master_replid:8371b4fb1155b71f4a04d3e1bc3e18c4a990aeeb\r\n";

const REPLICA_SYNCING_INFO: &str = "# Replication\r\n\
role:slave\r\n\
master_host:10.200.0.10\r\n\
master_port:6379\r\n\
master_link_status:up\r\n\
master_last_io_seconds_ago:0\r\n\
master_sync_in_progress:1\r\n\
slave_read_repl_offset:0\r\n\
slave_repl_offset:-1\r\n";

const REPLICA_DOWN_INFO: &str = "# Replication\r\n\
role:slave\r\n\
master_host:10.200.0.10\r\n\
master_port:6379\r\n\
master_link_status:down\r\n\
master_link_down_since_seconds:12\r\n\
master_sync_in_progress:0\r\n\
slave_read_repl_offset:4000\r\n\
slave_repl_offset:4000\r\n";

#[test]
fn resp_encode_and_decode_all_types() {
    assert_eq!(
        encode_command(&["SET", "k", "hello world"]),
        b"*3\r\n$3\r\nSET\r\n$1\r\nk\r\n$11\r\nhello world\r\n"
    );

    let wire = b"+OK\r\n\
                 -ERR wrong kind\r\n\
                 :42\r\n\
                 $5\r\nhello\r\n\
                 $-1\r\n\
                 *2\r\n$3\r\nfoo\r\n:7\r\n\
                 *-1\r\n\
                 _\r\n";
    let mut cur = Cursor::new(&wire[..]);
    assert_eq!(
        decode_value(&mut cur).unwrap(),
        RespValue::Simple("OK".into())
    );
    assert_eq!(
        decode_value(&mut cur).unwrap(),
        RespValue::Error("ERR wrong kind".into())
    );
    assert_eq!(decode_value(&mut cur).unwrap(), RespValue::Integer(42));
    assert_eq!(
        decode_value(&mut cur).unwrap(),
        RespValue::Bulk(Some("hello".into()))
    );
    assert_eq!(decode_value(&mut cur).unwrap(), RespValue::Bulk(None));
    assert_eq!(
        decode_value(&mut cur).unwrap(),
        RespValue::Array(Some(vec![
            RespValue::Bulk(Some("foo".into())),
            RespValue::Integer(7),
        ]))
    );
    assert_eq!(decode_value(&mut cur).unwrap(), RespValue::Array(None));
    assert_eq!(decode_value(&mut cur).unwrap(), RespValue::Bulk(None));
}

#[test]
fn resp_execute_batch_over_tcp_with_auth_and_wait() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();

    let server = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream);
        // 1. AUTH repl topsecret
        let auth = decode_value(&mut reader).unwrap();
        assert_eq!(
            auth,
            RespValue::Array(Some(vec![
                RespValue::Bulk(Some("AUTH".into())),
                RespValue::Bulk(Some("repl".into())),
                RespValue::Bulk(Some("topsecret".into())),
            ]))
        );
        reader.get_mut().write_all(b"+OK\r\n").unwrap();
        reader.get_mut().flush().unwrap();

        // 2. SET _legion:probe:k1 1
        let set_cmd = decode_value(&mut reader).unwrap();
        assert_eq!(
            set_cmd,
            RespValue::Array(Some(vec![
                RespValue::Bulk(Some("SET".into())),
                RespValue::Bulk(Some("_legion:probe:k1".into())),
                RespValue::Bulk(Some("1".into())),
            ]))
        );
        reader.get_mut().write_all(b"+OK\r\n").unwrap();
        reader.get_mut().flush().unwrap();

        // 3. WAIT 1 5000
        let wait_cmd = decode_value(&mut reader).unwrap();
        assert_eq!(
            wait_cmd,
            RespValue::Array(Some(vec![
                RespValue::Bulk(Some("WAIT".into())),
                RespValue::Bulk(Some("1".into())),
                RespValue::Bulk(Some("5000".into())),
            ]))
        );
        reader.get_mut().write_all(b":2\r\n").unwrap();
        reader.get_mut().flush().unwrap();
    });

    let ep = Endpoint::Tcp {
        host: "127.0.0.1".into(),
        port,
    };
    let res = execute_batch(
        &ep,
        Some((Some("repl"), "topsecret")),
        &[
            cmd(&["SET", "_legion:probe:k1", "1"]),
            cmd(&["WAIT", "1", "5000"]),
        ],
        Duration::from_secs(5),
    )
    .unwrap();
    assert_eq!(
        res,
        vec![RespValue::Simple("OK".into()), RespValue::Integer(2)]
    );
    server.join().unwrap();
}

#[test]
fn describe_reports_redis_spi_v1_capabilities() {
    let mut h = FakeHost::new();
    let raw = handle("describe", "", &mut h).unwrap();
    let d: Describe = serde_json::from_str(&raw).unwrap();
    assert_eq!(d.spi_versions, vec!["1"]);
    assert_eq!(d.database, "redis");
    assert!(d.capabilities.synchronous);
    assert!(d.capabilities.readable_replicas);
    assert!(d.capabilities.probe);
    assert!(!d.capabilities.rewind);
    assert!(!d.capabilities.seed_from_snapshot);
    assert!(!d.capabilities.archive);
    assert!(!d.capabilities.restore);
}

#[test]
fn options_validation_and_env_datadir_fallback() {
    let dir = TempDir::new().unwrap();
    let mut h = FakeHost::new();
    h.env
        .insert("VALKEY_DATADIR".into(), dir.path().display().to_string());

    let mut req = base_req("prepare", 0, Some(0), dir.path());
    req.options.clear();
    req.role = Some(Role::Primary);
    let out = run(&req, &mut h).unwrap();
    assert_eq!(out["action"], "init");
    assert!(dir.path().join(CONF).is_file());

    // Invalid appendfsync
    let mut bad = base_req("prepare", 0, Some(0), dir.path());
    bad.role = Some(Role::Primary);
    bad.options.insert("appendfsync".into(), json!("sometimes"));
    assert!(run(&bad, &mut h).is_err());

    // Unknown option rejected
    let mut unk = base_req("prepare", 0, Some(0), dir.path());
    unk.role = Some(Role::Primary);
    unk.options.insert("nope".into(), json!(1));
    assert!(run(&unk, &mut h).is_err());
}

#[test]
fn prepare_primary_initializes_and_is_idempotent() {
    let dir = TempDir::new().unwrap();
    let pw_file = dir.path().join("pw.secret");
    std::fs::write(&pw_file, "s3cr3t\"pass\n").unwrap();

    let mut h = FakeHost::new();
    let mut req = base_req("prepare", 0, Some(0), dir.path());
    req.role = Some(Role::Primary);
    req.options
        .insert("passwordFile".into(), json!(pw_file.display().to_string()));
    req.options.insert("username".into(), json!("repl"));
    req.options.insert("maxmemory".into(), json!("256mb"));

    let out = run(&req, &mut h).unwrap();
    assert_eq!(out["action"], "init");

    let conf = std::fs::read_to_string(dir.path().join(CONF)).unwrap();
    assert!(conf.contains("bind * -::*"));
    assert!(conf.contains("repl-diskless-sync yes"));
    assert!(conf.contains("repl-diskless-sync-delay 0"));
    assert!(conf.contains("repl-ping-replica-period 1"));
    assert!(conf.contains("requirepass \"s3cr3t\\\"pass\""));
    assert!(conf.contains("masterauth \"s3cr3t\\\"pass\""));
    assert!(conf.contains("masteruser \"repl\""));
    assert!(conf.contains("maxmemory 256mb"));
    assert!(!conf.contains("replicaof "));

    let main_conf = std::fs::read_to_string(dir.path().join(MAIN_CONF)).unwrap();
    assert_eq!(
        main_conf
            .lines()
            .filter(|l| l.starts_with("include "))
            .count(),
        1
    );

    // Calling prepare again after data exists returns "none" and does not duplicate include.
    std::fs::write(dir.path().join("dump.rdb"), b"REDIS0011").unwrap();
    let out2 = run(&req, &mut h).unwrap();
    assert_eq!(out2["action"], "none");
    let main_conf2 = std::fs::read_to_string(dir.path().join(MAIN_CONF)).unwrap();
    assert_eq!(
        main_conf2
            .lines()
            .filter(|l| l.starts_with("include "))
            .count(),
        1
    );
}

#[test]
fn prepare_replica_waits_with_offline_position_and_handles_reclone() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join(POSITION_FILE), "3 98765\n").unwrap();
    std::fs::write(dir.path().join("dump.rdb"), b"OLD").unwrap();
    std::fs::create_dir_all(dir.path().join("appendonlydir")).unwrap();
    std::fs::write(
        dir.path()
            .join("appendonlydir")
            .join("appendonly.aof.1.base.rdb"),
        b"OLD",
    )
    .unwrap();

    let mut h = FakeHost::new();

    // 1. No primary yet -> RETRY with offline position.
    let mut req = base_req("prepare", 1, None, dir.path());
    req.role = Some(Role::Replica);
    let err = run(&req, &mut h).unwrap_err();
    assert_eq!(err.code, spi::RETRY);
    assert_eq!(
        err.position,
        Some(Position {
            term: 3,
            offset: 98765
        })
    );

    // 2. Primary named but unreachable -> RETRY with offline position.
    let mut req = base_req("prepare", 1, Some(0), dir.path());
    req.role = Some(Role::Replica);
    h.push_err(RespError::Unreachable("connection refused".into()));
    let err = run(&req, &mut h).unwrap_err();
    assert_eq!(err.code, spi::RETRY);
    assert_eq!(
        err.position,
        Some(Position {
            term: 3,
            offset: 98765
        })
    );
    assert_eq!(
        h.calls[0].endpoint,
        Endpoint::Tcp {
            host: "10.200.0.10".into(),
            port: 6379
        }
    );

    // 3. Primary reachable with existing data -> action: "none" and replicaof written.
    h.push_ok(vec![RespValue::Simple("PONG".into())]);
    let out = run(&req, &mut h).unwrap();
    assert_eq!(out["action"], "none");
    assert!(dir.path().join(REPLICA_SIGNAL).is_file());
    let conf = std::fs::read_to_string(dir.path().join(CONF)).unwrap();
    assert!(conf.contains("replicaof 10.200.0.10 6379"));

    // 4. Reclone clears persistence files and returns action: "reclone".
    req.reclone = true;
    h.push_ok(vec![RespValue::Simple("PONG".into())]);
    let out = run(&req, &mut h).unwrap();
    assert_eq!(out["action"], "reclone");
    assert!(!dir.path().join("dump.rdb").exists());
    assert!(!dir.path().join("appendonlydir").exists());
    assert!(!dir.path().join(POSITION_FILE).exists());
}

#[test]
fn status_parses_primary_replica_syncing_down_and_loading() {
    let dir = TempDir::new().unwrap();
    let mut h = FakeHost::new();

    // Primary
    let req_p = base_req("status", 0, Some(0), dir.path());
    h.push_ok(vec![
        RespValue::Bulk(Some(MASTER_INFO.into())),
        RespValue::Bulk(Some("2".into())),
    ]);
    let st: Status = serde_json::from_value(run(&req_p, &mut h).unwrap()).unwrap();
    assert_eq!(st.role, Role::Primary);
    assert!(st.healthy);
    assert_eq!(
        st.position,
        Some(Position {
            term: 2,
            offset: 4096
        })
    );
    assert_eq!(st.detail["connectedReplicas"], json!(2));
    assert_eq!(
        std::fs::read_to_string(dir.path().join(POSITION_FILE)).unwrap(),
        "2 4096\n"
    );

    // Streaming synchronous replica
    let mut req_r = base_req("status", 1, Some(0), dir.path());
    req_r.topology.synchronous = Some(Synchronous {
        count: 1,
        members: vec!["cache-1".into(), "cache-2".into()],
    });
    h.push_ok(vec![
        RespValue::Bulk(Some(REPLICA_STREAMING_INFO.into())),
        RespValue::Bulk(Some("2".into())),
    ]);
    let st: Status = serde_json::from_value(run(&req_r, &mut h).unwrap()).unwrap();
    assert_eq!(st.role, Role::Replica);
    assert!(st.healthy);
    assert!(st.streaming);
    assert!(st.synchronous);
    assert_eq!(st.upstream.as_deref(), Some("cache-0"));
    assert_eq!(
        st.position,
        Some(Position {
            term: 2,
            offset: 4000
        })
    );
    let lag = st.lag.unwrap();
    assert_eq!(lag.bytes, Some(96));
    assert_eq!(lag.seconds, Some(1.0));

    // Syncing replica (master_sync_in_progress:1, slave_repl_offset:-1)
    h.push_ok(vec![
        RespValue::Bulk(Some(REPLICA_SYNCING_INFO.into())),
        RespValue::Bulk(None),
    ]);
    let st: Status = serde_json::from_value(run(&req_r, &mut h).unwrap()).unwrap();
    assert_eq!(st.role, Role::Replica);
    assert!(!st.healthy);
    assert!(!st.streaming);
    assert!(!st.synchronous);
    assert_eq!(st.position, Some(Position { term: 0, offset: 0 }));

    // Disconnected replica
    h.push_ok(vec![
        RespValue::Bulk(Some(REPLICA_DOWN_INFO.into())),
        RespValue::Bulk(Some("2".into())),
    ]);
    let st: Status = serde_json::from_value(run(&req_r, &mut h).unwrap()).unwrap();
    assert_eq!(st.role, Role::Replica);
    assert!(!st.healthy);
    assert!(!st.streaming);
    assert!(!st.synchronous);
    assert_eq!(st.detail["linkDownSeconds"], json!(12));

    // Loading dataset -> Unknown / unhealthy (not hard error)
    h.push_err(RespError::Server(
        "LOADING Redis is loading the dataset in memory".into(),
    ));
    let st: Status = serde_json::from_value(run(&req_r, &mut h).unwrap()).unwrap();
    assert_eq!(st.role, Role::Unknown);
    assert!(!st.healthy);
    assert_eq!(st.detail["state"], json!("loading"));
}

#[test]
fn promote_promotes_replica_and_is_idempotent_on_primary() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join(REPLICA_SIGNAL), "").unwrap();
    let mut h = FakeHost::new();

    let mut req = base_req("promote", 1, Some(1), dir.path());
    req.epoch = 2;
    req.topology.synchronous = Some(Synchronous {
        count: 1,
        members: vec!["cache-2".into()],
    });

    // 1. Query current role/epoch (replica at epoch 1)
    h.push_ok(vec![
        RespValue::Bulk(Some(REPLICA_STREAMING_INFO.into())),
        RespValue::Bulk(Some("1".into())),
    ]);
    // 2. Promotion batch: REPLICAOF NO ONE, relax sync, SET epoch, apply sync
    h.push_ok(vec![
        RespValue::Simple("OK".into()),
        RespValue::Simple("OK".into()),
        RespValue::Simple("OK".into()),
        RespValue::Simple("OK".into()),
        RespValue::Simple("OK".into()),
    ]);
    // 3. Final status query
    h.push_ok(vec![
        RespValue::Bulk(Some(MASTER_INFO.into())),
        RespValue::Bulk(Some("2".into())),
    ]);

    let out = run(&req, &mut h).unwrap();
    assert_eq!(out["position"]["term"], 2);
    assert_eq!(out["position"]["offset"], "4096");
    assert!(!dir.path().join(REPLICA_SIGNAL).exists());
    assert_eq!(
        h.calls[1].commands,
        vec![
            cmd(&["REPLICAOF", "NO", "ONE"]),
            cmd(&["CONFIG", "SET", "min-replicas-to-write", "0"]),
            cmd(&["SET", EPOCH_KEY, "2"]),
            cmd(&["CONFIG", "SET", "min-replicas-to-write", "1"]),
            cmd(&["CONFIG", "SET", "min-replicas-max-lag", "10"]),
        ]
    );

    // Second promote on the already-promoted primary: does NOT rewrite epoch or run REPLICAOF NO ONE.
    h.calls.clear();
    h.push_ok(vec![
        RespValue::Bulk(Some(MASTER_INFO.into())),
        RespValue::Bulk(Some("2".into())),
    ]);
    h.push_ok(vec![
        RespValue::Simple("OK".into()),
        RespValue::Simple("OK".into()),
    ]);
    h.push_ok(vec![
        RespValue::Bulk(Some(MASTER_INFO.into())),
        RespValue::Bulk(Some("2".into())),
    ]);
    let out2 = run(&req, &mut h).unwrap();
    assert_eq!(out2, out);
    assert_eq!(
        h.calls[1].commands,
        vec![
            cmd(&["CONFIG", "SET", "min-replicas-to-write", "1"]),
            cmd(&["CONFIG", "SET", "min-replicas-max-lag", "10"]),
        ]
    );

    // Promote refused when another member is primary
    req.topology.primary = Some(member(0));
    assert!(run(&req, &mut h).is_err());
}

#[test]
fn configure_handles_primary_demotion_replica_noop_switch_and_auth_rotation() {
    let dir = TempDir::new().unwrap();
    let mut h = FakeHost::new();

    // Seed auth fingerprint so initial configure doesn't trigger auth rotation.
    let fp = fingerprint(&["", ""]);
    std::fs::write(dir.path().join(AUTH_FINGERPRINT), &fp).unwrap();

    // 1. Demoted primary -> returns spi::RESTART.
    let req_demote = base_req("configure", 0, Some(1), dir.path());
    h.push_ok(vec![
        RespValue::Bulk(Some(MASTER_INFO.into())),
        RespValue::Bulk(Some("1".into())),
    ]);
    let err = run(&req_demote, &mut h).unwrap_err();
    assert_eq!(err.code, spi::RESTART);

    // 2. Replica already following cache-0 (10.200.0.10:6379) -> zero-disruption no-op!
    h.calls.clear();
    let req_noop = base_req("configure", 1, Some(0), dir.path());
    h.push_ok(vec![
        RespValue::Bulk(Some(REPLICA_STREAMING_INFO.into())),
        RespValue::Bulk(Some("1".into())),
    ]);
    let out = run(&req_noop, &mut h).unwrap();
    assert_eq!(out, json!({}));
    assert_eq!(h.calls.len(), 1); // Only INFO+GET; no REPLICAOF issued.

    // 3. Replica switching to new primary cache-2 (10.200.0.12:6379) -> live REPLICAOF!
    h.calls.clear();
    let req_switch = base_req("configure", 1, Some(2), dir.path());
    h.push_ok(vec![
        RespValue::Bulk(Some(REPLICA_STREAMING_INFO.into())),
        RespValue::Bulk(Some("1".into())),
    ]);
    h.push_ok(vec![RespValue::Simple("OK".into())]);
    let out = run(&req_switch, &mut h).unwrap();
    assert_eq!(out, json!({}));
    assert_eq!(h.calls.len(), 2);
    assert_eq!(
        h.calls[1].commands,
        vec![cmd(&["REPLICAOF", "10.200.0.12", "6379"])]
    );
    let conf = std::fs::read_to_string(dir.path().join(CONF)).unwrap();
    assert!(conf.contains("replicaof 10.200.0.12 6379"));

    // 4. Primary configure sets epoch when behind and disables sync when None.
    h.calls.clear();
    let mut req_p = base_req("configure", 0, Some(0), dir.path());
    req_p.epoch = 3;
    h.push_ok(vec![
        RespValue::Bulk(Some(MASTER_INFO.into())),
        RespValue::Bulk(Some("2".into())),
    ]);
    h.push_ok(vec![
        RespValue::Simple("OK".into()),
        RespValue::Simple("OK".into()),
        RespValue::Simple("OK".into()),
        RespValue::Simple("OK".into()),
    ]);
    let out = run(&req_p, &mut h).unwrap();
    assert_eq!(out, json!({}));
    assert_eq!(
        h.calls[1].commands,
        vec![
            cmd(&["CONFIG", "SET", "min-replicas-to-write", "0"]),
            cmd(&["SET", EPOCH_KEY, "3"]),
            cmd(&["CONFIG", "SET", "min-replicas-to-write", "0"]),
            cmd(&["CONFIG", "SET", "min-replicas-max-lag", "10"]),
        ]
    );

    // 5. Auth password changed on disk -> WRONGPASS from running server triggers spi::RESTART.
    h.calls.clear();
    let pw_file = dir.path().join("pw.txt");
    std::fs::write(&pw_file, "rotated-secret\n").unwrap();
    let mut req_auth = base_req("configure", 0, Some(0), dir.path());
    req_auth
        .options
        .insert("passwordFile".into(), json!(pw_file.display().to_string()));
    req_auth.options.insert("username".into(), json!("repl"));
    h.push_err(RespError::Server("AUTH: WRONGPASS invalid password".into()));
    let err = run(&req_auth, &mut h).unwrap_err();
    assert_eq!(err.code, spi::RESTART);
    assert_eq!(
        h.calls[0].auth,
        Some((Some("repl".into()), "rotated-secret".into()))
    );
}

#[test]
fn probe_read_write_sync_wait_and_noreplicas_retry() {
    let dir = TempDir::new().unwrap();
    let mut h = FakeHost::new();

    // Read found
    let mut req = base_req("probe", 1, Some(0), dir.path());
    req.probe = Some(Probe::Read("check-1".into()));
    h.push_ok(vec![RespValue::Bulk(Some("1".into()))]);
    let p: Probed = serde_json::from_value(run(&req, &mut h).unwrap()).unwrap();
    assert!(p.found);
    assert_eq!(
        h.calls[0].commands,
        vec![cmd(&["GET", "_legion:probe:check-1"])]
    );

    // Read missing
    h.push_ok(vec![RespValue::Bulk(None)]);
    let p: Probed = serde_json::from_value(run(&req, &mut h).unwrap()).unwrap();
    assert!(!p.found);

    // Sync write: NOREPLICAS on first attempt, then succeeds with SET + WAIT on same connection.
    h.calls.clear();
    let mut req_w = base_req("probe", 0, Some(0), dir.path());
    req_w.topology.synchronous = Some(Synchronous {
        count: 1,
        members: vec!["cache-1".into()],
    });
    req_w.probe = Some(Probe::Write("marker_2".into()));
    h.push_err(RespError::Server(
        "NOREPLICAS Not enough good replicas to write.".into(),
    ));
    h.push_ok(vec![RespValue::Simple("OK".into()), RespValue::Integer(1)]);
    let p: Probed = serde_json::from_value(run(&req_w, &mut h).unwrap()).unwrap();
    assert!(p.found);
    assert_eq!(h.sleeps, 1);
    assert_eq!(h.calls.len(), 2);
    assert_eq!(
        h.calls[1].commands[0],
        cmd(&["SET", "_legion:probe:marker_2", "1"])
    );
    assert_eq!(h.calls[1].commands[1][0], "WAIT");
    assert_eq!(h.calls[1].commands[1][1], "1");

    // Sync write fails if WAIT confirms fewer than required replicas
    h.push_ok(vec![RespValue::Simple("OK".into()), RespValue::Integer(0)]);
    let err = run(&req_w, &mut h).unwrap_err();
    assert!(err.message.contains("WAIT confirmed 0 of 1"));

    // Invalid key rejected
    req_w.probe = Some(Probe::Write("bad key!".into()));
    assert!(run(&req_w, &mut h).is_err());
}
