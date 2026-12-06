//! End-to-end integration tests for Legion workload identities (DESIGN.md §6.11):
//! - `Dispatcher.IssueWorkloadIdentity` ownership, UID, enabled, and role checks
//! - Authoritative SPIFFE URI SAN + service DNS SANs (never `SERVER_NAME`)
//! - Zero-by-default API RBAC, live `RoleBinding` grant & revocation, cluster-scope denial
//! - Built-in cluster OCI registry mTLS + live `RoleBinding` pull/push/revoke
//! - Unauthenticated OIDC discovery (`/.well-known/openid-configuration`) and
//!   JWKS (`/.well-known/jwks.json`) cryptographically verifying issued ES256 JWTs

use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use legion_api::node::{Capacity, NodeState, NodeStatus, Platform};
use legion_api::quantity::{Bytes, Cpu};
use legion_image::{
    Client as ImageClient, ClusterRegistryConfig, ClusterRegistryHandle, Reference,
};
use legion_manager::{Console, Manager, ManagerConfig, Registry, Tls, client_config};
use legion_pki::{CERT_LIFETIME, Ca, Identity, Role, SERVER_NAME};
use legion_proto::v1 as pb;
use legion_proto::v1::cluster_client::ClusterClient;
use legion_proto::v1::dispatcher_client::DispatcherClient;
use legion_proto::v1::objects_client::ObjectsClient;
use tokio::net::TcpListener;
use tonic::Code;
use tonic::transport::{Channel, ClientTlsConfig};

fn creds(ca: &Ca, name: &str, role: Role) -> (ClientTlsConfig, legion_pki::Issued) {
    let issued = ca.issue(&Identity::new(name, role), CERT_LIFETIME).unwrap();
    let cfg = client_config(ca.cert_pem(), &issued.cert_pem, &issued.key_pem);
    (cfg, issued)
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

fn obj(kind: &str, namespace: &str, name: &str, spec: serde_json::Value) -> pb::ApplyRequest {
    pb::ApplyRequest {
        object: Some(pb::Object {
            kind: kind.into(),
            namespace: namespace.into(),
            name: name.into(),
            spec_json: spec.to_string().into_bytes(),
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn node_status_json() -> Vec<u8> {
    let st = NodeStatus {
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
    };
    serde_json::to_vec(&st).unwrap()
}

fn image_client_for(
    ca_pem: &str,
    registry_addr: &str,
    cert_pem: &str,
    key_pem: &str,
) -> ImageClient {
    let handle = ClusterRegistryHandle::new(ClusterRegistryConfig {
        endpoint: registry_addr.to_owned(),
        ca_pem: ca_pem.to_owned(),
        cert_pem: Some(cert_pem.to_owned()),
        key_pem: Some(key_pem.to_owned()),
    });
    ImageClient::new().unwrap().with_cluster_registry(handle)
}

async fn push_test_image(
    client: &ImageClient,
    local_ref: &str,
    layer_bytes: &[u8],
    tmp: &std::path::Path,
) -> Result<String, legion_image::Error> {
    let r = Reference::parse(local_ref).unwrap();
    let config_bytes = serde_json::json!({
        "architecture": "amd64",
        "os": "freebsd",
        "rootfs": { "type": "layers", "diff_ids": [] }
    })
    .to_string()
    .into_bytes();
    let config_digest = legion_image::sha256(&config_bytes);
    let layer_digest = legion_image::sha256(layer_bytes);

    let cfg_path = tmp.join(format!("cfg-{}.bin", &config_digest[7..19]));
    let layer_path = tmp.join(format!("layer-{}.bin", &layer_digest[7..19]));
    tokio::fs::write(&cfg_path, &config_bytes).await.unwrap();
    tokio::fs::write(&layer_path, layer_bytes).await.unwrap();

    client
        .push_blob(&r, &config_digest, &cfg_path, None)
        .await?;
    client
        .push_blob(&r, &layer_digest, &layer_path, None)
        .await?;

    let manifest_bytes = serde_json::json!({
        "schemaVersion": 2,
        "mediaType": "application/vnd.oci.image.manifest.v1+json",
        "config": {
            "mediaType": "application/vnd.oci.image.config.v1+json",
            "digest": config_digest,
            "size": config_bytes.len()
        },
        "layers": [{
            "mediaType": "application/vnd.oci.image.layer.v1.tar",
            "digest": layer_digest,
            "size": layer_bytes.len()
        }]
    })
    .to_string()
    .into_bytes();

    client
        .push_document(
            &r,
            manifest_bytes,
            "application/vnd.oci.image.manifest.v1+json",
            None,
        )
        .await
}

#[tokio::test]
async fn workload_identity_issuance_rbac_registry_and_oidc_jwks() {
    let _ = tokio_rustls::rustls::crypto::ring::default_provider().install_default();
    let ca = Ca::generate().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let blobs_tmp = dir.path().join("client-blobs");
    std::fs::create_dir_all(&blobs_tmp).unwrap();

    let grpc_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let grpc_addr = grpc_listener.local_addr().unwrap().to_string();
    let reg_addr = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap()
    };
    let console_addr = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap()
    };

    let node = ca
        .issue(&Identity::new("m1", Role::Manager), CERT_LIFETIME)
        .unwrap();
    let console_cert = ca
        .issue_server(
            &Identity::new("console", Role::Manager),
            &["localhost".into()],
            &["127.0.0.1".parse().unwrap()],
            CERT_LIFETIME,
        )
        .unwrap();

    let config = ManagerConfig {
        tls: Some(Tls {
            ca_pem: ca.cert_pem().into(),
            cert_pem: node.cert_pem,
            key_pem: node.key_pem,
            ca_key_pem: Some(ca.key_pem().into()),
        }),
        name: "m1".into(),
        trust_domain: "example.corp".into(),
        registry_loopback: true,
        registry: Some(Registry {
            listen: reg_addr,
            advertise: Some(reg_addr.to_string()),
            dir: Some(dir.path().join("registry-data")),
            s3_target: None,
            s3_prefix: "registry".into(),
            cert_pem: None,
            key_pem: None,
            gc_interval: Duration::ZERO,
        }),
        console: Some(Console {
            listen: console_addr,
            cert_pem: Some(console_cert.cert_pem),
            key_pem: Some(console_cert.key_pem),
        }),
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

    let (admin_tls, admin_issued) = creds(&ca, "admin", Role::Admin);
    let (w1_tls, _) = creds(&ca, "w1", Role::Worker);
    let (w2_tls, _) = creds(&ca, "w2", Role::Worker);

    let admin_ch = channel(&grpc_addr, &admin_tls).await;
    let mut admin_cluster = ClusterClient::new(admin_ch.clone());
    let mut admin_objects = ObjectsClient::new(admin_ch.clone());

    admin_cluster.init(pb::InitRequest {}).await.unwrap();

    // Register w1 (active) and w2 (drained so tasks land on w1).
    let mut w1_disp = DispatcherClient::new(channel(&grpc_addr, &w1_tls).await);
    let mut w2_disp = DispatcherClient::new(channel(&grpc_addr, &w2_tls).await);
    w1_disp
        .register(pb::RegisterRequest {
            node: "w1".into(),
            status_json: node_status_json(),
            ..Default::default()
        })
        .await
        .unwrap();
    w2_disp
        .register(pb::RegisterRequest {
            node: "w2".into(),
            status_json: node_status_json(),
            ..Default::default()
        })
        .await
        .unwrap();
    admin_objects
        .apply(obj(
            "Node",
            "",
            "w2",
            serde_json::json!({ "availability": "drain" }),
        ))
        .await
        .unwrap();

    // Create namespaces `shop` and `other`.
    for ns in ["shop", "other"] {
        admin_objects
            .apply(obj("Namespace", "", ns, serde_json::json!({})))
            .await
            .unwrap();
    }

    // Apply `shop/api` (with workload identity + OIDC JWT) and `shop/plain` (without).
    admin_objects
        .apply(obj(
            "Service",
            "shop",
            "api",
            serde_json::json!({
                "mode": "replicated",
                "replicas": 1,
                "pod": {
                    "identity": {
                        "enabled": true,
                        "ttl": "5m",
                        "token": true,
                        "audiences": ["https://vault.example"]
                    },
                    "containers": [{ "name": "app", "image": "local://shop/demo:v1" }]
                }
            }),
        ))
        .await
        .unwrap();
    admin_objects
        .apply(obj(
            "Service",
            "shop",
            "plain",
            serde_json::json!({
                "mode": "replicated",
                "replicas": 1,
                "pod": {
                    "containers": [{ "name": "app", "image": "local://shop/demo:v1" }]
                }
            }),
        ))
        .await
        .unwrap();

    // Push `local://shop/demo:v1` as admin so the image exists in the built-in registry.
    let admin_img = image_client_for(
        ca.cert_pem(),
        &reg_addr.to_string(),
        &admin_issued.cert_pem,
        &admin_issued.key_pem,
    );
    push_test_image(&admin_img, "local://shop/demo:v1", b"layer-v1", &blobs_tmp)
        .await
        .unwrap();

    // Wait for controller to create tasks for both services on w1.
    let (api_task, plain_task) = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let list = admin_objects
                .list(pb::ListRequest {
                    kind: "Task".into(),
                    namespace: "shop".into(),
                    ..Default::default()
                })
                .await
                .unwrap()
                .into_inner()
                .objects;
            let find = |svc: &str| {
                list.iter()
                    .find(|o| {
                        serde_json::from_slice::<serde_json::Value>(&o.spec_json)
                            .ok()
                            .and_then(|v| v["service"].as_str().map(|s| s == svc))
                            .unwrap_or(false)
                    })
                    .cloned()
            };
            if let (Some(a), Some(p)) = (find("api"), find("plain")) {
                break (a, p);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("tasks created by controller");

    // 1. Security checks on Dispatcher.IssueWorkloadIdentity
    let (key_pem, csr_pem) = legion_pki::request().unwrap();

    // Wrong worker (`w2` does not own `api_task`) -> PermissionDenied
    let err = w2_disp
        .issue_workload_identity(pb::IssueWorkloadIdentityRequest {
            node: "w2".into(),
            namespace: "shop".into(),
            task: api_task.name.clone(),
            uid: api_task.uid.clone(),
            csr_pem: csr_pem.clone(),
        })
        .await
        .unwrap_err();
    assert_eq!(
        err.code(),
        Code::PermissionDenied,
        "non-owner worker: {err}"
    );

    // Wrong UID -> FailedPrecondition
    let err = w1_disp
        .issue_workload_identity(pb::IssueWorkloadIdentityRequest {
            node: "w1".into(),
            namespace: "shop".into(),
            task: api_task.name.clone(),
            uid: "wrong-uid".into(),
            csr_pem: csr_pem.clone(),
        })
        .await
        .unwrap_err();
    assert_eq!(err.code(), Code::FailedPrecondition, "wrong uid: {err}");

    // Disabled identity (`plain_task`) -> FailedPrecondition
    let err = w1_disp
        .issue_workload_identity(pb::IssueWorkloadIdentityRequest {
            node: "w1".into(),
            namespace: "shop".into(),
            task: plain_task.name.clone(),
            uid: plain_task.uid.clone(),
            csr_pem: csr_pem.clone(),
        })
        .await
        .unwrap_err();
    assert_eq!(
        err.code(),
        Code::FailedPrecondition,
        "disabled identity: {err}"
    );

    // Valid request from owning worker `w1` -> succeeds!
    let issued = w1_disp
        .issue_workload_identity(pb::IssueWorkloadIdentityRequest {
            node: "w1".into(),
            namespace: "shop".into(),
            task: api_task.name.clone(),
            uid: api_task.uid.clone(),
            csr_pem,
        })
        .await
        .unwrap()
        .into_inner();

    assert_eq!(issued.spiffe_id, "spiffe://example.corp/ns/shop/svc/api");
    let cert_id = legion_pki::identity_of_pem(&issued.cert_pem).unwrap();
    assert_eq!(cert_id.role, Role::Workload);
    assert_eq!(cert_id.name, "service:shop/api");
    assert_eq!(
        legion_pki::uri_sans(&issued.cert_pem).unwrap(),
        vec!["spiffe://example.corp/ns/shop/svc/api"]
    );
    let dns = legion_pki::dns_names(&issued.cert_pem).unwrap();
    assert!(dns.contains(&"api".to_owned()), "{dns:?}");
    assert!(dns.contains(&"api.shop".to_owned()), "{dns:?}");
    assert!(dns.contains(&"api.shop.legion".to_owned()), "{dns:?}");
    assert!(
        !dns.contains(&SERVER_NAME.to_owned()),
        "must not carry SERVER_NAME: {dns:?}"
    );
    assert!(!issued.token.is_empty(), "OIDC JWT requested");

    // 2. Workload cert calling Legion API: zero access by default, live RBAC & revocation
    let wl_tls = client_config(&issued.ca_pem, &issued.cert_pem, &key_pem);
    let wl_ch = channel(&grpc_addr, &wl_tls).await;
    let mut wl_objects = ObjectsClient::new(wl_ch.clone());
    let mut wl_cluster = ClusterClient::new(wl_ch.clone());
    let mut wl_disp = DispatcherClient::new(wl_ch.clone());

    // Cannot call Dispatcher or ConsoleCode
    let err = wl_disp
        .register(pb::RegisterRequest {
            node: "evil".into(),
            status_json: node_status_json(),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(
        err.code(),
        Code::PermissionDenied,
        "workload on dispatcher: {err}"
    );

    let err = wl_cluster
        .console_code(pb::ConsoleCodeRequest::default())
        .await
        .unwrap_err();
    assert_eq!(
        err.code(),
        Code::PermissionDenied,
        "workload on console_code: {err}"
    );

    // Zero access to Objects before RoleBinding
    let err = wl_objects
        .list(pb::ListRequest {
            kind: "Service".into(),
            namespace: "shop".into(),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(
        err.code(),
        Code::PermissionDenied,
        "no rolebinding yet: {err}"
    );

    // Zero access to built-in cluster registry before RoleBinding
    let wl_img = image_client_for(
        &issued.ca_pem,
        &reg_addr.to_string(),
        &issued.cert_pem,
        &key_pem,
    );
    let demo_ref = Reference::parse("local://shop/demo:v1").unwrap();
    assert!(
        wl_img
            .manifest(&demo_ref, None, &["freebsd"])
            .await
            .is_err(),
        "workload must not pull from registry without RoleBinding"
    );

    // Grant `view` in `shop` to `service:shop/api`
    admin_objects
        .apply(obj(
            "RoleBinding",
            "shop",
            "api-view",
            serde_json::json!({ "user": "service:shop/api", "role": "view" }),
        ))
        .await
        .unwrap();

    // Now `List(Service, shop)` works!
    let svcs = wl_objects
        .list(pb::ListRequest {
            kind: "Service".into(),
            namespace: "shop".into(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_inner()
        .objects;
    assert!(svcs.iter().any(|o| o.name == "api"));

    // Still denied: Secrets in `shop`, mutations in `shop`, `other` namespace, cluster-scoped Node
    assert_eq!(
        wl_objects
            .list(pb::ListRequest {
                kind: "Secret".into(),
                namespace: "shop".into(),
                ..Default::default()
            })
            .await
            .unwrap_err()
            .code(),
        Code::PermissionDenied
    );
    assert_eq!(
        wl_objects
            .apply(obj(
                "Config",
                "shop",
                "c1",
                serde_json::json!({ "data": "aGVsbG8=" })
            ))
            .await
            .unwrap_err()
            .code(),
        Code::PermissionDenied
    );
    assert_eq!(
        wl_objects
            .list(pb::ListRequest {
                kind: "Service".into(),
                namespace: "other".into(),
                ..Default::default()
            })
            .await
            .unwrap_err()
            .code(),
        Code::PermissionDenied
    );
    assert_eq!(
        wl_objects
            .list(pb::ListRequest {
                kind: "Node".into(),
                namespace: String::new(),
                ..Default::default()
            })
            .await
            .unwrap_err()
            .code(),
        Code::PermissionDenied
    );

    // 3. Built-in cluster registry honors live RoleBinding (`view` = pull, `edit` = push)
    wl_img
        .manifest(&demo_ref, None, &["freebsd"])
        .await
        .expect("view allows pull");
    assert!(
        push_test_image(&wl_img, "local://shop/demo:v2", b"layer-v2", &blobs_tmp)
            .await
            .is_err(),
        "view must not allow push"
    );

    admin_objects
        .apply(obj(
            "RoleBinding",
            "shop",
            "api-view",
            serde_json::json!({ "user": "service:shop/api", "role": "edit" }),
        ))
        .await
        .unwrap();
    push_test_image(&wl_img, "local://shop/demo:v2", b"layer-v2", &blobs_tmp)
        .await
        .expect("edit allows push");

    // Live revocation: delete RoleBinding -> API and registry both deny immediately!
    admin_objects
        .delete(pb::DeleteRequest {
            r#ref: Some(pb::ObjectRef {
                kind: "RoleBinding".into(),
                namespace: "shop".into(),
                name: "api-view".into(),
            }),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(
        wl_objects
            .list(pb::ListRequest {
                kind: "Service".into(),
                namespace: "shop".into(),
                ..Default::default()
            })
            .await
            .unwrap_err()
            .code(),
        Code::PermissionDenied,
        "revoked immediately on API"
    );
    assert!(
        wl_img
            .manifest(&demo_ref, None, &["freebsd"])
            .await
            .is_err(),
        "revoked immediately on built-in registry"
    );

    // 4. OIDC discovery + JWKS on HTTPS console gateway cryptographically verifies JWT
    let http = reqwest::Client::builder()
        .add_root_certificate(reqwest::Certificate::from_pem(ca.cert_pem().as_bytes()).unwrap())
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();

    let disc: serde_json::Value = http
        .get(format!(
            "https://{console_addr}/.well-known/openid-configuration"
        ))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        disc["id_token_signing_alg_values_supported"],
        serde_json::json!(["ES256"])
    );
    assert!(
        disc["jwks_uri"]
            .as_str()
            .unwrap()
            .ends_with("/.well-known/jwks.json")
    );

    let jwks: serde_json::Value = http
        .get(format!("https://{console_addr}/.well-known/jwks.json"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();

    let parts: Vec<&str> = issued.token.split('.').collect();
    assert_eq!(parts.len(), 3);
    let hdr: serde_json::Value =
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[0]).unwrap()).unwrap();
    let claims: serde_json::Value =
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[1]).unwrap()).unwrap();
    let sig = URL_SAFE_NO_PAD.decode(parts[2]).unwrap();

    assert_eq!(hdr["alg"], "ES256");
    assert_eq!(claims["sub"], "spiffe://example.corp/ns/shop/svc/api");
    assert_eq!(claims["aud"], serde_json::json!(["https://vault.example"]));
    assert_eq!(claims["legion"]["namespace"], "shop");
    assert_eq!(claims["legion"]["kind"], "service");
    assert_eq!(claims["legion"]["owner"], "api");
    assert_eq!(claims["legion"]["subject"], "service:shop/api");

    let key = jwks["keys"]
        .as_array()
        .unwrap()
        .iter()
        .find(|k| k["kid"] == hdr["kid"])
        .expect("matching kid in JWKS");
    let x = URL_SAFE_NO_PAD.decode(key["x"].as_str().unwrap()).unwrap();
    let y = URL_SAFE_NO_PAD.decode(key["y"].as_str().unwrap()).unwrap();
    let mut pubkey = Vec::with_capacity(65);
    pubkey.push(0x04);
    pubkey.extend_from_slice(&x);
    pubkey.extend_from_slice(&y);
    let signing_input = format!("{}.{}", parts[0], parts[1]);
    ring::signature::UnparsedPublicKey::new(&ring::signature::ECDSA_P256_SHA256_FIXED, &pubkey)
        .verify(signing_input.as_bytes(), &sig)
        .expect("ES256 workload JWT verifies against /.well-known/jwks.json");

    let _ = stop.send(());
    let _ = srv.await;
}
