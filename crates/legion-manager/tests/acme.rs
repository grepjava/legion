//! Route certificates from an ACME authority: a manager against a small
//! authority of the test's own, which validates HTTP-01 challenges by what
//! the routes' status hands the ingress proxies and DNS-01 challenges against
//! mock Cloudflare, RFC 2136 (TSIG + UDP propagation), and webhook providers.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use legion_api::route::{RouteSpec, RouteStatus};
use legion_api::{Kind, ObjectKey};
use legion_manager::{Manager, ManagerConfig, default_raft_config};
use legion_proto::v1::cluster_client::ClusterClient;
use legion_proto::v1::objects_client::ObjectsClient;
use legion_proto::v1::{ApplyRequest, DeleteRequest, InitRequest, Object, ObjectRef};
use legion_store::Store;
use rcgen::{CertificateParams, Issuer, KeyPair};
use ring::hmac;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, UdpSocket};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tonic::transport::Channel;

struct Running {
    addr: String,
    store: Store,
    stop: Option<oneshot::Sender<()>>,
    task: JoinHandle<()>,
    _dir: TempDir,
}

impl Running {
    async fn start() -> Running {
        Running::start_as(legion_api::protocol::Protocol::current()).await
    }

    /// A manager speaking `protocol`.
    async fn start_as(protocol: legion_api::protocol::Protocol) -> Running {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
            .with_test_writer()
            .try_init();
        let dir = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let manager = Manager::open(ManagerConfig {
            raft: openraft::Config {
                heartbeat_interval: 50,
                election_timeout_min: 200,
                election_timeout_max: 400,
                ..default_raft_config()
            },
            // The authority and mock DNS providers the tests run are on loopback.
            acme_loopback: true,
            protocol,
            ..ManagerConfig::new(dir.path(), &addr)
        })
        .await
        .unwrap();
        let store = manager.store().clone();
        let (stop, stopped) = oneshot::channel();
        let task = tokio::spawn(async move {
            manager
                .serve(listener, async {
                    let _ = stopped.await;
                })
                .await
                .unwrap();
        });
        let m = Running {
            addr,
            store,
            stop: Some(stop),
            task,
            _dir: dir,
        };
        let channel = m.channel().await;
        ClusterClient::new(channel)
            .init(InitRequest {})
            .await
            .unwrap();
        m
    }

    async fn channel(&self) -> Channel {
        Channel::from_shared(format!("http://{}", self.addr))
            .unwrap()
            .connect()
            .await
            .unwrap()
    }

    async fn apply_route(&self, name: &str, spec: Value) {
        let object = Object {
            kind: "Route".into(),
            name: name.into(),
            spec_json: spec.to_string().into_bytes(),
            ..Default::default()
        };
        ObjectsClient::new(self.channel().await)
            .apply(ApplyRequest {
                object: Some(object),
                ..Default::default()
            })
            .await
            .unwrap();
    }

    async fn apply_secret(&self, name: &str, text: &str) {
        let object = Object {
            kind: "Secret".into(),
            name: name.into(),
            spec_json: json!({ "text": text }).to_string().into_bytes(),
            ..Default::default()
        };
        ObjectsClient::new(self.channel().await)
            .apply(ApplyRequest {
                object: Some(object),
                ..Default::default()
            })
            .await
            .unwrap();
    }

    fn secret(&self, namespace: &str, name: &str) -> Option<String> {
        let o = self
            .store
            .get(&ObjectKey::new(Kind::Secret, namespace, name))
            .unwrap()?;
        let spec: legion_api::data::DataSpec = serde_json::from_value(o.spec).unwrap();
        Some(String::from_utf8(spec.bytes().unwrap()).unwrap())
    }

    fn status(&self, route: &str) -> RouteStatus {
        let o = self
            .store
            .get(&ObjectKey::new(Kind::Route, "default", route))
            .unwrap()
            .unwrap();
        serde_json::from_value(o.status).unwrap_or_default()
    }

    async fn stop(mut self) {
        drop(self.store);
        self.stop.take().unwrap().send(()).unwrap();
        self.task.await.unwrap();
    }
}

/// What the proxies would answer for `token` on `host`: a route of the
/// host's challenge, as the dispatcher hands it to them.
fn served(store: &Store, host: &str, token: &str) -> Option<String> {
    store
        .list(Kind::Route, None)
        .unwrap()
        .objects
        .into_iter()
        .filter(|o| legion_api::parse::<RouteSpec>(&o.spec).is_ok_and(|s| s.host == host))
        .find_map(|o| {
            let status: RouteStatus = serde_json::from_value(o.status).ok()?;
            status.acme?.challenges.get(token).cloned()
        })
}

type Answers = Box<dyn Fn(&str, &str) -> Option<String> + Send + Sync>;

/// A small ACME authority (RFC 8555): it trusts what it is sent without
/// checking signatures, checks each HTTP-01 or DNS-01 answer with `answers`
/// when told the challenge is ready, and signs with a CA of its own.
struct Authority {
    base: String,
    issuer: Issuer<'static, KeyPair>,
    ca_pem: String,
    dns_mode: bool,
    answers: Answers,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    nonce: u64,
    accounts: u32,
    thumbprint: String,
    /// How long the certificates it issues last.
    lifetime: Duration,
    orders: Vec<FakeOrder>,
}

/// Each authorization's: validated, or failed with why; none yet.
type Checked = Vec<Option<Result<(), String>>>;

struct FakeOrder {
    hosts: Vec<String>,
    tokens: Vec<String>,
    checked: Checked,
    cert: Option<String>,
}

impl Authority {
    async fn start(answers: Answers) -> Arc<Authority> {
        Self::start_with_mode(false, answers).await
    }

    async fn start_dns(answers: Answers) -> Arc<Authority> {
        Self::start_with_mode(true, answers).await
    }

    async fn start_with_mode(dns_mode: bool, answers: Answers) -> Arc<Authority> {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let ca = legion_pki::Ca::generate().unwrap();
        let issuer =
            Issuer::from_ca_cert_pem(ca.cert_pem(), KeyPair::from_pem(ca.key_pem()).unwrap())
                .unwrap();
        let authority = Arc::new(Authority {
            base,
            issuer,
            ca_pem: ca.cert_pem().to_owned(),
            dns_mode,
            answers,
            state: Mutex::new(State {
                lifetime: Duration::from_secs(90 * 86_400),
                ..Default::default()
            }),
        });
        let serving = authority.clone();
        tokio::spawn(async move {
            loop {
                let (s, _) = listener.accept().await.unwrap();
                let authority = serving.clone();
                tokio::spawn(async move {
                    let svc = hyper::service::service_fn(move |req| {
                        let authority = authority.clone();
                        async move { Ok::<_, Infallible>(authority.handle(req).await) }
                    });
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(TokioIo::new(s), svc)
                        .await;
                });
            }
        });
        authority
    }

    fn directory(&self) -> String {
        format!("{}/dir", self.base)
    }

    fn set_lifetime(&self, lifetime: Duration) {
        self.state.lock().unwrap().lifetime = lifetime;
    }

    fn orders(&self) -> Vec<(Vec<String>, Checked)> {
        let state = self.state.lock().unwrap();
        state
            .orders
            .iter()
            .map(|o| (o.hosts.clone(), o.checked.clone()))
            .collect()
    }

    fn accounts(&self) -> u32 {
        self.state.lock().unwrap().accounts
    }

    /// How many certificates it has issued.
    fn issued(&self) -> usize {
        let state = self.state.lock().unwrap();
        state.orders.iter().filter(|o| o.cert.is_some()).count()
    }

    async fn handle(&self, req: Request<hyper::body::Incoming>) -> Response<Full<Bytes>> {
        let path = req.uri().path().to_owned();
        let body = req.into_body().collect().await.unwrap().to_bytes();
        let mut state = self.state.lock().unwrap();
        state.nonce += 1;
        let nonce = format!("nonce-{}", state.nonce);
        let base = &self.base;
        let (status, location, value) = if path == "/dir" {
            (
                StatusCode::OK,
                None,
                json!({
                    "newNonce": format!("{base}/nonce"),
                    "newAccount": format!("{base}/account"),
                    "newOrder": format!("{base}/order"),
                }),
            )
        } else if path == "/nonce" {
            (StatusCode::OK, None, Value::Null)
        } else {
            let jws: Value = serde_json::from_slice(&body).unwrap();
            let decode = |field: &str| -> Value {
                let raw = URL_SAFE_NO_PAD
                    .decode(jws[field].as_str().unwrap())
                    .unwrap();
                match raw.is_empty() {
                    true => Value::Null,
                    false => serde_json::from_slice(&raw).unwrap(),
                }
            };
            let (protected, payload) = (decode("protected"), decode("payload"));
            let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
            match parts.as_slice() {
                ["account"] => {
                    let jwk = &protected["jwk"];
                    let canonical = format!(
                        r#"{{"crv":"{}","kty":"{}","x":"{}","y":"{}"}}"#,
                        jwk["crv"].as_str().unwrap(),
                        jwk["kty"].as_str().unwrap(),
                        jwk["x"].as_str().unwrap(),
                        jwk["y"].as_str().unwrap(),
                    );
                    state.thumbprint = URL_SAFE_NO_PAD.encode(Sha256::digest(canonical));
                    state.accounts += 1;
                    let id = format!("{base}/acct/{}", state.accounts);
                    (StatusCode::CREATED, Some(id), json!({"status": "valid"}))
                }
                ["order"] => {
                    let hosts: Vec<String> = payload["identifiers"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|i| i["value"].as_str().unwrap().to_owned())
                        .collect();
                    let n = state.orders.len();
                    state.orders.push(FakeOrder {
                        tokens: (0..hosts.len()).map(|i| format!("token-{n}-{i}")).collect(),
                        checked: vec![None; hosts.len()],
                        hosts,
                        cert: None,
                    });
                    let url = format!("{base}/order/{n}");
                    (StatusCode::CREATED, Some(url), self.order(&state, n))
                }
                ["order", n] => (StatusCode::OK, None, self.order(&state, n.parse().unwrap())),
                ["authz", n, i] => {
                    let (n, i) = (n.parse().unwrap(), i.parse().unwrap());
                    (StatusCode::OK, None, self.authorization(&state, n, i))
                }
                ["chall", n, i] => {
                    let (n, i): (usize, usize) = (n.parse().unwrap(), i.parse().unwrap());
                    let order = &state.orders[n];
                    let (host, token) = (order.hosts[i].clone(), order.tokens[i].clone());
                    let expected = format!("{token}.{}", state.thumbprint);
                    let checked = match (self.answers)(&host, &token) {
                        Some(a) if a == expected => Ok(()),
                        Some(a) => Err(format!("{host} answered {a:?}")),
                        None => Err(format!("{host} did not answer")),
                    };
                    state.orders[n].checked[i] = Some(checked);
                    // Validation is reported later, as authorities do.
                    let mut c = self.challenge(&state, n, i);
                    c["status"] = json!("processing");
                    c.as_object_mut().unwrap().remove("error");
                    (StatusCode::OK, None, c)
                }
                ["chall-dns", n, i] => {
                    let (n, i): (usize, usize) = (n.parse().unwrap(), i.parse().unwrap());
                    let order = &state.orders[n];
                    let (host, token) = (order.hosts[i].clone(), order.tokens[i].clone());
                    let key_auth = format!("{token}.{}", state.thumbprint);
                    let expected = URL_SAFE_NO_PAD.encode(Sha256::digest(key_auth.as_bytes()));
                    let base_host = host.strip_prefix("*.").unwrap_or(&host);
                    let checked = match (self.answers)(base_host, &expected) {
                        Some(a) if a == expected => Ok(()),
                        Some(a) => Err(format!("{host} TXT was {a:?}")),
                        None => Err(format!("{host} had no matching TXT record")),
                    };
                    state.orders[n].checked[i] = Some(checked);
                    let mut c = self.challenge(&state, n, i);
                    c["status"] = json!("processing");
                    c.as_object_mut().unwrap().remove("error");
                    (StatusCode::OK, None, c)
                }
                ["finalize", n] => {
                    let n: usize = n.parse().unwrap();
                    let der = URL_SAFE_NO_PAD
                        .decode(payload["csr"].as_str().unwrap())
                        .unwrap();
                    let csr =
                        rcgen::CertificateSigningRequestParams::from_der(&der.into()).unwrap();
                    let mut params = CertificateParams::new(state.orders[n].hosts.clone()).unwrap();
                    let now = SystemTime::now();
                    params.not_before = now.into();
                    params.not_after = (now + state.lifetime).into();
                    let cert = params.signed_by(&csr.public_key, &self.issuer).unwrap();
                    state.orders[n].cert = Some(format!("{}{}", cert.pem(), self.ca_pem));
                    (StatusCode::OK, None, self.order(&state, n))
                }
                ["cert", n] => {
                    let n: usize = n.parse().unwrap();
                    let pem = state.orders[n].cert.clone().unwrap();
                    return Response::builder()
                        .header("replay-nonce", nonce)
                        .header("content-type", "application/pem-certificate-chain")
                        .body(Full::new(Bytes::from(pem)))
                        .unwrap();
                }
                other => panic!("unexpected request {other:?}"),
            }
        };
        let mut r = Response::builder()
            .status(status)
            .header("replay-nonce", nonce)
            .header("content-type", "application/json");
        if let Some(location) = location {
            r = r.header("location", location);
        }
        let body = match value {
            Value::Null => Bytes::new(),
            v => Bytes::from(v.to_string()),
        };
        r.body(Full::new(body)).unwrap()
    }

    fn order(&self, state: &State, n: usize) -> Value {
        let o = &state.orders[n];
        let failed = o.checked.iter().any(|c| matches!(c, Some(Err(_))));
        let valid = o.checked.iter().all(|c| matches!(c, Some(Ok(()))));
        let status = match (failed, valid, o.cert.is_some()) {
            (true, _, _) => "invalid",
            (_, true, true) => "valid",
            (_, true, false) => "ready",
            _ => "pending",
        };
        let base = &self.base;
        let mut order = json!({
            "status": status,
            "identifiers": o.hosts.iter().map(|h| json!({"type": "dns", "value": h})).collect::<Vec<_>>(),
            "authorizations": (0..o.hosts.len()).map(|i| format!("{base}/authz/{n}/{i}")).collect::<Vec<_>>(),
            "finalize": format!("{base}/finalize/{n}"),
        });
        if o.cert.is_some() {
            order["certificate"] = json!(format!("{base}/cert/{n}"));
        }
        order
    }

    fn challenge(&self, state: &State, n: usize, i: usize) -> Value {
        let o = &state.orders[n];
        let (kind, url) = if self.dns_mode {
            ("dns-01", format!("{}/chall-dns/{n}/{i}", self.base))
        } else {
            ("http-01", format!("{}/chall/{n}/{i}", self.base))
        };
        let mut c = json!({
            "type": kind,
            "url": url,
            "token": o.tokens[i],
            "status": match &o.checked[i] {
                None => "pending",
                Some(Ok(())) => "valid",
                Some(Err(_)) => "invalid",
            },
        });
        if let Some(Err(why)) = &o.checked[i] {
            c["error"] = json!({
                "type": "urn:ietf:params:acme:error:incorrectResponse",
                "detail": why,
            });
        }
        c
    }

    fn authorization(&self, state: &State, n: usize, i: usize) -> Value {
        let o = &state.orders[n];
        let challenge = self.challenge(state, n, i);
        let host = &o.hosts[i];
        if let Some(base) = host.strip_prefix("*.") {
            json!({
                "identifier": {"type": "dns", "value": base},
                "wildcard": true,
                "status": challenge["status"],
                "challenges": [challenge],
            })
        } else {
            json!({
                "identifier": {"type": "dns", "value": host},
                "status": challenge["status"],
                "challenges": [challenge],
            })
        }
    }
}

async fn until(what: &str, mut f: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while !f() {
        assert!(tokio::time::Instant::now() < deadline, "timed out: {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn route(host: &str, path: &str, directory: &str) -> Value {
    json!({
        "host": host,
        "path": path,
        "service": "web",
        "tls": {
            "secret": "shop-cert",
            "acme": {"directory": directory, "email": "ops@example.org"},
        },
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn routes_get_their_certificates_and_renew_them() {
    let store: Arc<Mutex<Option<Store>>> = Default::default();
    let looked = store.clone();
    let authority = Authority::start(Box::new(move |host, token| {
        served(looked.lock().unwrap().as_ref()?, host, token)
    }))
    .await;
    let m = Running::start().await;
    *store.lock().unwrap() = Some(m.store.clone());
    let dir = authority.directory();

    // Two routes naming one Secret share a certificate for both hosts.
    m.apply_route("www", route("shop.example.org", "/", &dir))
        .await;
    m.apply_route("api", route("api.example.org", "/api", &dir))
        .await;
    until("a certificate for both hosts", || {
        m.secret("default", "shop-cert").is_some_and(|pem| {
            legion_pki::dns_names(&pem).unwrap() == ["api.example.org", "shop.example.org"]
        })
    })
    .await;
    let pem = m.secret("default", "shop-cert").unwrap();
    assert!(pem.contains("-----BEGIN PRIVATE KEY-----"), "{pem}");
    let orders = authority.orders();
    let both = vec!["api.example.org".to_owned(), "shop.example.org".to_owned()];
    // The first route alone may have been ordered for before the second
    // was applied.
    let last = orders.last().unwrap();
    assert_eq!(last, &(both.clone(), vec![Some(Ok(())), Some(Ok(()))]));
    until("statuses saying when it expires", || {
        ["www", "api"].iter().all(|r| {
            m.status(r).acme.is_some_and(|a| {
                a.not_after.is_some() && a.challenges.is_empty() && a.error.is_none()
            })
        })
    })
    .await;
    let account = m
        .store
        .list(Kind::Secret, Some("legion-system"))
        .unwrap()
        .objects
        .into_iter()
        .filter(|o| o.metadata.name.starts_with("acme-account-"))
        .count();
    assert_eq!(account, 1);

    // A host the certificate lacks has it ordered again; one past two
    // thirds of its life is renewed.
    let before = authority.orders().len();
    authority.set_lifetime(Duration::from_secs(3));
    m.apply_route("blog", route("blog.example.org", "/", &dir))
        .await;
    until("a new order, then a renewal", || {
        authority.orders().len() >= before + 2
    })
    .await;
    authority.set_lifetime(Duration::from_secs(90 * 86_400));
    until("a lasting certificate for the three", || {
        m.secret("default", "shop-cert").is_some_and(|pem| {
            legion_pki::dns_names(&pem).unwrap().len() == 3
                && legion_pki::validity(&pem).unwrap().1 > Duration::from_secs(86_400)
        })
    })
    .await;
    for (hosts, checked) in &authority.orders()[before..] {
        assert_eq!(hosts.len(), 3);
        assert!(checked.iter().all(|c| c == &Some(Ok(()))), "{checked:?}");
    }
    assert_eq!(authority.accounts(), 1, "the account is kept");
    store.lock().unwrap().take();
    m.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn failed_orders_are_tried_again_later() {
    // Nothing answers the challenges.
    let authority = Authority::start(Box::new(|_, _| None)).await;
    let m = Running::start().await;
    m.apply_route(
        "www",
        route("shop.example.org", "/", &authority.directory()),
    )
    .await;
    until("a failure in the status", || {
        m.status("www").acme.is_some_and(|a| a.failures == 1)
    })
    .await;
    let acme = m.status("www").acme.unwrap();
    let error = acme.error.unwrap();
    assert!(
        error.starts_with("the order is Invalid: shop.example.org: ")
            && error.contains("shop.example.org did not answer"),
        "{error}"
    );
    assert!(acme.challenges.is_empty());
    let retry = legion_api::clock::parse(&acme.retry_at.unwrap()).unwrap();
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    assert!((now + 590..=now + 600).contains(&retry), "{retry} {now}");
    assert!(m.secret("default", "shop-cert").is_none());

    // A Secret holding something else is left alone, and nothing ordered.
    let secret = Object {
        kind: "Secret".into(),
        name: "db-password".into(),
        spec_json: br#"{"text": "hunter2"}"#.to_vec(),
        ..Default::default()
    };
    ObjectsClient::new(m.channel().await)
        .apply(ApplyRequest {
            object: Some(secret),
            ..Default::default()
        })
        .await
        .unwrap();
    let mut db = route("db.example.org", "/", &authority.directory());
    db["tls"]["secret"] = json!("db-password");
    m.apply_route("db", db).await;
    until("the Secret refused", || {
        m.status("db").acme.and_then(|a| a.error)
            == Some(
                "Secret default/db-password holds no certificate, so it is not written over".into(),
            )
    })
    .await;
    assert_eq!(m.secret("default", "db-password").unwrap(), "hunter2");

    // Not tried again before then.
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(authority.orders().len(), 1);
    m.stop().await;
}

/// Held while a challenge is checked: says so, then waits to be let go.
type Hold = Arc<Mutex<Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>>>;

/// Arms `hold` for the next challenge checked: returns when it is being
/// checked, and what lets it go.
fn arm(hold: &Hold) -> (impl Future<Output = ()>, std::sync::mpsc::Sender<()>) {
    let (asked_tx, asked) = std::sync::mpsc::channel();
    let (go, go_rx) = std::sync::mpsc::channel();
    *hold.lock().unwrap() = Some((asked_tx, go_rx));
    let asked = async move {
        tokio::task::spawn_blocking(move || asked.recv_timeout(Duration::from_secs(20)))
            .await
            .unwrap()
            .expect("a challenge checked");
    };
    (asked, go)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_changes_during_an_order_is_not_written_over() {
    let store: Arc<Mutex<Option<Store>>> = Default::default();
    let hold: Hold = Default::default();
    let (looked, held) = (store.clone(), hold.clone());
    let authority = Authority::start(Box::new(move |host, token| {
        let answer = served(looked.lock().unwrap().as_ref()?, host, token);
        if let Some((asked, go)) = held.lock().unwrap().take() {
            asked.send(()).unwrap();
            let _ = go.recv_timeout(Duration::from_secs(20));
        }
        answer
    }))
    .await;
    let m = Running::start().await;
    *store.lock().unwrap() = Some(m.store.clone());
    let dir = authority.directory();
    let objects = ObjectsClient::new(m.channel().await);

    // A Secret written while the certificate is ordered stays as written.
    let (asked, go) = arm(&hold);
    m.apply_route("www", route("shop.example.org", "/", &dir))
        .await;
    asked.await;
    objects
        .clone()
        .apply(ApplyRequest {
            object: Some(Object {
                kind: "Secret".into(),
                name: "shop-cert".into(),
                spec_json: br#"{"text": "hunter2"}"#.to_vec(),
                ..Default::default()
            }),
            ..Default::default()
        })
        .await
        .unwrap();
    go.send(()).unwrap();
    until("the certificate issued", || authority.issued() == 1).await;
    until("the Secret left alone", || {
        m.status("www")
            .acme
            .and_then(|a| a.error)
            .is_some_and(|e| e.contains("so it is not written over"))
    })
    .await;
    assert_eq!(m.secret("default", "shop-cert").unwrap(), "hunter2");

    // Nor is one written for a route gone while it was ordered.
    let (asked, go) = arm(&hold);
    let mut blog = route("blog.example.org", "/", &dir);
    blog["tls"]["secret"] = json!("blog-cert");
    m.apply_route("blog", blog).await;
    asked.await;
    objects
        .clone()
        .delete(DeleteRequest {
            r#ref: Some(ObjectRef {
                kind: "Route".into(),
                namespace: "default".into(),
                name: "blog".into(),
            }),
            expected_version: None,
            with_contents: false,
        })
        .await
        .unwrap();
    go.send(()).unwrap();
    until("the certificate issued", || authority.issued() == 2).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(m.secret("default", "blog-cert").is_none());

    store.lock().unwrap().take();
    m.stop().await;
}

/// A route that changes between the last check and the certificate's write
/// gets no certificate once the managers' log takes guarded writes
/// (protocol 2): the write holds only while the routes calling for it are
/// as they were. Before then, it did.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_route_changed_as_its_certificate_is_written_gets_none() {
    use legion_api::protocol::Protocol;
    let one = Protocol {
        speaks: 1,
        oldest: 1,
    };
    for (protocol, written) in [(Protocol::current(), false), (one, true)] {
        let store: Arc<Mutex<Option<Store>>> = Default::default();
        let looked = store.clone();
        let authority = Authority::start(Box::new(move |host, token| {
            served(looked.lock().unwrap().as_ref()?, host, token)
        }))
        .await;
        let m = Running::start_as(protocol).await;
        *store.lock().unwrap() = Some(m.store.clone());
        let floor = protocol.speaks.max(1);
        until("the floor", || {
            let key = ObjectKey::new(Kind::Config, legion_manager::SYSTEM_NAMESPACE, "protocol");
            let now = m
                .store
                .get(&key)
                .unwrap()
                .and_then(|o| o.spec["text"].as_str().and_then(|t| t.parse().ok()))
                .unwrap_or(1u32);
            now == floor
        })
        .await;
        let objects = ObjectsClient::new(m.channel().await);
        let mut paused = legion_manager::hooks::arm("acme-write", "blog-cert");
        let mut blog = route("blog.example.org", "/", &authority.directory());
        blog["tls"]["secret"] = json!("blog-cert");
        m.apply_route("blog", blog).await;
        tokio::time::timeout(Duration::from_secs(30), paused.reached())
            .await
            .expect("the certificate about to be written");
        objects
            .clone()
            .delete(DeleteRequest {
                r#ref: Some(ObjectRef {
                    kind: "Route".into(),
                    namespace: "default".into(),
                    name: "blog".into(),
                }),
                expected_version: None,
                with_contents: false,
            })
            .await
            .unwrap();
        paused.release();
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert_eq!(
            m.secret("default", "blog-cert").is_some(),
            written,
            "speaking {protocol:?}"
        );
        store.lock().unwrap().take();
        m.stop().await;
    }
}

// ============================================================================
// DNS-01 integration tests (Webhook, Cloudflare, RFC 2136 + TSIG + UDP, cleanup)
// ============================================================================

type TxtRecords = Arc<Mutex<BTreeMap<String, Vec<String>>>>;

fn has_txt(records: &TxtRecords, base_host: &str, expected: &str) -> Option<String> {
    let fqdn = format!("_acme-challenge.{base_host}");
    let map = records.lock().unwrap();
    let vals = map.get(&fqdn)?;
    if vals.iter().any(|v| v == expected) {
        Some(expected.to_owned())
    } else {
        vals.first().cloned()
    }
}

#[derive(Default)]
struct WebhookLog {
    records: TxtRecords,
    events: Arc<Mutex<Vec<(String, String, String)>>>,
}

async fn start_mock_webhook(
    expected_header: &'static str,
    expected_val: &'static str,
) -> (String, WebhookLog) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/dns", listener.local_addr().unwrap());
    let log = WebhookLog::default();
    let records = log.records.clone();
    let events = log.events.clone();
    tokio::spawn(async move {
        loop {
            let Ok((s, _)) = listener.accept().await else {
                break;
            };
            let records = records.clone();
            let events = events.clone();
            tokio::spawn(async move {
                let svc = hyper::service::service_fn(move |req: Request<hyper::body::Incoming>| {
                    let records = records.clone();
                    let events = events.clone();
                    async move {
                        let got = req
                            .headers()
                            .get(expected_header)
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("");
                        if got != expected_val {
                            return Ok::<_, Infallible>(
                                Response::builder()
                                    .status(StatusCode::UNAUTHORIZED)
                                    .body(Full::new(Bytes::from("bad auth")))
                                    .unwrap(),
                            );
                        }
                        let body = req.into_body().collect().await.unwrap().to_bytes();
                        let v: Value = serde_json::from_slice(&body).unwrap();
                        let action = v["action"].as_str().unwrap().to_owned();
                        let fqdn = v["fqdn"].as_str().unwrap().to_owned();
                        let value = v["value"].as_str().unwrap().to_owned();
                        events
                            .lock()
                            .unwrap()
                            .push((action.clone(), fqdn.clone(), value.clone()));
                        let mut map = records.lock().unwrap();
                        match action.as_str() {
                            "present" => map.entry(fqdn).or_default().push(value),
                            "cleanup" => {
                                if let Some(list) = map.get_mut(&fqdn) {
                                    if let Some(pos) = list.iter().position(|x| x == &value) {
                                        list.remove(pos);
                                    }
                                    if list.is_empty() {
                                        map.remove(&fqdn);
                                    }
                                }
                            }
                            other => panic!("unexpected webhook action {other:?}"),
                        }
                        Ok(Response::builder()
                            .status(StatusCode::OK)
                            .body(Full::new(Bytes::from("{\"ok\":true}")))
                            .unwrap())
                    }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(s), svc)
                    .await;
            });
        }
    });
    (url, log)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dns01_wildcard_and_apex_via_webhook_present_validate_and_cleanup() {
    let (hook_url, hook) = start_mock_webhook("x-dns-key", "tok-super-secret").await;
    let check_records = hook.records.clone();
    let authority = Authority::start_dns(Box::new(move |base_host, expected| {
        has_txt(&check_records, base_host, expected)
    }))
    .await;
    let m = Running::start().await;
    m.apply_secret("dns-hook-key", "super-secret").await;
    let dir = authority.directory();

    let dns_cfg = json!({
        "propagationTimeoutSeconds": 0,
        "webhook": {
            "endpoint": hook_url,
            "authSecret": "dns-hook-key",
            "authHeader": "x-dns-key",
            "authPrefix": "tok-",
        }
    });
    // Two routes sharing one Secret: apex + wildcard.
    m.apply_route(
        "apex",
        json!({
            "host": "example.org",
            "path": "/",
            "service": "web",
            "tls": {
                "secret": "wild-cert",
                "acme": {"directory": dir, "email": "ops@example.org", "dns": dns_cfg},
            },
        }),
    )
    .await;
    m.apply_route(
        "wild",
        json!({
            "host": "*.example.org",
            "path": "/",
            "service": "web",
            "tls": {
                "secret": "wild-cert",
                "acme": {"directory": dir, "email": "ops@example.org", "dns": dns_cfg},
            },
        }),
    )
    .await;

    until("wildcard + apex certificate issued", || {
        m.secret("default", "wild-cert").is_some_and(|pem| {
            let names = legion_pki::dns_names(&pem).unwrap();
            names == ["*.example.org", "example.org"]
        })
    })
    .await;
    // Cleanup runs right after validation; wait briefly for any in-flight cleanup.
    until("all TXT records cleaned up", || {
        hook.records.lock().unwrap().is_empty()
    })
    .await;

    let events = hook.events.lock().unwrap().clone();
    let presents = events.iter().filter(|(a, _, _)| a == "present").count();
    let cleanups = events.iter().filter(|(a, _, _)| a == "cleanup").count();
    assert!(
        presents >= 2,
        "expected at least 2 present events, got {events:?}"
    );
    assert_eq!(
        presents, cleanups,
        "every present must have a cleanup: {events:?}"
    );
    assert!(
        events
            .iter()
            .all(|(_, fqdn, _)| fqdn == "_acme-challenge.example.org")
    );

    m.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dns01_wildcard_via_cloudflare_auto_zone_and_cleanup() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api_base = format!("http://{}/client/v4", listener.local_addr().unwrap());
    let records: TxtRecords = Default::default();
    let by_id: Arc<Mutex<BTreeMap<String, (String, String)>>> = Default::default();
    let zone_queries: Arc<Mutex<Vec<String>>> = Default::default();
    let next_id = Arc::new(AtomicUsize::new(1));

    {
        let records = records.clone();
        let by_id = by_id.clone();
        let zone_queries = zone_queries.clone();
        let next_id = next_id.clone();
        tokio::spawn(async move {
            loop {
                let Ok((s, _)) = listener.accept().await else {
                    break;
                };
                let records = records.clone();
                let by_id = by_id.clone();
                let zone_queries = zone_queries.clone();
                let next_id = next_id.clone();
                tokio::spawn(async move {
                    let svc =
                        hyper::service::service_fn(move |req: Request<hyper::body::Incoming>| {
                            let records = records.clone();
                            let by_id = by_id.clone();
                            let zone_queries = zone_queries.clone();
                            let next_id = next_id.clone();
                            async move {
                                let auth = req
                                    .headers()
                                    .get("authorization")
                                    .and_then(|v| v.to_str().ok())
                                    .unwrap_or("");
                                if auth != "Bearer cf-test-token" {
                                    return Ok::<_, Infallible>(
                                        Response::builder()
                                            .status(StatusCode::UNAUTHORIZED)
                                            .body(Full::new(Bytes::from("{\"success\":false}")))
                                            .unwrap(),
                                    );
                                }
                                let method = req.method().clone();
                                let path = req.uri().path().to_owned();
                                let query = req.uri().query().unwrap_or("").to_owned();
                                let body = req.into_body().collect().await.unwrap().to_bytes();

                                if method == Method::GET && path == "/client/v4/zones" {
                                    let name = query
                                        .split('&')
                                        .find_map(|kv| kv.strip_prefix("name="))
                                        .unwrap_or("")
                                        .to_owned();
                                    zone_queries.lock().unwrap().push(name.clone());
                                    let resp = if name == "example.org" {
                                        json!({"success": true, "result": [{"id": "zone-42"}]})
                                    } else {
                                        json!({"success": true, "result": []})
                                    };
                                    return Ok(Response::builder()
                                        .status(StatusCode::OK)
                                        .body(Full::new(Bytes::from(resp.to_string())))
                                        .unwrap());
                                }
                                if method == Method::POST
                                    && path == "/client/v4/zones/zone-42/dns_records"
                                {
                                    let v: Value = serde_json::from_slice(&body).unwrap();
                                    assert_eq!(v["type"], "TXT");
                                    let fqdn = v["name"].as_str().unwrap().to_owned();
                                    let content = v["content"].as_str().unwrap().to_owned();
                                    let id =
                                        format!("rec-{}", next_id.fetch_add(1, Ordering::SeqCst));
                                    records
                                        .lock()
                                        .unwrap()
                                        .entry(fqdn.clone())
                                        .or_default()
                                        .push(content.clone());
                                    by_id.lock().unwrap().insert(id.clone(), (fqdn, content));
                                    let resp = json!({"success": true, "result": {"id": id}});
                                    return Ok(Response::builder()
                                        .status(StatusCode::OK)
                                        .body(Full::new(Bytes::from(resp.to_string())))
                                        .unwrap());
                                }
                                if method == Method::DELETE
                                    && let Some(id) =
                                        path.strip_prefix("/client/v4/zones/zone-42/dns_records/")
                                {
                                    if let Some((fqdn, content)) = by_id.lock().unwrap().remove(id)
                                    {
                                        let mut map = records.lock().unwrap();
                                        if let Some(list) = map.get_mut(&fqdn) {
                                            if let Some(pos) =
                                                list.iter().position(|x| x == &content)
                                            {
                                                list.remove(pos);
                                            }
                                            if list.is_empty() {
                                                map.remove(&fqdn);
                                            }
                                        }
                                    }
                                    return Ok(Response::builder()
                                        .status(StatusCode::OK)
                                        .body(Full::new(Bytes::from("{\"success\":true}")))
                                        .unwrap());
                                }
                                panic!("unexpected Cloudflare request {method} {path}?{query}");
                            }
                        });
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(TokioIo::new(s), svc)
                        .await;
                });
            }
        });
    }

    let check_records = records.clone();
    let authority = Authority::start_dns(Box::new(move |base_host, expected| {
        has_txt(&check_records, base_host, expected)
    }))
    .await;
    let m = Running::start().await;
    m.apply_secret("cf-token", "cf-test-token\n").await;

    m.apply_route(
        "wild-app",
        json!({
            "host": "*.app.example.org",
            "path": "/",
            "service": "web",
            "tls": {
                "secret": "cf-cert",
                "acme": {
                    "directory": authority.directory(),
                    "email": "ops@example.org",
                    "dns": {
                        "propagationTimeoutSeconds": 0,
                        "cloudflare": {
                            "apiTokenSecret": "cf-token",
                            "apiBase": api_base,
                        }
                    }
                }
            }
        }),
    )
    .await;

    until("Cloudflare wildcard certificate issued", || {
        m.secret("default", "cf-cert")
            .is_some_and(|pem| legion_pki::dns_names(&pem).unwrap() == ["*.app.example.org"])
    })
    .await;
    until("Cloudflare TXT record deleted", || {
        records.lock().unwrap().is_empty() && by_id.lock().unwrap().is_empty()
    })
    .await;

    let queried = zone_queries.lock().unwrap().clone();
    assert_eq!(
        queried,
        vec!["app.example.org".to_owned(), "example.org".to_owned()],
        "zone discovery should walk parent labels"
    );
    m.stop().await;
}

/// Decodes a DNS wire name (no compression pointers expected in queries/updates).
fn decode_wire_name(buf: &[u8], mut offset: usize) -> (String, usize) {
    let mut labels = Vec::new();
    loop {
        let len = buf[offset] as usize;
        offset += 1;
        if len == 0 {
            break;
        }
        labels.push(
            std::str::from_utf8(&buf[offset..offset + len])
                .unwrap()
                .to_ascii_lowercase(),
        );
        offset += len;
    }
    (labels.join("."), offset)
}

/// Verifies an RFC 2136 UPDATE packet with an RFC 8945 TSIG HMAC-SHA256 RR,
/// returning `(txid, is_add, fqdn, txt_value)` on valid MAC.
fn parse_and_verify_rfc2136(
    packet: &[u8],
    tsig_key: &[u8],
) -> Result<(u16, bool, String, String), u8> {
    if packet.len() < 12 {
        return Err(1); // FORMERR
    }
    let txid = u16::from_be_bytes([packet[0], packet[1]]);
    let opcode = (packet[2] >> 3) & 0x0f;
    let zocount = u16::from_be_bytes([packet[4], packet[5]]);
    let prcount = u16::from_be_bytes([packet[6], packet[7]]);
    let upcount = u16::from_be_bytes([packet[8], packet[9]]);
    let adcount = u16::from_be_bytes([packet[10], packet[11]]);
    if opcode != 5 || zocount != 1 || prcount != 0 || upcount != 1 || adcount != 1 {
        return Err(1);
    }

    // Zone section: <zone> SOA IN
    let (_zone, mut off) = decode_wire_name(packet, 12);
    off += 4; // TYPE + CLASS

    // Update section: <fqdn> TXT <IN|NONE> <ttl> <rdlen> <len><txt>
    let (fqdn, next) = decode_wire_name(packet, off);
    off = next;
    let rtype = u16::from_be_bytes([packet[off], packet[off + 1]]);
    let rclass = u16::from_be_bytes([packet[off + 2], packet[off + 3]]);
    let rdlen = u16::from_be_bytes([packet[off + 8], packet[off + 9]]) as usize;
    off += 10;
    if rtype != 16 || rdlen < 1 {
        return Err(1);
    }
    let txt_len = packet[off] as usize;
    let txt = std::str::from_utf8(&packet[off + 1..off + 1 + txt_len])
        .unwrap()
        .to_owned();
    off += rdlen;

    let is_add = match rclass {
        1 => true,    // IN
        254 => false, // NONE
        _ => return Err(1),
    };

    // Additional section: TSIG RR starting at `tsig_start`.
    let tsig_start = off;
    let (key_name, next) = decode_wire_name(packet, off);
    let key_name_wire = &packet[tsig_start..next];
    off = next;
    let tsig_type = u16::from_be_bytes([packet[off], packet[off + 1]]);
    let tsig_class = u16::from_be_bytes([packet[off + 2], packet[off + 3]]);
    let tsig_ttl = &packet[off + 4..off + 8];
    let _tsig_rdlen = u16::from_be_bytes([packet[off + 8], packet[off + 9]]);
    off += 10;
    if tsig_type != 250 || tsig_class != 255 || key_name != "acme-key.example.org" {
        return Err(9); // NOTAUTH
    }
    let alg_start = off;
    let (_alg_name, next) = decode_wire_name(packet, off);
    let alg_wire = &packet[alg_start..next];
    off = next;
    let time_and_fudge = &packet[off..off + 8];
    off += 8;
    let mac_len = u16::from_be_bytes([packet[off], packet[off + 1]]) as usize;
    off += 2;
    let mac = &packet[off..off + mac_len];
    off += mac_len;
    off += 2; // Original ID
    let error_and_other = &packet[off..off + 4];

    // Reconstruct RFC 8945 §3.4.2 signing input: unsigned message (ADCOUNT=0) + TSIG variables.
    let mut unsigned = packet[..tsig_start].to_vec();
    unsigned[10] = 0;
    unsigned[11] = 0;
    unsigned.extend_from_slice(key_name_wire);
    unsigned.extend_from_slice(&255u16.to_be_bytes());
    unsigned.extend_from_slice(tsig_ttl);
    unsigned.extend_from_slice(alg_wire);
    unsigned.extend_from_slice(time_and_fudge);
    unsigned.extend_from_slice(error_and_other);

    let key = hmac::Key::new(hmac::HMAC_SHA256, tsig_key);
    hmac::verify(&key, &unsigned, mac).map_err(|_| 9u8)?;
    Ok((txid, is_add, fqdn, txt))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dns01_wildcard_via_rfc2136_tsig_and_udp_propagation() {
    let tsig_key_bytes = b"0123456789abcdef0123456789abcdef".to_vec();
    let tsig_key_b64 = STANDARD.encode(&tsig_key_bytes);

    let records: TxtRecords = Default::default();
    let adds = Arc::new(AtomicUsize::new(0));
    let deletes = Arc::new(AtomicUsize::new(0));
    let udp_queries = Arc::new(AtomicUsize::new(0));

    // Mock RFC 2136 TCP server with real TSIG HMAC-SHA256 verification.
    let tcp_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tcp_addr = tcp_listener.local_addr().unwrap().to_string();
    {
        let records = records.clone();
        let adds = adds.clone();
        let deletes = deletes.clone();
        let key = tsig_key_bytes.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = tcp_listener.accept().await else {
                    break;
                };
                let records = records.clone();
                let adds = adds.clone();
                let deletes = deletes.clone();
                let key = key.clone();
                tokio::spawn(async move {
                    let mut len_buf = [0u8; 2];
                    if stream.read_exact(&mut len_buf).await.is_err() {
                        return;
                    }
                    let len = u16::from_be_bytes(len_buf) as usize;
                    let mut pkt = vec![0u8; len];
                    if stream.read_exact(&mut pkt).await.is_err() {
                        return;
                    }
                    let (txid, rcode) = match parse_and_verify_rfc2136(&pkt, &key) {
                        Ok((txid, is_add, fqdn, val)) => {
                            let mut map = records.lock().unwrap();
                            if is_add {
                                adds.fetch_add(1, Ordering::SeqCst);
                                map.entry(fqdn).or_default().push(val);
                            } else {
                                deletes.fetch_add(1, Ordering::SeqCst);
                                if let Some(list) = map.get_mut(&fqdn) {
                                    if let Some(pos) = list.iter().position(|x| x == &val) {
                                        list.remove(pos);
                                    }
                                    if list.is_empty() {
                                        map.remove(&fqdn);
                                    }
                                }
                            }
                            (txid, 0u8)
                        }
                        Err(rc) => (u16::from_be_bytes([pkt[0], pkt[1]]), rc),
                    };
                    let mut resp = [0u8; 12];
                    resp[0..2].copy_from_slice(&txid.to_be_bytes());
                    resp[2] = 0xa8; // QR=1, Opcode=5 (UPDATE)
                    resp[3] = rcode;
                    let _ = stream.write_all(&12u16.to_be_bytes()).await;
                    let _ = stream.write_all(&resp).await;
                });
            }
        });
    }

    // Mock UDP DNS server answering TXT queries for propagation polling.
    let udp = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let udp_addr = udp.local_addr().unwrap().to_string();
    {
        let udp = udp.clone();
        let records = records.clone();
        let udp_queries = udp_queries.clone();
        tokio::spawn(async move {
            let mut buf = [0u8; 1500];
            loop {
                let Ok((n, peer)) = udp.recv_from(&mut buf).await else {
                    break;
                };
                if n < 12 {
                    continue;
                }
                let (qname, qend) = decode_wire_name(&buf[..n], 12);
                let qtype = u16::from_be_bytes([buf[qend], buf[qend + 1]]);
                udp_queries.fetch_add(1, Ordering::SeqCst);
                let vals = if qtype == 16 {
                    records
                        .lock()
                        .unwrap()
                        .get(&qname)
                        .cloned()
                        .unwrap_or_default()
                } else {
                    Vec::new()
                };
                let mut resp = Vec::with_capacity(256);
                resp.extend_from_slice(&buf[0..2]); // ID
                resp.extend_from_slice(&0x8400u16.to_be_bytes()); // QR=1, AA=1, NOERROR
                resp.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT
                resp.extend_from_slice(&(vals.len() as u16).to_be_bytes()); // ANCOUNT
                resp.extend_from_slice(&0u16.to_be_bytes()); // NSCOUNT
                resp.extend_from_slice(&0u16.to_be_bytes()); // ARCOUNT
                resp.extend_from_slice(&buf[12..qend + 4]); // Echo Question
                for val in vals {
                    resp.extend_from_slice(&[0xc0, 0x0c]); // Compressed QNAME pointer
                    resp.extend_from_slice(&16u16.to_be_bytes()); // TXT
                    resp.extend_from_slice(&1u16.to_be_bytes()); // IN
                    resp.extend_from_slice(&60u32.to_be_bytes()); // TTL
                    resp.extend_from_slice(&((val.len() + 1) as u16).to_be_bytes());
                    resp.push(val.len() as u8);
                    resp.extend_from_slice(val.as_bytes());
                }
                let _ = udp.send_to(&resp, peer).await;
            }
        });
    }

    let check_records = records.clone();
    let authority = Authority::start_dns(Box::new(move |base_host, expected| {
        has_txt(&check_records, base_host, expected)
    }))
    .await;
    let m = Running::start().await;
    m.apply_secret("tsig-key", &tsig_key_b64).await;

    m.apply_route(
        "dns-wild",
        json!({
            "host": "*.corp.example.org",
            "path": "/",
            "service": "web",
            "tls": {
                "secret": "rfc-cert",
                "acme": {
                    "directory": authority.directory(),
                    "email": "ops@example.org",
                    "dns": {
                        "propagationTimeoutSeconds": 10,
                        "propagationNameserver": udp_addr,
                        "rfc2136": {
                            "server": tcp_addr,
                            "zone": "example.org",
                            "tsigKeyName": "acme-key.example.org",
                            "tsigSecret": "tsig-key",
                            "tsigAlgorithm": "hmac-sha256",
                        }
                    }
                }
            }
        }),
    )
    .await;

    until("RFC 2136 wildcard certificate issued", || {
        m.secret("default", "rfc-cert")
            .is_some_and(|pem| legion_pki::dns_names(&pem).unwrap() == ["*.corp.example.org"])
    })
    .await;
    until("RFC 2136 TXT record cleaned up", || {
        records.lock().unwrap().is_empty()
    })
    .await;

    assert!(adds.load(Ordering::SeqCst) >= 1, "expected RFC 2136 ADD");
    assert!(
        deletes.load(Ordering::SeqCst) >= 1,
        "expected RFC 2136 DELETE"
    );
    assert!(
        udp_queries.load(Ordering::SeqCst) >= 1,
        "expected UDP DNS propagation poll"
    );
    m.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dns01_cleans_up_txt_records_when_validation_fails() {
    let (hook_url, hook) = start_mock_webhook("authorization", "Bearer hook-secret").await;
    // Authority always rejects DNS-01 validation.
    let authority = Authority::start_dns(Box::new(|_, _| None)).await;
    let m = Running::start().await;
    m.apply_secret("hook-secret", "hook-secret").await;

    m.apply_route(
        "fail-wild",
        json!({
            "host": "*.fail.example.org",
            "path": "/",
            "service": "web",
            "tls": {
                "secret": "fail-cert",
                "acme": {
                    "directory": authority.directory(),
                    "email": "ops@example.org",
                    "dns": {
                        "propagationTimeoutSeconds": 0,
                        "webhook": {
                            "endpoint": hook_url,
                            "authSecret": "hook-secret",
                        }
                    }
                }
            }
        }),
    )
    .await;

    until("DNS-01 validation failure recorded", || {
        m.status("fail-wild").acme.is_some_and(|a| a.failures == 1)
    })
    .await;

    // Even though ACME validation failed, cleanup must have run.
    assert!(
        hook.records.lock().unwrap().is_empty(),
        "stale TXT record was not cleaned up"
    );
    let events = hook.events.lock().unwrap().clone();
    assert_eq!(events.len(), 2, "expected present + cleanup: {events:?}");
    assert_eq!(events[0].0, "present");
    assert_eq!(events[1].0, "cleanup");
    assert_eq!(events[0].1, "_acme-challenge.fail.example.org");
    assert_eq!(events[0].2, events[1].2);
    assert!(m.secret("default", "fail-cert").is_none());

    m.stop().await;
}
