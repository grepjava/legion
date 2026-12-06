//! End-to-end integration tests for external & `age`-encrypted `Secret`s and
//! `Service.spec.update.rollOnDataChange` (DESIGN.md §6.12):
//! - HashiCorp Vault / OpenBao (KV v2 + KV v1, `X-Vault-Token`, failure retention,
//!   `AlertKind::ExternalSecretSyncFailed` raise & clear, recovery sync)
//! - AWS Secrets Manager (SigV4 `AWS4-HMAC-SHA256` + `X-Amz-Target`, `SecretString`
//!   JSON field extraction + `SecretBinary`)
//! - S3-compatible object (inline namespace-scoped config + cluster `BackupTarget`)
//! - `age` v1 ASCII-armored decryption via same-namespace `keySecret` + live update
//! - `Objects.Apply` `keep_markers` idempotency (preserving synced `data` & `syncRequestedAt`)
//! - `BackupTarget` read RBAC gate on `s3.target` for non-admin callers
//! - Automatic rolling update (`rollOnDataChange: true`) vs opt-out (`false`) when a
//!   referenced external `Secret` rotates

use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use age::secrecy::ExposeSecret;
use axum::Router;
use axum::body::Bytes as AxumBytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use legion_api::data::{DataSpec, ExternalSecretState, ExternalSecretStatus, LABEL_DATA_DIGEST};
use legion_api::node::{Capacity, NodeState, NodeStatus, Platform};
use legion_api::quantity::{Bytes, Cpu};
use legion_api::task::{TaskState, TaskStatus};
use legion_manager::{Manager, ManagerConfig, Tls, client_config};
use legion_pki::{CERT_LIFETIME, Ca, Identity, Role};
use legion_proto::v1 as pb;
use legion_proto::v1::cluster_client::ClusterClient;
use legion_proto::v1::objects_client::ObjectsClient;
use tokio::net::TcpListener;
use tonic::Code;
use tonic::transport::{Channel, ClientTlsConfig};

fn creds(ca: &Ca, name: &str, role: Role) -> ClientTlsConfig {
    let issued = ca.issue(&Identity::new(name, role), CERT_LIFETIME).unwrap();
    client_config(ca.cert_pem(), &issued.cert_pem, &issued.key_pem)
}

async fn channel(addr: &str, tls: &ClientTlsConfig) -> Channel {
    Channel::from_shared(format!("https://{addr}"))
        .unwrap()
        .tls_config(tls.clone())
        .unwrap()
        .connect()
        .await
        .unwrap()
}

fn apply_req(kind: &str, ns: &str, name: &str, spec: serde_json::Value) -> pb::ApplyRequest {
    pb::ApplyRequest {
        object: Some(pb::Object {
            kind: kind.into(),
            namespace: ns.into(),
            name: name.into(),
            spec_json: spec.to_string().into_bytes(),
            ..Default::default()
        }),
        ..Default::default()
    }
}

async fn get_obj(
    objs: &mut ObjectsClient<Channel>,
    kind: &str,
    ns: &str,
    name: &str,
) -> pb::Object {
    objs.get(pb::ObjectRef {
        kind: kind.into(),
        namespace: ns.into(),
        name: name.into(),
    })
    .await
    .unwrap()
    .into_inner()
}

fn secret_bytes_and_status(obj: &pb::Object) -> (Option<Vec<u8>>, ExternalSecretStatus) {
    let spec: DataSpec = serde_json::from_slice(&obj.spec_json).unwrap();
    let bytes = spec.synced_bytes().unwrap();
    let status: ExternalSecretStatus = if obj.status_json.is_empty() {
        ExternalSecretStatus::default()
    } else {
        serde_json::from_slice(&obj.status_json).unwrap_or_default()
    };
    (bytes, status)
}

async fn wait_for<F, Fut, T>(timeout: Duration, mut f: F) -> T
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Option<T>>,
{
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if let Some(v) = f().await {
            return v;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out after {timeout:?} waiting for condition"
        );
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
}

fn age_encrypt_armored(recipient: &age::x25519::Recipient, plaintext: &[u8]) -> String {
    let encryptor =
        age::Encryptor::with_recipients(std::iter::once(recipient as &dyn age::Recipient)).unwrap();
    let mut out = Vec::new();
    let armor =
        age::armor::ArmoredWriter::wrap_output(&mut out, age::armor::Format::AsciiArmor).unwrap();
    let mut writer = encryptor.wrap_output(armor).unwrap();
    writer.write_all(plaintext).unwrap();
    writer.finish().unwrap().finish().unwrap();
    String::from_utf8(out).unwrap()
}

#[derive(Clone, Default)]
struct MockState {
    vault_fail: bool,
    vault_v2_password: String,
    vault_v1_token: String,
    vault_seen_tokens: Vec<String>,
    aws_seen_targets: Vec<String>,
    aws_seen_auths: Vec<String>,
    s3_objects: std::collections::BTreeMap<String, Vec<u8>>,
}

async fn start_mock_providers(state: Arc<Mutex<MockState>>) -> String {
    let app = Router::new()
        // Vault KV v2
        .route(
            "/v1/secret/data/db",
            get(|State(st): State<Arc<Mutex<MockState>>>, headers: HeaderMap| async move {
                let tok = headers
                    .get("x-vault-token")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_owned();
                let mut g = st.lock().unwrap();
                g.vault_seen_tokens.push(tok.clone());
                if tok != "root-vault-token" {
                    return (StatusCode::FORBIDDEN, "bad token".to_owned());
                }
                if g.vault_fail {
                    return (StatusCode::INTERNAL_SERVER_ERROR, "vault down".to_owned());
                }
                let body = serde_json::json!({
                    "data": {
                        "data": {
                            "password": g.vault_v2_password,
                            "user": "app"
                        },
                        "metadata": { "version": 1 }
                    }
                })
                .to_string();
                (StatusCode::OK, body)
            }),
        )
        // Vault KV v1
        .route(
            "/v1/kv1/api",
            get(|State(st): State<Arc<Mutex<MockState>>>, headers: HeaderMap| async move {
                let tok = headers
                    .get("x-vault-token")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_owned();
                let g = st.lock().unwrap();
                if tok != "root-vault-token" {
                    return (StatusCode::FORBIDDEN, "bad token".to_owned());
                }
                let body = serde_json::json!({
                    "data": { "token": g.vault_v1_token }
                })
                .to_string();
                (StatusCode::OK, body)
            }),
        )
        // AWS Secrets Manager
        .route(
            "/",
            post(
                |State(st): State<Arc<Mutex<MockState>>>, headers: HeaderMap, body: AxumBytes| async move {
                    let target = headers
                        .get("x-amz-target")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_owned();
                    let auth = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_owned();
                    {
                        let mut g = st.lock().unwrap();
                        g.aws_seen_targets.push(target.clone());
                        g.aws_seen_auths.push(auth.clone());
                    }
                    if target != "secretsmanager.GetSecretValue"
                        || !auth.starts_with("AWS4-HMAC-SHA256 ")
                    {
                        return (StatusCode::BAD_REQUEST, "bad aws headers".to_owned());
                    }
                    let req: serde_json::Value =
                        serde_json::from_slice(&body).unwrap_or_default();
                    let id = req.get("SecretId").and_then(|v| v.as_str()).unwrap_or("");
                    match id {
                        "prod/db" => (
                            StatusCode::OK,
                            serde_json::json!({
                                "SecretString": "{\"url\":\"postgres://db:5432/app\"}"
                            })
                            .to_string(),
                        ),
                        "prod/bin" => (
                            StatusCode::OK,
                            serde_json::json!({
                                "SecretBinary": STANDARD.encode(b"\x01\x02binary-secret\x03")
                            })
                            .to_string(),
                        ),
                        _ => (StatusCode::NOT_FOUND, "not found".to_owned()),
                    }
                },
            ),
        )
        // S3 path-style GET /{bucket}/{*key}
        .route(
            "/{bucket}/{*key}",
            get(
                |State(st): State<Arc<Mutex<MockState>>>,
                 headers: HeaderMap,
                 axum::extract::Path((bucket, key)): axum::extract::Path<(String, String)>| async move {
                    let auth = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    if !auth.starts_with("AWS4-HMAC-SHA256 ") {
                        return (StatusCode::FORBIDDEN, Vec::new());
                    }
                    let full = format!("{bucket}/{key}");
                    let g = st.lock().unwrap();
                    match g.s3_objects.get(&full) {
                        Some(bytes) => (StatusCode::OK, bytes.clone()),
                        None => (StatusCode::NOT_FOUND, Vec::new()),
                    }
                },
            ),
        )
        .with_state(state);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn external_secrets_providers_failure_retention_rbac_and_auto_rollout() {
    let _ = tokio_rustls::rustls::crypto::ring::default_provider().install_default();
    let ca = Ca::generate().unwrap();
    let dir = tempfile::tempdir().unwrap();

    let grpc_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let grpc_addr = grpc_listener.local_addr().unwrap().to_string();
    let node_cert = ca
        .issue(&Identity::new("m1", Role::Manager), CERT_LIFETIME)
        .unwrap();

    let config = ManagerConfig {
        tls: Some(Tls {
            ca_pem: ca.cert_pem().into(),
            cert_pem: node_cert.cert_pem,
            key_pem: node_cert.key_pem,
            ca_key_pem: Some(ca.key_pem().into()),
        }),
        name: "m1".into(),
        ..ManagerConfig::new(dir.path(), &grpc_addr)
    };

    let manager = Manager::open(config).await.unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let srv = tokio::spawn(async move {
        let _ = manager
            .serve(grpc_listener, async {
                let _ = stopped.await;
            })
            .await;
    });

    let admin_ch = channel(&grpc_addr, &creds(&ca, "admin", Role::Admin)).await;
    let mut objs = ObjectsClient::new(admin_ch.clone());
    let mut cluster = ClusterClient::new(admin_ch.clone());
    cluster.init(pb::InitRequest {}).await.unwrap();

    // Start mock Vault / AWS / S3 HTTP server.
    let mock_state = Arc::new(Mutex::new(MockState {
        vault_fail: false,
        vault_v2_password: "pw-v1".into(),
        vault_v1_token: "kv1-tok".into(),
        s3_objects: [
            (
                "secrets-bkt/app/inline.txt".into(),
                b"inline-s3-val".to_vec(),
            ),
            (
                "bt-bkt/pfx/app/target.txt".into(),
                b"target-s3-val".to_vec(),
            ),
        ]
        .into_iter()
        .collect(),
        ..Default::default()
    }));
    let base_url = start_mock_providers(mock_state.clone()).await;

    // Seed auth secrets in namespace `default` and a BackupTarget in cluster scope.
    objs.apply(apply_req(
        "Secret",
        "default",
        "vault-tok",
        serde_json::json!({ "text": "root-vault-token\n" }),
    ))
    .await
    .unwrap();
    objs.apply(apply_req(
        "Secret",
        "default",
        "aws-cred",
        serde_json::json!({ "text": "AKIAEXAMPLE\nsupersecretkey" }),
    ))
    .await
    .unwrap();
    objs.apply(apply_req("Namespace", "", "ops", serde_json::json!({})))
        .await
        .unwrap();
    objs.apply(apply_req(
        "Secret",
        "ops",
        "bt-s3-secret",
        serde_json::json!({ "text": "bt-secret-key" }),
    ))
    .await
    .unwrap();
    objs.apply(apply_req(
        "BackupTarget",
        "",
        "corp-s3",
        serde_json::json!({
            "s3": {
                "endpoint": base_url.clone(),
                "region": "us-east-1",
                "bucket": "bt-bkt",
                "prefix": "pfx",
                "accessKeyId": "AKIABT",
                "secretKeySecret": { "namespace": "ops", "name": "bt-s3-secret" }
            }
        }),
    ))
    .await
    .unwrap();

    // 1. Vault KV v2 + KV v1 sync.
    objs.apply(apply_req(
        "Secret",
        "default",
        "db-pass",
        serde_json::json!({
            "external": {
                "refreshInterval": "10s",
                "vault": {
                    "addr": base_url,
                    "path": "secret/data/db",
                    "key": "password",
                    "authSecret": "vault-tok"
                }
            }
        }),
    ))
    .await
    .unwrap();
    objs.apply(apply_req(
        "Secret",
        "default",
        "api-tok",
        serde_json::json!({
            "external": {
                "refreshInterval": "10s",
                "vault": {
                    "addr": base_url,
                    "path": "kv1/api",
                    "key": "token",
                    "authSecret": "vault-tok"
                }
            }
        }),
    ))
    .await
    .unwrap();

    // 2. AWS Secrets Manager (SecretString JSON key + SecretBinary).
    objs.apply(apply_req(
        "Secret",
        "default",
        "aws-db-url",
        serde_json::json!({
            "external": {
                "refreshInterval": "60s",
                "aws": {
                    "region": "us-east-1",
                    "secretId": "prod/db",
                    "key": "url",
                    "authSecret": "aws-cred",
                    "endpoint": base_url.clone()
                }
            }
        }),
    ))
    .await
    .unwrap();
    objs.apply(apply_req(
        "Secret",
        "default",
        "aws-bin",
        serde_json::json!({
            "external": {
                "refreshInterval": "60s",
                "aws": {
                    "region": "us-east-1",
                    "secretId": "prod/bin",
                    "authSecret": "aws-cred",
                    "endpoint": base_url.clone()
                }
            }
        }),
    ))
    .await
    .unwrap();

    // 3. S3 inline + BackupTarget.
    objs.apply(apply_req(
        "Secret",
        "default",
        "s3-inline",
        serde_json::json!({
            "external": {
                "refreshInterval": "60s",
                "s3": {
                    "endpoint": base_url.clone(),
                    "region": "us-east-1",
                    "bucket": "secrets-bkt",
                    "key": "app/inline.txt",
                    "authSecret": "aws-cred"
                }
            }
        }),
    ))
    .await
    .unwrap();
    objs.apply(apply_req(
        "Secret",
        "default",
        "s3-target",
        serde_json::json!({
            "external": {
                "refreshInterval": "60s",
                "s3": {
                    "target": "corp-s3",
                    "key": "app/target.txt"
                }
            }
        }),
    ))
    .await
    .unwrap();

    // 4. `age` v1 decryption using same-namespace keySecret.
    let age_id = age::x25519::Identity::generate();
    let age_pub = age_id.to_public();
    objs.apply(apply_req(
        "Secret",
        "default",
        "age-key",
        serde_json::json!({ "text": age_id.to_string().expose_secret().to_owned() }),
    ))
    .await
    .unwrap();
    let ct_v1 = age_encrypt_armored(&age_pub, b"age-plaintext-v1");
    objs.apply(apply_req(
        "Secret",
        "default",
        "age-sec",
        serde_json::json!({
            "external": {
                "age": {
                    "keySecret": "age-key",
                    "ciphertext": ct_v1
                }
            }
        }),
    ))
    .await
    .unwrap();

    // Wait for all 7 external secrets to sync!
    for (name, expected) in [
        ("db-pass", b"pw-v1".as_slice()),
        ("api-tok", b"kv1-tok".as_slice()),
        ("aws-db-url", b"postgres://db:5432/app".as_slice()),
        ("aws-bin", b"\x01\x02binary-secret\x03".as_slice()),
        ("s3-inline", b"inline-s3-val".as_slice()),
        ("s3-target", b"target-s3-val".as_slice()),
        ("age-sec", b"age-plaintext-v1".as_slice()),
    ] {
        let o = objs.clone();
        let mut last_st = None;
        let res = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let mut o2 = o.clone();
                let obj = get_obj(&mut o2, "Secret", "default", name).await;
                let (bytes, st) = secret_bytes_and_status(&obj);
                if st.state == ExternalSecretState::Synced && bytes.as_deref() == Some(expected) {
                    assert!(st.digest.starts_with("sha256:"));
                    assert!(st.last_sync.as_deref().is_some_and(|s| !s.is_empty()));
                    return;
                }
                last_st = Some((bytes, st));
                tokio::time::sleep(Duration::from_millis(80)).await;
            }
        })
        .await;
        if res.is_err() {
            panic!("timed out on {name}: last={last_st:?}");
        }
    }

    // Verify AWS SigV4 & Vault headers were actually sent.
    {
        let g = mock_state.lock().unwrap();
        assert!(g.vault_seen_tokens.iter().any(|t| t == "root-vault-token"));
        assert!(
            g.aws_seen_targets
                .iter()
                .any(|t| t == "secretsmanager.GetSecretValue")
        );
        assert!(
            g.aws_seen_auths
                .iter()
                .any(|a| a.starts_with("AWS4-HMAC-SHA256 "))
        );
    }

    // 5. `keep_markers` idempotency: re-applying `db-pass` with no `data` preserves synced bytes!
    let reapplied = objs
        .apply(apply_req(
            "Secret",
            "default",
            "db-pass",
            serde_json::json!({
                "external": {
                    "refreshInterval": "10s",
                    "vault": {
                        "addr": base_url,
                        "path": "secret/data/db",
                        "key": "password",
                        "authSecret": "vault-tok"
                    }
                }
            }),
        ))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(
        reapplied.result,
        pb::ApplyResult::Unchanged as i32,
        "idempotent re-apply should report unchanged"
    );
    let after_reapply = get_obj(&mut objs, "Secret", "default", "db-pass").await;
    let (bytes_after, _) = secret_bytes_and_status(&after_reapply);
    assert_eq!(bytes_after.as_deref(), Some(b"pw-v1".as_slice()));

    // 6. RBAC: a namespace-scoped admin without BackupTarget read permission cannot create `s3.target`.
    objs.apply(apply_req(
        "RoleBinding",
        "default",
        "alice-ns-admin",
        serde_json::json!({ "user": "alice", "role": "admin" }),
    ))
    .await
    .unwrap();
    let alice_ch = channel(&grpc_addr, &creds(&ca, "alice", Role::User)).await;
    let mut alice_objs = ObjectsClient::new(alice_ch);
    let denied = alice_objs
        .apply(apply_req(
            "Secret",
            "default",
            "unauth-target",
            serde_json::json!({
                "external": {
                    "s3": { "target": "corp-s3", "key": "app/target.txt" }
                }
            }),
        ))
        .await
        .unwrap_err();
    assert_eq!(denied.code(), Code::PermissionDenied, "{denied}");

    // 7. Failure retention + ExternalSecretSyncFailed alert + recovery.
    mock_state.lock().unwrap().vault_fail = true;
    // Trigger immediate resync via syncRequestedAt.
    objs.apply(apply_req(
        "Secret",
        "default",
        "db-pass",
        serde_json::json!({
            "external": {
                "refreshInterval": "10s",
                "syncRequestedAt": "2026-12-06T00:00:01Z",
                "vault": {
                    "addr": base_url,
                    "path": "secret/data/db",
                    "key": "password",
                    "authSecret": "vault-tok"
                }
            }
        }),
    ))
    .await
    .unwrap();

    wait_for(Duration::from_secs(10), || {
        let mut o = objs.clone();
        async move {
            let obj = get_obj(&mut o, "Secret", "default", "db-pass").await;
            let (bytes, st) = secret_bytes_and_status(&obj);
            if st.state == ExternalSecretState::Error {
                // Last known good bytes MUST be retained!
                assert_eq!(bytes.as_deref(), Some(b"pw-v1".as_slice()));
                assert!(
                    st.message.contains("500"),
                    "unexpected error msg: {}",
                    st.message
                );
                Some(())
            } else {
                None
            }
        }
    })
    .await;

    // Alert stream MUST emit `external-secret-sync-failed` for default/db-pass.
    let mut alert_stream = cluster
        .watch_alerts(pb::AlertsRequest {
            namespace: "default".into(),
        })
        .await
        .unwrap()
        .into_inner();
    tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(snap) = alert_stream.message().await.unwrap() {
            if snap.alerts.iter().any(|a| {
                a.kind == "external-secret-sync-failed"
                    && a.object == "Secret/db-pass"
                    && a.namespace == "default"
            }) {
                return;
            }
        }
        panic!("alert stream closed before external-secret-sync-failed appeared");
    })
    .await
    .expect("timed out waiting for external-secret-sync-failed alert");

    // 8. Register a Ready worker node + two Services consuming `db-pass`:
    //    `svc-auto` (rollOnDataChange: true) and `svc-static` (rollOnDataChange: false).
    let mut node_obj = pb::Object {
        kind: "Node".into(),
        namespace: String::new(),
        name: "w1".into(),
        spec_json: b"{}".to_vec(),
        status_json: serde_json::to_vec(&NodeStatus {
            state: NodeState::Ready,
            allocatable: Capacity {
                cpu: Cpu(4000),
                memory: Bytes(8 * 1024 * 1024 * 1024),
            },
            platform: Platform {
                os: "freebsd".into(),
                arch: "amd64".into(),
                ..Default::default()
            },
            protocol: legion_api::protocol::Protocol::current(),
            ..Default::default()
        })
        .unwrap(),
        ..Default::default()
    };
    // Apply Node then update its status as worker w1? Admin can apply Node status via dispatcher or store.
    // Even simpler: apply Service directly and check the controller creates tasks once node is Ready!
    let _ = &mut node_obj;
    let w1_ch = channel(&grpc_addr, &creds(&ca, "w1", Role::Worker)).await;
    let mut disp = legion_proto::v1::dispatcher_client::DispatcherClient::new(w1_ch);
    disp.register(pb::RegisterRequest {
        node: "w1".into(),
        status_json: node_obj.status_json.clone(),
        ..Default::default()
    })
    .await
    .unwrap();

    for (svc_name, roll) in [("svc-auto", true), ("svc-static", false)] {
        objs.apply(apply_req(
            "Service",
            "default",
            svc_name,
            serde_json::json!({
                "replicas": 1,
                "update": {
                    "parallelism": 1,
                    "delay": "0s",
                    "monitor": "0s",
                    "order": "stop-first",
                    "rollOnDataChange": roll
                },
                "pod": {
                    "containers": [{
                        "name": "app",
                        "image": "app:v1",
                        "secrets": [{ "name": "db-pass", "target": "/run/secrets/db-pass" }]
                    }]
                }
            }),
        ))
        .await
        .unwrap();
    }

    // Wait for controller to create initial tasks for both services and mark them Running.
    let (auto_t1, auto_u1, static_t1, static_u1, digest_v1) =
        wait_for(Duration::from_secs(10), || {
            let mut o = objs.clone();
            async move {
                let list = o
                    .list(pb::ListRequest {
                        kind: "Task".into(),
                        namespace: "default".into(),
                        ..Default::default()
                    })
                    .await
                    .unwrap()
                    .into_inner();
                let auto = list.objects.iter().find(|t| {
                    t.labels.get("legion.service").map(String::as_str) == Some("svc-auto")
                })?;
                let stat = list.objects.iter().find(|t| {
                    t.labels.get("legion.service").map(String::as_str) == Some("svc-static")
                })?;
                let d = auto.labels.get(LABEL_DATA_DIGEST)?.clone();
                assert!(!stat.labels.contains_key(LABEL_DATA_DIGEST));
                Some((
                    auto.name.clone(),
                    auto.uid.clone(),
                    stat.name.clone(),
                    stat.uid.clone(),
                    d,
                ))
            }
        })
        .await;

    // Report both initial tasks as Running so the controller considers them settled.
    for (tname, tuid) in [(&auto_t1, &auto_u1), (&static_t1, &static_u1)] {
        disp.report(pb::ReportRequest {
            node: "w1".into(),
            namespace: "default".into(),
            name: tname.clone(),
            uid: tuid.clone(),
            status_json: serde_json::to_vec(&TaskStatus {
                state: TaskState::Running,
                ..Default::default()
            })
            .unwrap(),
        })
        .await
        .unwrap();
    }

    // Recover Vault with a rotated password `pw-v2` and trigger sync.
    {
        let mut g = mock_state.lock().unwrap();
        g.vault_fail = false;
        g.vault_v2_password = "pw-v2".into();
    }
    objs.apply(apply_req(
        "Secret",
        "default",
        "db-pass",
        serde_json::json!({
            "external": {
                "refreshInterval": "10s",
                "syncRequestedAt": "2026-12-06T00:00:02Z",
                "vault": {
                    "addr": base_url,
                    "path": "secret/data/db",
                    "key": "password",
                    "authSecret": "vault-tok"
                }
            }
        }),
    ))
    .await
    .unwrap();

    // Wait for `db-pass` to sync `pw-v2` and clear error state.
    wait_for(Duration::from_secs(10), || {
        let mut o = objs.clone();
        async move {
            let obj = get_obj(&mut o, "Secret", "default", "db-pass").await;
            let (bytes, st) = secret_bytes_and_status(&obj);
            if st.state == ExternalSecretState::Synced
                && bytes.as_deref() == Some(b"pw-v2".as_slice())
            {
                Some(())
            } else {
                None
            }
        }
    })
    .await;

    // Alert MUST clear once `db-pass` recovers.
    tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(snap) = alert_stream.message().await.unwrap() {
            if !snap.alerts.iter().any(|a| {
                a.kind == "external-secret-sync-failed"
                    && a.object == "Secret/db-pass"
                    && a.namespace == "default"
            }) {
                return;
            }
        }
        panic!("alert stream closed before external-secret-sync-failed cleared");
    })
    .await
    .expect("timed out waiting for external-secret-sync-failed alert to clear");

    // Controller MUST stop `auto_t1` (stop-first); simulate worker finishing stop,
    // then verify a NEW task with a NEW `legion.data-digest` is created for `svc-auto`,
    // while `svc-static` keeps `static_t1` untouched!
    wait_for(Duration::from_secs(10), || {
        let mut o = objs.clone();
        let mut d = disp.clone();
        let auto_t1 = auto_t1.clone();
        let digest_v1 = digest_v1.clone();
        async move {
            let list = o
                .list(pb::ListRequest {
                    kind: "Task".into(),
                    namespace: "default".into(),
                    ..Default::default()
                })
                .await
                .unwrap()
                .into_inner();
            for t in &list.objects {
                if t.name == auto_t1 {
                    let spec: legion_api::task::TaskSpec =
                        serde_json::from_slice(&t.spec_json).unwrap();
                    if spec.desired_state == legion_api::task::DesiredState::Shutdown {
                        let _ = d
                            .report(pb::ReportRequest {
                                node: "w1".into(),
                                namespace: "default".into(),
                                name: t.name.clone(),
                                uid: t.uid.clone(),
                                status_json: serde_json::to_vec(&TaskStatus {
                                    state: TaskState::Shutdown,
                                    ..Default::default()
                                })
                                .unwrap(),
                            })
                            .await;
                    }
                }
            }
            let new_auto = list.objects.iter().find(|t| {
                t.labels.get("legion.service").map(String::as_str) == Some("svc-auto")
                    && t.name != auto_t1
                    && t.labels.get(LABEL_DATA_DIGEST).map(String::as_str)
                        != Some(digest_v1.as_str())
            })?;
            assert!(new_auto.labels.contains_key(LABEL_DATA_DIGEST));
            Some(())
        }
    })
    .await;

    // Verify `svc-static` was NOT rolled.
    let static_tasks: Vec<_> = objs
        .list(pb::ListRequest {
            kind: "Task".into(),
            namespace: "default".into(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_inner()
        .objects
        .into_iter()
        .filter(|t| t.labels.get("legion.service").map(String::as_str) == Some("svc-static"))
        .collect();
    assert_eq!(static_tasks.len(), 1);
    assert_eq!(static_tasks[0].name, static_t1);

    // 9. Update `age-sec` ciphertext -> leader re-decrypts automatically.
    let ct_v2 = age_encrypt_armored(&age_pub, b"age-plaintext-v2");
    objs.apply(apply_req(
        "Secret",
        "default",
        "age-sec",
        serde_json::json!({
            "external": {
                "age": {
                    "keySecret": "age-key",
                    "ciphertext": ct_v2
                }
            }
        }),
    ))
    .await
    .unwrap();
    wait_for(Duration::from_secs(10), || {
        let mut o = objs.clone();
        async move {
            let obj = get_obj(&mut o, "Secret", "default", "age-sec").await;
            let (bytes, st) = secret_bytes_and_status(&obj);
            if st.state == ExternalSecretState::Synced
                && bytes.as_deref() == Some(b"age-plaintext-v2".as_slice())
            {
                Some(())
            } else {
                None
            }
        }
    })
    .await;

    let _ = stop.send(());
    let _ = srv.await;
}
