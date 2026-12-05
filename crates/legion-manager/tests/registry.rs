//! End-to-end integration tests for Legion's built-in cluster OCI registry
//! (DESIGN.md §6.10): HTTPS OCI Distribution v2 push/pull via real
//! `legion_image::Client`, cluster CA mTLS & RBAC, scoped Bearer/Basic tokens,
//! `/v2/_catalog` filtering, cross-repository blob mount, OCI 1.1 referrers,
//! `Objects.Apply` cross-namespace `local://` RBAC, mark-and-sweep GC, and
//! Web Console gateway `/api/registry*` endpoints.

use std::sync::Arc;
use std::time::Duration;

use legion_api::registry::{RegistryGcReport, RegistryRepo, RegistryStatus};
use legion_image::{
    Client as ImageClient, ClusterRegistryConfig, ClusterRegistryHandle, Reference,
};
use legion_manager::{Console, Manager, ManagerConfig, Registry, Tls, client_config};
use legion_pki::{CERT_LIFETIME, Ca, Identity, Role};
use legion_proto::v1 as pb;
use legion_proto::v1::cluster_client::ClusterClient;
use legion_proto::v1::objects_client::ObjectsClient;
use tokio::net::TcpListener;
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

fn image_client_for(
    ca_pem: &str,
    registry_addr: &str,
    issued: Option<&legion_pki::Issued>,
) -> ImageClient {
    let handle = ClusterRegistryHandle::new(ClusterRegistryConfig {
        endpoint: registry_addr.to_owned(),
        ca_pem: ca_pem.to_owned(),
        cert_pem: issued.map(|i| i.cert_pem.clone()),
        key_pem: issued.map(|i| i.key_pem.clone()),
    });
    ImageClient::new().unwrap().with_cluster_registry(handle)
}

fn reqwest_ca_client(ca_pem: &str, issued: Option<&legion_pki::Issued>) -> reqwest::Client {
    let _ = tokio_rustls::rustls::crypto::ring::default_provider().install_default();
    let cert = reqwest::Certificate::from_pem(ca_pem.as_bytes()).unwrap();
    let mut b = reqwest::Client::builder()
        .add_root_certificate(cert)
        .timeout(Duration::from_secs(15));
    if let Some(i) = issued {
        let mut combined = i.cert_pem.clone();
        combined.push('\n');
        combined.push_str(&i.key_pem);
        let id = reqwest::Identity::from_pem(combined.as_bytes()).unwrap();
        b = b.identity(id);
    }
    b.build().unwrap()
}

async fn push_test_image(
    client: &ImageClient,
    local_ref: &str,
    layer_bytes: &[u8],
    tmp: &std::path::Path,
) -> (String, String, String) {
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
        .await
        .unwrap();
    client
        .push_blob(&r, &layer_digest, &layer_path, None)
        .await
        .unwrap();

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

    let manifest_digest = client
        .push_document(
            &r,
            manifest_bytes,
            "application/vnd.oci.image.manifest.v1+json",
            None,
        )
        .await
        .unwrap();
    (manifest_digest, config_digest, layer_digest)
}

#[tokio::test]
async fn oci_push_pull_rbac_mount_referrers_gc_and_gateway() {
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
    let config = ManagerConfig {
        tls: Some(Tls {
            ca_pem: ca.cert_pem().into(),
            cert_pem: node.cert_pem,
            key_pem: node.key_pem,
            ca_key_pem: Some(ca.key_pem().into()),
        }),
        name: "m1".into(),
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
        console: Some({
            let c = ca
                .issue_server(
                    &Identity::new("console", Role::Manager),
                    &["localhost".into()],
                    &["127.0.0.1".parse().unwrap()],
                    CERT_LIFETIME,
                )
                .unwrap();
            Console {
                listen: console_addr,
                cert_pem: Some(c.cert_pem),
                key_pem: Some(c.key_pem),
            }
        }),
        ..ManagerConfig::new(dir.path(), &grpc_addr)
    };

    let manager = Manager::open(config).await.unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        let _ = manager
            .serve(grpc_listener, async {
                let _ = stopped.await;
            })
            .await;
    });

    let (admin_tls, admin_issued) = creds(&ca, "admin", Role::Admin);
    let (worker_tls, worker_issued) = creds(&ca, "worker-1", Role::Worker);
    let (alice_tls, alice_issued) = creds(&ca, "alice", Role::User);
    let _ = worker_tls;

    let admin_ch = channel(&grpc_addr, &admin_tls).await;
    let mut admin_cluster = ClusterClient::new(admin_ch.clone());
    let mut admin_objects = ObjectsClient::new(admin_ch.clone());

    admin_cluster.init(pb::InitRequest {}).await.unwrap();

    // Wait for registry endpoint & token signing key to publish.
    let mut reg_status = RegistryStatus::default();
    for _ in 0..40 {
        let r = admin_cluster
            .registry_status(pb::RegistryStatusRequest {})
            .await
            .unwrap()
            .into_inner();
        reg_status = serde_json::from_slice(&r.status_json).unwrap();
        if reg_status.enabled && !reg_status.endpoints.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(reg_status.enabled, "registry should report enabled");
    assert_eq!(reg_status.address, reg_addr.to_string());

    // Create namespaces `team-a` and `team-b`, plus User `alice` with `edit` in `team-a` only.
    for ns in ["default", "team-a", "team-b"] {
        admin_objects
            .apply(obj("Namespace", "", ns, serde_json::json!({})))
            .await
            .unwrap();
    }
    admin_objects
        .apply(obj(
            "RoleBinding",
            "team-a",
            "alice-edit",
            serde_json::json!({
                "user": "alice",
                "role": "edit"
            }),
        ))
        .await
        .unwrap();

    let reg_str = reg_addr.to_string();
    let admin_img = image_client_for(ca.cert_pem(), &reg_str, Some(&admin_issued));
    let worker_img = image_client_for(ca.cert_pem(), &reg_str, Some(&worker_issued));
    let alice_img = image_client_for(ca.cert_pem(), &reg_str, Some(&alice_issued));

    // 1. Admin pushes `local://team-a/app:v1` and `local://team-b/lib:v1` over HTTPS mTLS.
    let (v1_digest, _v1_cfg, v1_layer) = push_test_image(
        &admin_img,
        "local://team-a/app:v1",
        b"team-a app v1 layer payload",
        &blobs_tmp,
    )
    .await;
    let (_lib_digest, _lib_cfg, lib_layer) = push_test_image(
        &admin_img,
        "local://team-b/lib:v1",
        b"team-b secret library layer payload",
        &blobs_tmp,
    )
    .await;

    // 2. Worker pulls `local://team-a/app:v1` (zero secrets, mTLS pull-only),
    //    verifies exact layer bytes, and is REJECTED on push.
    let r_v1 = Reference::parse("local://team-a/app:v1").unwrap();
    let (got_digest, _m) = worker_img
        .manifest(&r_v1, None, &["freebsd"])
        .await
        .unwrap();
    assert_eq!(got_digest, v1_digest);
    let dl_path = blobs_tmp.join("worker-downloaded-layer.bin");
    worker_img
        .blob(&r_v1, &v1_layer, 0, &dl_path, None)
        .await
        .unwrap();
    assert_eq!(
        tokio::fs::read(&dl_path).await.unwrap(),
        b"team-a app v1 layer payload"
    );

    let worker_push_err = worker_img
        .push_document(
            &Reference::parse("local://team-a/app:worker-bad").unwrap(),
            b"{}".to_vec(),
            "application/vnd.oci.image.manifest.v1+json",
            None,
        )
        .await;
    assert!(
        worker_push_err.is_err(),
        "worker mTLS must NOT be allowed to push"
    );

    // 3. `alice` can push & pull in `team-a`, and is DENIED in `team-b`.
    let (_v2_digest, _, _) = push_test_image(
        &alice_img,
        "local://team-a/app:v2",
        b"team-a app v2 layer payload",
        &blobs_tmp,
    )
    .await;
    let alice_tags = alice_img
        .list_tags(&Reference::parse("local://team-a/app:v1").unwrap(), None)
        .await
        .unwrap();
    assert_eq!(alice_tags, vec!["v1", "v2"]);
    let alice_teamb = alice_img
        .list_tags(&Reference::parse("local://team-b/lib:v1").unwrap(), None)
        .await;
    assert!(alice_teamb.is_err(), "alice must NOT read team-b");

    // 4. Scoped token via `Cluster.RegistryToken` + `/v2/_catalog` RBAC filtering.
    let alice_ch = channel(&grpc_addr, &alice_tls).await;
    let mut alice_cluster = ClusterClient::new(alice_ch.clone());
    let mut alice_objects = ObjectsClient::new(alice_ch.clone());
    let tok_resp = alice_cluster
        .registry_token(pb::RegistryTokenRequest {
            namespace: "team-a".into(),
            push: true,
            ttl_secs: 600,
        })
        .await
        .unwrap()
        .into_inner();
    assert!(!tok_resp.token.is_empty());

    let raw_http = reqwest_ca_client(ca.cert_pem(), None);
    let catalog_resp = raw_http
        .get(format!("https://{reg_str}/v2/_catalog"))
        .bearer_auth(&tok_resp.token)
        .send()
        .await
        .unwrap();
    assert_eq!(catalog_resp.status(), reqwest::StatusCode::OK);
    let catalog: serde_json::Value = catalog_resp.json().await.unwrap();
    assert_eq!(
        catalog["repositories"],
        serde_json::json!(["team-a/app"]),
        "catalog must filter out team-b for alice"
    );

    // Basic auth (docker login style) also works on `team-a` and is denied on `team-b`.
    let ok_basic = raw_http
        .get(format!("https://{reg_str}/v2/team-a/app/tags/list"))
        .basic_auth("legion", Some(&tok_resp.token))
        .send()
        .await
        .unwrap();
    assert_eq!(ok_basic.status(), reqwest::StatusCode::OK);
    let denied_basic = raw_http
        .get(format!("https://{reg_str}/v2/team-b/lib/tags/list"))
        .basic_auth("legion", Some(&tok_resp.token))
        .send()
        .await
        .unwrap();
    assert_eq!(denied_basic.status(), reqwest::StatusCode::FORBIDDEN);

    // 5. Cross-repository blob mount: admin succeeds (201), alice without team-b read falls back (202).
    let admin_http = reqwest_ca_client(ca.cert_pem(), Some(&admin_issued));
    let mount_ok = admin_http
        .post(format!(
            "https://{reg_str}/v2/team-a/app/blobs/uploads/?mount={lib_layer}&from=team-b/lib"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(
        mount_ok.status(),
        reqwest::StatusCode::CREATED,
        "admin cross-repo mount should return 201 Created"
    );
    let alice_http = reqwest_ca_client(ca.cert_pem(), Some(&alice_issued));
    let mount_denied = alice_http
        .post(format!(
            "https://{reg_str}/v2/team-a/app/blobs/uploads/?mount={lib_layer}&from=team-b/lib"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(
        mount_denied.status(),
        reqwest::StatusCode::ACCEPTED,
        "unauthorized cross-repo mount must fall back to 202 upload session"
    );

    // 6. OCI 1.1 referrers (`subject` + `GET /v2/<repo>/referrers/<digest>?artifactType=...`)
    //    and cosign `.sig` tag.
    let sbom_manifest = serde_json::json!({
        "schemaVersion": 2,
        "mediaType": "application/vnd.oci.image.manifest.v1+json",
        "artifactType": "application/vnd.example.sbom+json",
        "subject": {
            "mediaType": "application/vnd.oci.image.manifest.v1+json",
            "digest": v1_digest,
            "size": 100
        },
        "config": {
            "mediaType": "application/vnd.oci.empty.v1+json",
            "digest": v1_layer,
            "size": 27
        },
        "layers": []
    })
    .to_string()
    .into_bytes();
    let sbom_digest = legion_image::sha256(&sbom_manifest);
    let put_ref = admin_http
        .put(format!(
            "https://{reg_str}/v2/team-a/app/manifests/{sbom_digest}"
        ))
        .header("content-type", "application/vnd.oci.image.manifest.v1+json")
        .body(sbom_manifest)
        .send()
        .await
        .unwrap();
    assert_eq!(put_ref.status(), reqwest::StatusCode::CREATED);
    assert_eq!(
        put_ref
            .headers()
            .get("oci-subject")
            .and_then(|v| v.to_str().ok()),
        Some(v1_digest.as_str())
    );
    let refs_resp = admin_http
        .get(format!(
            "https://{reg_str}/v2/team-a/app/referrers/{v1_digest}?artifactType=application/vnd.example.sbom%2Bjson"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(refs_resp.status(), reqwest::StatusCode::OK);
    assert_eq!(
        refs_resp
            .headers()
            .get("oci-filters-applied")
            .and_then(|v| v.to_str().ok()),
        Some("artifactType")
    );
    let refs_json: serde_json::Value = refs_resp.json().await.unwrap();
    assert_eq!(refs_json["manifests"].as_array().unwrap().len(), 1);
    assert_eq!(refs_json["manifests"][0]["digest"], sbom_digest);

    // 7. `Objects.Apply` cross-namespace `local://` RBAC check.
    let cross_ns_err = alice_objects
        .apply(obj(
            "Service",
            "team-a",
            "sneaky",
            serde_json::json!({
                "replicas": 1,
                "pod": { "containers": [{ "name": "app", "image": "local://team-b/lib:v1" }] }
            }),
        ))
        .await
        .unwrap_err();
    assert_eq!(
        cross_ns_err.code(),
        tonic::Code::PermissionDenied,
        "alice must not apply a Service referencing team-b's local:// image: {cross_ns_err}"
    );
    alice_objects
        .apply(obj(
            "Service",
            "team-a",
            "web",
            serde_json::json!({
                "replicas": 1,
                "pod": { "containers": [{ "name": "app", "image": "local://team-a/app:v1" }] }
            }),
        ))
        .await
        .unwrap();

    // 8. Mark-and-sweep GC via `Cluster.RegistryDelete` + `Cluster.RegistryGc`.
    let (_orphan_digest, _orphan_cfg, orphan_layer) = push_test_image(
        &admin_img,
        "local://team-a/orphan:1",
        b"orphan layer that GC must sweep cleanly",
        &blobs_tmp,
    )
    .await;
    admin_cluster
        .registry_delete(pb::RegistryDeleteRequest {
            repository: "team-a/orphan".into(),
            reference: "1".into(),
        })
        .await
        .unwrap();

    // Dry-run GC reports reclaimable manifest + blobs without deleting them.
    let dry_resp = admin_cluster
        .registry_gc(pb::RegistryGcRequest {
            dry_run: true,
            grace_secs: 0,
            force_grace: true,
        })
        .await
        .unwrap()
        .into_inner();
    let dry: RegistryGcReport = serde_json::from_slice(&dry_resp.report_json).unwrap();
    assert!(dry.dry_run);
    assert!(
        dry.manifests_removed >= 1,
        "dry-run should find orphan manifest: {dry:?}"
    );
    assert!(
        dry.blobs_removed >= 1,
        "dry-run should find orphan config+layer: {dry:?}"
    );
    assert!(dry.bytes_reclaimed > 0);
    assert!(
        admin_img
            .blob_exists(
                &Reference::parse("local://team-a/orphan:1").unwrap(),
                &orphan_layer,
                None
            )
            .await
            .unwrap(),
        "dry-run must NOT delete blobs"
    );

    // Real GC removes orphan manifest + blobs, while preserving v1, its referrer, v2, and team-b/lib.
    let gc_resp = admin_cluster
        .registry_gc(pb::RegistryGcRequest {
            dry_run: false,
            grace_secs: 0,
            force_grace: true,
        })
        .await
        .unwrap()
        .into_inner();
    let gc: RegistryGcReport = serde_json::from_slice(&gc_resp.report_json).unwrap();
    assert!(!gc.dry_run);
    assert!(gc.manifests_removed >= 1);
    assert!(gc.blobs_removed >= 1);
    assert!(gc.bytes_reclaimed > 0);
    assert!(
        !admin_img
            .blob_exists(
                &Reference::parse("local://team-a/orphan:1").unwrap(),
                &orphan_layer,
                None
            )
            .await
            .unwrap(),
        "real GC must remove unreferenced orphan blob"
    );
    // `team-a/app:v1` + its OCI 1.1 referrer must still exist!
    let refs_after = admin_http
        .get(format!(
            "https://{reg_str}/v2/team-a/app/referrers/{v1_digest}"
        ))
        .send()
        .await
        .unwrap();
    let refs_after_json: serde_json::Value = refs_after.json().await.unwrap();
    assert_eq!(
        refs_after_json["manifests"].as_array().unwrap().len(),
        1,
        "GC must keep OCI 1.1 referrers of live manifests"
    );

    // 9. Web Console Gateway `/api/registry*` endpoints over real HTTPS.
    let code = admin_cluster
        .console_code(pb::ConsoleCodeRequest::default())
        .await
        .unwrap()
        .into_inner()
        .code;
    let console_http = reqwest::Client::builder()
        .add_root_certificate(reqwest::Certificate::from_pem(ca.cert_pem().as_bytes()).unwrap())
        .timeout(Duration::from_secs(15))
        .build()
        .unwrap();
    let console_base = format!("https://{console_addr}");
    let login_res = console_http
        .post(format!("{console_base}/api/login"))
        .header("origin", &console_base)
        .json(&serde_json::json!({ "code": code }))
        .send()
        .await
        .unwrap();
    assert_eq!(login_res.status(), reqwest::StatusCode::OK);
    let cookie = login_res
        .headers()
        .get("set-cookie")
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();

    let me_res = console_http
        .get(format!("{console_base}/api/me"))
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(me_res.status(), reqwest::StatusCode::OK);
    let me: serde_json::Value = me_res.json().await.unwrap();
    let csrf = me["csrf"].as_str().unwrap().to_owned();

    let gw_get = console_http
        .get(format!("{console_base}/api/registry"))
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(gw_get.status(), reqwest::StatusCode::OK);
    let gw_body: serde_json::Value = gw_get.json().await.unwrap();
    let gw_status: RegistryStatus = serde_json::from_value(gw_body["status"].clone()).unwrap();
    let gw_repos: Vec<RegistryRepo> = serde_json::from_value(gw_body["repos"].clone()).unwrap();
    assert!(gw_status.enabled);
    assert!(gw_repos.iter().any(|r| r.name == "team-a/app"));

    let gw_tok = console_http
        .post(format!("{console_base}/api/registry/token"))
        .header("cookie", &cookie)
        .header("origin", &console_base)
        .header("x-legion-csrf", &csrf)
        .json(&serde_json::json!({ "namespace": "team-a", "push": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(gw_tok.status(), reqwest::StatusCode::OK);
    let gw_tok_json: serde_json::Value = gw_tok.json().await.unwrap();
    assert!(!gw_tok_json["token"].as_str().unwrap().is_empty());

    let gw_gc = console_http
        .post(format!("{console_base}/api/registry/gc"))
        .header("cookie", &cookie)
        .header("origin", &console_base)
        .header("x-legion-csrf", &csrf)
        .json(&serde_json::json!({ "dry_run": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(gw_gc.status(), reqwest::StatusCode::OK);

    let gw_del = console_http
        .post(format!("{console_base}/api/registry/delete"))
        .header("cookie", &cookie)
        .header("origin", &console_base)
        .header("x-legion-csrf", &csrf)
        .json(&serde_json::json!({ "repository": "team-a/app", "reference": "v2" }))
        .send()
        .await
        .unwrap();
    assert_eq!(gw_del.status(), reqwest::StatusCode::OK);

    // Shutdown cleanly.
    let _ = stop.send(());
    let _ = tokio::time::timeout(Duration::from_secs(5), task).await;
    let _ = Arc::new(());
}
