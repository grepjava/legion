//! End-to-end manager integration test for request-based autoscaling and
//! scale-to-zero (DESIGN.md §6.13):
//! - `HeartbeatRequest.ingress_json` aggregates per-service RPS, concurrent
//!   in-flight requests, and p95 latency histogram into the leader's autoscaler
//!   and Prometheus `/metrics`.
//! - `Dispatcher.Endpoints` advertises `scale_to_zero` (`wakeTimeout`,
//!   `maxWakeQueue`) for `min: 0` Services and clears it when stopped.
//! - After `idleTimeout` with zero traffic, the Service scales to `0`
//!   (`status.autoscale.scaledToZero == true`, `legion_service_scaled_to_zero == 1`).
//! - `Dispatcher.WakeService` returns `accepted: true` and wakes `0 -> 1` in
//!   sub-second latency; returns `accepted: false` for stopped Services.

use std::time::Duration;

use futures::StreamExt;
use legion_api::dispatch::{
    Endpoints, LATENCY_BUCKET_COUNT, ServiceIngressMetrics, latency_bucket,
};
use legion_api::node::{Capacity, NodeState, NodeStatus, Platform};
use legion_api::quantity::{Bytes, Cpu};
use legion_manager::{Manager, ManagerConfig, Tls, client_config};
use legion_pki::{CERT_LIFETIME, Ca, Identity, Role};
use legion_proto::v1 as pb;
use legion_proto::v1::cluster_client::ClusterClient;
use legion_proto::v1::dispatcher_client::DispatcherClient;
use legion_proto::v1::objects_client::ObjectsClient;
use tokio::net::TcpListener;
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

async fn get_service_status(
    objs: &mut ObjectsClient<Channel>,
    ns: &str,
    name: &str,
) -> serde_json::Value {
    let obj = objs
        .get(pb::ObjectRef {
            kind: "Service".into(),
            namespace: ns.into(),
            name: name.into(),
        })
        .await
        .unwrap()
        .into_inner();
    if obj.status_json.is_empty() {
        serde_json::json!({})
    } else {
        serde_json::from_slice(&obj.status_json).unwrap()
    }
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

#[tokio::test]
async fn ingress_heartbeat_autoscale_metrics_endpoints_and_wake_service() {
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
    let metrics = manager.metrics();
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

    let worker_ch = channel(&grpc_addr, &creds(&ca, "w1", Role::Worker)).await;
    let mut disp = DispatcherClient::new(worker_ch);

    // Register worker w1.
    let node_status = NodeStatus {
        state: NodeState::Ready,
        addr: "127.0.0.1".into(),
        platform: Platform {
            os: "freebsd".into(),
            arch: "amd64".into(),
            ..Default::default()
        },
        allocatable: Capacity {
            cpu: Cpu(4000),
            memory: Bytes(4 << 30),
        },
        protocol: legion_api::protocol::Protocol::current(),
        ..Default::default()
    };
    disp.register(pb::RegisterRequest {
        node: "w1".into(),
        status_json: serde_json::to_vec(&node_status).unwrap(),
        ..Default::default()
    })
    .await
    .unwrap();

    // Create namespace and scale-to-zero Service with RPS/concurrency/p95 targets.
    objs.apply(apply_req("Namespace", "", "shop", serde_json::json!({})))
        .await
        .unwrap();
    let svc_spec = serde_json::json!({
        "replicas": 1,
        "autoscale": {
            "min": 0,
            "max": 4,
            "rps": 10,
            "concurrency": 5,
            "p95Latency": "100ms",
            "downDelay": "2s",
            "idleTimeout": "2s",
            "wakeTimeout": "15s",
            "maxWakeQueue": 64
        },
        "pod": {
            "containers": [{
                "name": "web",
                "image": "app:1",
                "ports": [{ "name": "http", "containerPort": 8080 }]
            }]
        },
        "endpoint": {
            "ports": [{ "port": 80, "targetPort": "http" }]
        }
    });
    objs.apply(apply_req("Service", "shop", "api", svc_spec.clone()))
        .await
        .unwrap();

    // 1. Dispatcher.Endpoints advertises scale_to_zero config for shop/api.
    let mut ep_stream = disp
        .endpoints(pb::EndpointsRequest { node: "w1".into() })
        .await
        .unwrap()
        .into_inner();
    let ep_cfg = tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(Ok(msg)) = ep_stream.next().await {
            let eps: Endpoints = serde_json::from_slice(&msg.endpoints_json).unwrap();
            if let Some(cfg) = eps
                .into_iter()
                .find(|s| s.namespace == "shop" && s.name == "api")
                .and_then(|s| s.scale_to_zero)
            {
                return cfg;
            }
        }
        panic!("endpoints stream closed before advertising scale_to_zero");
    })
    .await
    .expect("timed out waiting for scale_to_zero endpoint");
    assert_eq!(ep_cfg.wake_timeout_ms, 15_000);
    assert_eq!(ep_cfg.max_wake_queue, 64);

    // 2. Heartbeat with ingress_json (28 RPS, 3 in-flight, 45ms latency) scales 1 -> 3
    //    and surfaces in Service status + Prometheus /metrics.
    let mut hist = [0u64; LATENCY_BUCKET_COUNT];
    hist[latency_bucket(45)] = 20;
    let sample = vec![ServiceIngressMetrics {
        namespace: "shop".into(),
        service: "api".into(),
        rps: 28.0,
        in_flight: 3,
        latency_buckets: hist,
    }];
    disp.heartbeat(pb::HeartbeatRequest {
        node: "w1".into(),
        ingress_json: Some(serde_json::to_vec(&sample).unwrap()),
        ..Default::default()
    })
    .await
    .unwrap();

    let st = wait_for(Duration::from_secs(6), || {
        let mut o = objs.clone();
        async move {
            let s = get_service_status(&mut o, "shop", "api").await;
            (s["desired"].as_u64() == Some(3)).then_some(s)
        }
    })
    .await;
    assert_eq!(st["autoscale"]["rps"].as_f64(), Some(28.0));
    assert_eq!(st["autoscale"]["inFlight"].as_u64(), Some(3));
    assert_eq!(st["autoscale"]["p95LatencyMs"].as_u64(), Some(50));
    assert!(!st["autoscale"]["scaledToZero"].as_bool().unwrap_or(false));

    let prom = metrics.collect().finish();
    assert!(
        prom.contains("legion_ingress_requests_per_second{namespace=\"shop\",service=\"api\"} 28"),
        "{prom}"
    );
    assert!(
        prom.contains("legion_ingress_in_flight{namespace=\"shop\",service=\"api\"} 3"),
        "{prom}"
    );
    assert!(
        prom.contains("legion_ingress_p95_latency_ms{namespace=\"shop\",service=\"api\"} 50"),
        "{prom}"
    );
    assert!(
        prom.contains("legion_service_scaled_to_zero{namespace=\"shop\",service=\"api\"} 0"),
        "{prom}"
    );

    // 3. Clear ingress traffic (explicit empty array) -> scales down to 0 after idleTimeout (2s).
    disp.heartbeat(pb::HeartbeatRequest {
        node: "w1".into(),
        ingress_json: Some(b"[]".to_vec()),
        ..Default::default()
    })
    .await
    .unwrap();

    wait_for(Duration::from_secs(10), || {
        let mut o = objs.clone();
        async move {
            let s = get_service_status(&mut o, "shop", "api").await;
            (s["desired"].as_u64() == Some(0)
                && s["autoscale"]["scaledToZero"].as_bool() == Some(true))
            .then_some(())
        }
    })
    .await;

    let prom_zero = metrics.collect().finish();
    assert!(
        prom_zero.contains("legion_service_scaled_to_zero{namespace=\"shop\",service=\"api\"} 1"),
        "{prom_zero}"
    );

    // 4. Dispatcher.WakeService wakes 0 -> 1 immediately!
    let wake_resp = disp
        .wake_service(pb::WakeServiceRequest {
            node: "w1".into(),
            namespace: "shop".into(),
            service: "api".into(),
        })
        .await
        .unwrap()
        .into_inner();
    assert!(wake_resp.accepted);

    wait_for(Duration::from_secs(5), || {
        let mut o = objs.clone();
        async move {
            let s = get_service_status(&mut o, "shop", "api").await;
            (s["desired"].as_u64() == Some(1)
                && !s["autoscale"]["scaledToZero"].as_bool().unwrap_or(false))
            .then_some(())
        }
    })
    .await;

    // 5. Stopped Service cannot be woken (accepted: false).
    let mut stopped_spec = svc_spec;
    stopped_spec["stopped"] = serde_json::json!(true);
    objs.apply(apply_req("Service", "shop", "api", stopped_spec))
        .await
        .unwrap();
    let wake_stopped = disp
        .wake_service(pb::WakeServiceRequest {
            node: "w1".into(),
            namespace: "shop".into(),
            service: "api".into(),
        })
        .await
        .unwrap()
        .into_inner();
    assert!(!wake_stopped.accepted);

    let _ = stop.send(());
    let _ = srv.await;
}
