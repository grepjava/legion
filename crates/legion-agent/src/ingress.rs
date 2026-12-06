//! The ingress proxy (DESIGN.md §5.8): HTTP on every node that enables it,
//! each request sent to a ready task of the service its route names, by
//! the task's address and port. Routes match the `Host` header and the
//! longest path prefix, an exact host before a wildcard; tasks take turns.
//! The backend sees the client in `X-Forwarded-For`. Upgrades (HTTP/1.1
//! WebSocket and RFC 8441 WebSocket over HTTP/2) pass through. Clients speak
//! HTTP/1.1 or HTTP/2 (over TLS by ALPN, in the clear by its preface);
//! backends speak HTTP/1.1 by default or HTTP/2 cleartext (`h2c` / `grpc`),
//! over connections kept open for the next request. Safe and idempotent
//! requests retry on another ready task when a backend refuses or resets the
//! connection before sending response headers.
//!
//! HTTPS serves the hosts of routes with `tls`, each with the certificate
//! in its Secret, chosen by SNI; the Secrets are read again when routes
//! change and every minute, so renewed certificates take over. While the
//! leader orders a route's certificate from an ACME authority, the proxy
//! answers its HTTP-01 challenges for the route's host.

use std::collections::{BTreeMap, BTreeSet};
use std::convert::Infallible;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use crate::ingress_controls::{
    RateLimiter, WeightedPicker, apply_cors_preflight, apply_response_controls,
    apply_route_headers, cors_origin_allowed, match_rule_applies,
};
pub use crate::ingress_metrics::{
    IngressMetrics, RequestGuard, WakeCoordinator, WakeError, WakeFn,
};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited, combinators::BoxBody};
use hyper::body::{Body as _, Incoming};
use hyper::header::{HOST, HeaderMap, HeaderName, HeaderValue};
use hyper::{Method, Request, Response, StatusCode, Version};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use hyper_util::rt::TokioIo;
use legion_api::dispatch::{Endpoints, NamespacedRoute, Routes, ScaleToZeroEndpoint};
use legion_api::route::{BackendProtocol, RouteBackend, RouteCors, RouteHeaders};
use legion_api::service::Protocol;
use ring::rand::{SecureRandom, SystemRandom};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::rustls::pki_types::pem::PemObject;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio_rustls::rustls::server::{ClientHello, ResolvesServerCert};
use tokio_rustls::rustls::sign::CertifiedKey;

type Body = BoxBody<Bytes, hyper::Error>;

/// How long a client has for its TLS handshake.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a backend has to accept the connection.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// How long a connection to a backend is kept open for another request.
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);

/// Largest request body buffered for idempotent retries when `retries > 0`.
const MAX_RETRY_BODY: u64 = 64 * 1024;

/// Where an ACME authority asks for a challenge's key authorization.
const CHALLENGE_PATH: &str = "/.well-known/acme-challenge/";

/// How often the routes' certificates are read again.
const CERTIFICATES_PERIOD: Duration = Duration::from_secs(60);

struct Proxy {
    routes: watch::Receiver<Routes>,
    endpoints: watch::Receiver<Endpoints>,
    turn: AtomicUsize,
    https: bool,
    /// HTTP/1.1 to the backends, keeping connections open between requests.
    client: Client<HttpConnector, Body>,
    /// HTTP/2 cleartext (`h2c` / `grpc`) to the backends, multiplexed.
    h2_client: Client<HttpConnector, Body>,
    rng: SystemRandom,
    weights: Mutex<WeightedPicker>,
    rate_limiter: Mutex<RateLimiter>,
    metrics: Arc<IngressMetrics>,
    wake: Option<Arc<WakeCoordinator>>,
}

/// A matched route and its candidate backend addresses in round-robin order.
enum ServiceLookup {
    Ready(Vec<SocketAddr>, usize),
    Zero(Option<ScaleToZeroEndpoint>),
}

struct ResolvedRoute {
    protocol: BackendProtocol,
    retries: Option<u32>,
    addrs: Vec<SocketAddr>,
    start: usize,
    headers: Option<RouteHeaders>,
    cors: Option<RouteCors>,
    wake_deadline: Option<Instant>,
}

impl ResolvedRoute {
    fn addr(&self, attempt: usize) -> SocketAddr {
        self.addrs[(self.start + attempt) % self.addrs.len()]
    }
}

/// Serves HTTP on `listener` until the task is dropped.
pub async fn serve(
    listener: TcpListener,
    routes: watch::Receiver<Routes>,
    endpoints: watch::Receiver<Endpoints>,
) {
    serve_with(
        listener,
        routes,
        endpoints,
        Arc::new(IngressMetrics::new()),
        None,
    )
    .await
}

/// Serves HTTP on `listener`, reporting traffic into `metrics` and holding
/// requests for scaled-to-zero Services via `wake`.
pub async fn serve_with(
    listener: TcpListener,
    routes: watch::Receiver<Routes>,
    endpoints: watch::Receiver<Endpoints>,
    metrics: Arc<IngressMetrics>,
    wake: Option<Arc<WakeCoordinator>>,
) {
    run(listener, routes, endpoints, None, metrics, wake).await
}

/// Serves HTTPS on `listener`, with the certificates `certificates` holds.
pub async fn serve_tls(
    listener: TcpListener,
    routes: watch::Receiver<Routes>,
    endpoints: watch::Receiver<Endpoints>,
    certificates: Arc<Certificates>,
) {
    serve_tls_with(
        listener,
        routes,
        endpoints,
        certificates,
        Arc::new(IngressMetrics::new()),
        None,
    )
    .await
}

/// Serves HTTPS on `listener`, reporting traffic into `metrics` and holding
/// requests for scaled-to-zero Services via `wake`.
pub async fn serve_tls_with(
    listener: TcpListener,
    routes: watch::Receiver<Routes>,
    endpoints: watch::Receiver<Endpoints>,
    certificates: Arc<Certificates>,
    metrics: Arc<IngressMetrics>,
    wake: Option<Arc<WakeCoordinator>>,
) {
    let mut config = ServerConfig::builder()
        .with_no_client_auth()
        .with_cert_resolver(certificates);
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    let acceptor = TlsAcceptor::from(Arc::new(config));
    run(listener, routes, endpoints, Some(acceptor), metrics, wake).await
}

async fn run(
    listener: TcpListener,
    routes: watch::Receiver<Routes>,
    endpoints: watch::Receiver<Endpoints>,
    tls: Option<TlsAcceptor>,
    metrics: Arc<IngressMetrics>,
    wake: Option<Arc<WakeCoordinator>>,
) {
    let make_connector = || {
        let mut connector = HttpConnector::new();
        connector.set_connect_timeout(Some(CONNECT_TIMEOUT));
        connector.set_nodelay(true);
        connector
    };
    let client = Client::builder(TokioExecutor::new())
        .pool_idle_timeout(IDLE_TIMEOUT)
        .build(make_connector());
    let h2_client = Client::builder(TokioExecutor::new())
        .http2_only(true)
        .pool_idle_timeout(IDLE_TIMEOUT)
        .build(make_connector());
    let proxy = Arc::new(Proxy {
        routes,
        endpoints,
        turn: AtomicUsize::new(0),
        https: tls.is_some(),
        client,
        h2_client,
        rng: SystemRandom::new(),
        weights: Mutex::new(WeightedPicker::default()),
        rate_limiter: Mutex::new(RateLimiter::new()),
        metrics,
        wake,
    });
    loop {
        let (stream, client) = match listener.accept().await {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!("ingress: accepting: {e}");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let (proxy, tls) = (proxy.clone(), tls.clone());
        tokio::spawn(async move {
            match tls {
                None => connection(stream, proxy, client).await,
                // A client that never finishes its handshake is let go.
                Some(acceptor) => {
                    match tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(stream)).await {
                        Ok(Ok(stream)) => connection(stream, proxy, client).await,
                        Ok(Err(e)) => tracing::debug!(%client, "ingress TLS handshake: {e}"),
                        Err(_) => tracing::debug!(%client, "ingress TLS handshake timed out"),
                    }
                }
            }
        });
    }
}

async fn connection<IO>(io: IO, proxy: Arc<Proxy>, client: SocketAddr)
where
    IO: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let service = hyper::service::service_fn(move |req| {
        let proxy = proxy.clone();
        async move { Ok::<_, Infallible>(proxy.handle(req, client).await) }
    });
    let mut builder = hyper_util::server::conn::auto::Builder::new(TokioExecutor::new());
    builder.http2().enable_connect_protocol();
    let conn = builder.serve_connection_with_upgrades(TokioIo::new(io), service);
    if let Err(e) = conn.await {
        tracing::debug!(%client, "ingress connection: {e}");
    }
}

/// The certificates of routes with `tls`, by host as the routes give it
/// (`*.example.org` included), chosen by the client's SNI.
#[derive(Debug, Default)]
pub struct Certificates {
    /// Each with the namespace whose Secret it came from.
    by_host: RwLock<BTreeMap<String, (String, Arc<CertifiedKey>)>>,
}

impl Certificates {
    /// Parses `pem`, a certificate chain and its private key, for `host`,
    /// from a Secret of `namespace`.
    pub fn set(&self, host: &str, namespace: &str, pem: &[u8]) -> Result<(), String> {
        let certs = CertificateDer::pem_slice_iter(pem)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("certificates: {e}"))?;
        if certs.is_empty() {
            return Err("no certificate in the PEM".into());
        }
        let key = PrivateKeyDer::from_pem_slice(pem).map_err(|e| format!("private key: {e}"))?;
        let key = tokio_rustls::rustls::crypto::ring::sign::any_supported_type(&key)
            .map_err(|e| format!("private key: {e}"))?;
        let certified = CertifiedKey::new(certs, key);
        certified
            .keys_match()
            .map_err(|e| format!("the key is not the certificate's: {e}"))?;
        self.by_host
            .write()
            .unwrap()
            .insert(host.to_owned(), (namespace.to_owned(), Arc::new(certified)));
        Ok(())
    }

    /// Drops the certificates of all but `wanted`, hosts with the namespace
    /// serving each: a host that moved to another namespace must not go on
    /// serving the old one's, which its new backend has no right to.
    pub fn retain(&self, wanted: &BTreeSet<(String, String)>) {
        self.by_host
            .write()
            .unwrap()
            .retain(|host, (namespace, _)| wanted.contains(&(host.clone(), namespace.clone())));
    }

    fn get(&self, sni: &str) -> Option<Arc<CertifiedKey>> {
        let by_host = self.by_host.read().unwrap();
        let sni = sni.to_ascii_lowercase();
        let found = by_host.get(&sni).or_else(|| {
            let (_, domain) = sni.split_once('.')?;
            by_host.get(&format!("*.{domain}"))
        });
        found.map(|(_, certified)| certified.clone())
    }
}

impl ResolvesServerCert for Certificates {
    fn resolve(&self, hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        self.get(hello.server_name()?)
    }
}

/// Keeps `certificates` holding those of the routes' Secrets, read with
/// `read` (namespace, name) when routes change and every
/// [`CERTIFICATES_PERIOD`]. One that cannot be read keeps what was read
/// before, while its host stays in the namespace it was read for.
pub async fn follow_certificates<F, Fut>(
    mut routes: watch::Receiver<Routes>,
    certificates: Arc<Certificates>,
    read: F,
) where
    F: Fn(String, String) -> Fut,
    Fut: std::future::Future<Output = Result<Option<Vec<u8>>, String>>,
{
    loop {
        let wanted: Vec<(String, String, String)> = routes
            .borrow_and_update()
            .iter()
            .filter_map(|r| {
                let tls = r.spec.tls.as_ref()?;
                Some((r.spec.host.clone(), r.namespace.clone(), tls.secret.clone()))
            })
            .collect();
        let serving = wanted.iter().map(|(h, n, _)| (h.clone(), n.clone()));
        certificates.retain(&serving.collect());
        for (host, namespace, secret) in wanted {
            let outcome = match read(namespace.clone(), secret.clone()).await {
                Ok(Some(pem)) => certificates.set(&host, &namespace, &pem),
                Ok(None) => Err("no such Secret".into()),
                Err(e) => Err(e),
            };
            if let Err(e) = outcome {
                let secret = format!("{namespace}/{secret}");
                tracing::warn!(%host, %secret, "route certificate: {e}");
            }
        }
        tokio::select! {
            changed = routes.changed() => if changed.is_err() { return },
            _ = tokio::time::sleep(CERTIFICATES_PERIOD) => {}
        }
    }
}

fn reply(status: StatusCode, message: &str) -> Response<Body> {
    let mut r = Response::new(full_body(Bytes::from(format!("{message}\n"))));
    *r.status_mut() = status;
    r
}

fn full_body(bytes: Bytes) -> Body {
    Full::new(bytes).map_err(|never| match never {}).boxed()
}

fn format_error(backend: SocketAddr, e: &hyper_util::client::legacy::Error) -> Response<Body> {
    if timed_out(e) {
        return reply(
            StatusCode::GATEWAY_TIMEOUT,
            &format!("{backend}: timed out"),
        );
    }
    let why = std::iter::successors(Some(e as &dyn std::error::Error), |e| e.source())
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(": ");
    reply(StatusCode::BAD_GATEWAY, &format!("{backend}: {why}"))
}

impl Proxy {
    /// The key authorization for challenge `token` of a route of `host`.
    fn challenge(&self, host: &str, token: &str) -> Option<String> {
        let routes = self.routes.borrow();
        routes
            .iter()
            .filter(|r| r.spec.host == host)
            .find_map(|r| r.challenges.get(token).cloned())
    }

    /// Finds the best matching route for `(host, path)`.
    fn match_route(&self, host: &str, path: &str) -> Option<NamespacedRoute> {
        let routes = self.routes.borrow();
        routes
            .iter()
            .filter_map(|r| Some((r.spec.matches(host, path)?, r)))
            .max_by_key(|(rank, _)| *rank)
            .map(|(_, r)| r.clone())
    }

    fn select_service(
        &self,
        route: &NamespacedRoute,
        req_headers: &HeaderMap,
    ) -> Result<(String, Option<u16>), Box<Response<Body>>> {
        if let Some(m) = route
            .spec
            .matches
            .iter()
            .find(|m| match_rule_applies(m, req_headers))
        {
            return Ok((m.service.clone(), m.port));
        }
        let backends = route.spec.effective_backends();
        let active: Vec<&RouteBackend> = backends.iter().filter(|b| b.weight > 0).collect();
        if active.is_empty() {
            return Err(Box::new(reply(
                StatusCode::SERVICE_UNAVAILABLE,
                &format!(
                    "route {}/{}: no active backend",
                    route.namespace, route.name
                ),
            )));
        }
        let picked = self
            .weights
            .lock()
            .unwrap()
            .pick(&route.namespace, &route.name, &active);
        Ok((picked.service.clone(), picked.port))
    }

    fn lookup_service(
        &self,
        route: &NamespacedRoute,
        svc_name: &str,
        svc_port: Option<u16>,
    ) -> Result<ServiceLookup, Box<Response<Body>>> {
        let endpoints = self.endpoints.borrow();
        let service = endpoints
            .iter()
            .find(|s| !s.job && s.namespace == route.namespace && s.name == svc_name)
            .ok_or_else(|| {
                let what = format!("service {}/{svc_name}", route.namespace);
                Box::new(reply(
                    StatusCode::SERVICE_UNAVAILABLE,
                    &format!("no {what}"),
                ))
            })?;
        let tcp: Vec<_> = service
            .ports
            .iter()
            .filter(|p| p.protocol == Protocol::Tcp)
            .collect();
        let port = match svc_port {
            Some(want) => tcp.iter().find(|p| p.port == want),
            None if tcp.len() == 1 => tcp.first(),
            None => None,
        }
        .ok_or_else(|| {
            let why = format!(
                "route {}/{}: service {svc_name} has no such port",
                route.namespace, route.name
            );
            Box::new(reply(StatusCode::BAD_GATEWAY, &why))
        })?;
        if service.ready.is_empty() {
            return Ok(ServiceLookup::Zero(service.scale_to_zero));
        }
        let start = self.turn.fetch_add(1, Ordering::Relaxed) % service.ready.len();
        let addrs = service
            .ready
            .iter()
            .map(|&ip: &Ipv4Addr| SocketAddr::from((ip, port.target)))
            .collect();
        Ok(ServiceLookup::Ready(addrs, start))
    }

    async fn resolve_backend(
        &self,
        route: &NamespacedRoute,
        req_headers: &HeaderMap,
    ) -> Result<(ResolvedRoute, RequestGuard), Box<Response<Body>>> {
        let (svc_name, svc_port) = self.select_service(route, req_headers)?;
        let initial = self.lookup_service(route, &svc_name, svc_port)?;
        let mut guard = self.metrics.begin_request(&route.namespace, &svc_name);
        let (addrs, start, wake_deadline) = match initial {
            ServiceLookup::Ready(addrs, start) => (addrs, start, None),
            ServiceLookup::Zero(Some(cfg)) => {
                let Some(wake) = &self.wake else {
                    return Err(Box::new(reply(
                        StatusCode::SERVICE_UNAVAILABLE,
                        &format!("no ready task of {svc_name}"),
                    )));
                };
                let mut eps = self.endpoints.clone();
                let deadline = match wake
                    .wait_for_ready(&route.namespace, &svc_name, &cfg, &mut eps)
                    .await
                {
                    Ok(deadline) => deadline,
                    Err(WakeError::QueueFull) => {
                        let mut resp = reply(
                            StatusCode::SERVICE_UNAVAILABLE,
                            &format!("service {svc_name} wake queue full"),
                        );
                        resp.headers_mut()
                            .insert(hyper::header::RETRY_AFTER, HeaderValue::from_static("1"));
                        return Err(Box::new(resp));
                    }
                    Err(WakeError::Timeout) => {
                        return Err(Box::new(reply(
                            StatusCode::GATEWAY_TIMEOUT,
                            &format!("timed out waking service {svc_name}"),
                        )));
                    }
                    Err(WakeError::CannotWake) => {
                        return Err(Box::new(reply(
                            StatusCode::SERVICE_UNAVAILABLE,
                            &format!("no ready task of {svc_name}"),
                        )));
                    }
                };
                guard.reset_latency_timer();
                match self.lookup_service(route, &svc_name, svc_port)? {
                    ServiceLookup::Ready(addrs, start) => (addrs, start, Some(deadline)),
                    ServiceLookup::Zero(_) => {
                        return Err(Box::new(reply(
                            StatusCode::SERVICE_UNAVAILABLE,
                            &format!("no ready task of {svc_name}"),
                        )));
                    }
                }
            }
            ServiceLookup::Zero(None) => {
                return Err(Box::new(reply(
                    StatusCode::SERVICE_UNAVAILABLE,
                    &format!("no ready task of {svc_name}"),
                )));
            }
        };
        Ok((
            ResolvedRoute {
                protocol: route.spec.protocol,
                retries: route.spec.retries,
                addrs,
                start,
                headers: route.spec.headers.clone(),
                cors: route.spec.cors.clone(),
                wake_deadline,
            },
            guard,
        ))
    }

    fn apply_forwarded_headers(
        &self,
        headers: &mut HeaderMap,
        client: SocketAddr,
        host: &str,
        authority: Option<&str>,
    ) {
        // Earlier proxies' addresses, on as many header lines as they came.
        let forwarded: Vec<&str> = headers
            .get_all("x-forwarded-for")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .collect();
        let forwarded = match forwarded.is_empty() {
            true => client.ip().to_string(),
            false => format!("{}, {}", forwarded.join(", "), client.ip()),
        };
        if let Ok(v) = HeaderValue::from_str(&forwarded) {
            headers.insert("x-forwarded-for", v);
        }
        if let Ok(v) = HeaderValue::from_str(host) {
            headers.insert("x-forwarded-host", v);
        }
        let proto = if self.https { "https" } else { "http" };
        headers.insert("x-forwarded-proto", HeaderValue::from_static(proto));
        // An HTTP/2 request names its host in its URI alone; an HTTP/1.1
        // backend reads it from `Host`.
        if !headers.contains_key(HOST)
            && let Some(authority) = authority
            && let Ok(v) = HeaderValue::from_str(authority)
        {
            headers.insert(HOST, v);
        }
    }

    async fn handle(&self, mut req: Request<Incoming>, client: SocketAddr) -> Response<Body> {
        let host = req
            .headers()
            .get(HOST)
            .and_then(|h| h.to_str().ok())
            .filter(|h| !h.is_empty())
            .or_else(|| req.uri().host())
            .unwrap_or_default();
        let host = host
            .rsplit_once(':')
            .filter(|(_, port)| port.bytes().all(|b| b.is_ascii_digit()))
            .map_or(host, |(name, _)| name)
            .to_ascii_lowercase();
        if let Some(token) = req.uri().path().strip_prefix(CHALLENGE_PATH)
            && let Some(answer) = self.challenge(&host, token)
        {
            let mut r = Response::new(full_body(Bytes::from(answer)));
            r.headers_mut().insert(
                hyper::header::CONTENT_TYPE,
                HeaderValue::from_static("application/octet-stream"),
            );
            return r;
        }
        let Some(route) = self.match_route(&host, req.uri().path()) else {
            return reply(
                StatusCode::NOT_FOUND,
                &format!("no route for {host}{}", req.uri().path()),
            );
        };
        let origin = req
            .headers()
            .get(hyper::header::ORIGIN)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);

        if let Some(rl) = &route.spec.rate_limit {
            let check = self.rate_limiter.lock().unwrap().check(
                &route.namespace,
                &route.name,
                client.ip(),
                rl,
                Instant::now(),
            );
            if let Err(retry_after) = check {
                let mut resp = reply(StatusCode::TOO_MANY_REQUESTS, "rate limit exceeded");
                if let Ok(v) = HeaderValue::from_str(&retry_after.to_string()) {
                    resp.headers_mut().insert(hyper::header::RETRY_AFTER, v);
                }
                apply_response_controls(
                    resp.headers_mut(),
                    route.spec.headers.as_ref(),
                    route.spec.cors.as_ref(),
                    origin.as_deref(),
                );
                return resp;
            }
        }

        if let Some(cors) = &route.spec.cors
            && req.method() == Method::OPTIONS
            && req.headers().contains_key("access-control-request-method")
            && let Some(orig) = origin.as_deref()
            && cors_origin_allowed(cors, orig)
        {
            let mut resp = Response::new(full_body(Bytes::new()));
            *resp.status_mut() = StatusCode::NO_CONTENT;
            apply_route_headers(resp.headers_mut(), route.spec.headers.as_ref());
            apply_cors_preflight(
                resp.headers_mut(),
                cors,
                orig,
                req.headers().get("access-control-request-headers"),
            );
            return resp;
        }

        let (resolved, mut metric_guard) = match self.resolve_backend(&route, req.headers()).await {
            Ok(b) => b,
            Err(resp) => return *resp,
        };

        let raw_pq = req.uri().path_and_query().map_or("/", |pq| pq.as_str());
        let pq = route.spec.rewrite_request_path(raw_pq).into_owned();

        // RFC 8441 Extended CONNECT (e.g. WebSocket over HTTP/2).
        if req.method() == Method::CONNECT
            && let Some(ext_proto) = req.extensions().get::<hyper::ext::Protocol>().cloned()
        {
            return self
                .handle_h2_connect(
                    req,
                    client,
                    &host,
                    &pq,
                    &resolved,
                    ext_proto,
                    &mut metric_guard,
                )
                .await;
        }

        // Only HTTP/1.1 upgrades: HTTP/2 uses Extended CONNECT (handled above).
        let wants_upgrade = req.version() == Version::HTTP_11
            && req.headers().contains_key(hyper::header::UPGRADE)
            && resolved.protocol == BackendProtocol::Http1;

        let authority = req.uri().authority().map(|a| a.as_str().to_owned());

        match resolved.protocol {
            BackendProtocol::Http1 => {
                hop_by_hop(req.headers_mut(), wants_upgrade);
                self.apply_forwarded_headers(
                    req.headers_mut(),
                    client,
                    &host,
                    authority.as_deref(),
                );
            }
            BackendProtocol::H2c => {
                hop_by_hop_h2(req.headers_mut());
                self.apply_forwarded_headers(
                    req.headers_mut(),
                    client,
                    &host,
                    authority.as_deref(),
                );
                // hyper's HTTP/2 client sets `:authority` from the request URI;
                // keeping a different `Host` header can confuse strict h2 servers,
                // while `X-Forwarded-Host` carries the original host name.
                req.headers_mut().remove(HOST);
            }
        }

        if wants_upgrade {
            let backend = resolved.addr(0);
            *req.version_mut() = Version::HTTP_11;
            *req.uri_mut() = match format!("http://{backend}{pq}").parse() {
                Ok(uri) => uri,
                Err(e) => return reply(StatusCode::BAD_REQUEST, &format!("{pq}: {e}")),
            };
            let upgrade = hyper::upgrade::on(&mut req);
            let out_req = req.map(BodyExt::boxed);
            let mut resp = match self.client.request(out_req).await {
                Ok(r) => {
                    metric_guard.record_response();
                    r
                }
                Err(e) => return format_error(backend, &e),
            };
            if resp.status() == StatusCode::SWITCHING_PROTOCOLS {
                let backend_side = hyper::upgrade::on(&mut resp);
                tokio::spawn(async move {
                    let (Ok(c), Ok(b)) = (upgrade.await, backend_side.await) else {
                        return;
                    };
                    let (mut c, mut b) = (TokioIo::new(c), TokioIo::new(b));
                    let _ = tokio::io::copy_bidirectional(&mut c, &mut b).await;
                });
            } else {
                hop_by_hop(resp.headers_mut(), false);
                apply_response_controls(
                    resp.headers_mut(),
                    resolved.headers.as_ref(),
                    resolved.cors.as_ref(),
                    origin.as_deref(),
                );
            }
            return resp.map(BodyExt::boxed);
        }

        let max_retries = retry_budget(req.method(), resolved.retries, resolved.addrs.len());
        let woke = resolved.wake_deadline.is_some();
        let (parts, incoming) = req.into_parts();
        let hint = incoming.size_hint();
        let buffered_body = if (max_retries > 0 || woke) && hint.exact() == Some(0) {
            Some(Bytes::new())
        } else if (max_retries > 0 && resolved.retries.is_some() || woke)
            && hint.upper().is_some_and(|u| u <= MAX_RETRY_BODY)
        {
            match Limited::new(incoming, MAX_RETRY_BODY as usize)
                .collect()
                .await
            {
                Ok(collected) => Some(collected.to_bytes()),
                Err(e) => return reply(StatusCode::BAD_REQUEST, &format!("request body: {e}")),
            }
        } else {
            // Single attempt with streaming body (no buffering).
            let backend = resolved.addr(0);
            let mut out = Request::from_parts(parts, incoming.boxed());
            if let Err(e) = set_backend_target(&mut out, backend, &pq, resolved.protocol) {
                return reply(StatusCode::BAD_REQUEST, &e);
            }
            return self
                .send_once(
                    out,
                    backend,
                    &resolved,
                    origin.as_deref(),
                    &mut metric_guard,
                )
                .await;
        };

        let body_bytes = buffered_body.expect("checked above");
        let attempts = (max_retries as usize) + 1;
        let mut attempt = 0usize;
        loop {
            let backend = resolved.addr(attempt);
            let mut builder = Request::builder().method(parts.method.clone());
            if let Some(headers) = builder.headers_mut() {
                *headers = parts.headers.clone();
            }
            let mut out = match builder.body(full_body(body_bytes.clone())) {
                Ok(r) => r,
                Err(e) => return reply(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
            };
            if let Err(e) = set_backend_target(&mut out, backend, &pq, resolved.protocol) {
                return reply(StatusCode::BAD_REQUEST, &e);
            }
            let res = match resolved.protocol {
                BackendProtocol::Http1 => self.client.request(out).await,
                BackendProtocol::H2c => self.h2_client.request(out).await,
            };
            match res {
                Ok(mut resp) => {
                    metric_guard.record_response();
                    clean_response_headers(resp.headers_mut(), resolved.protocol);
                    apply_response_controls(
                        resp.headers_mut(),
                        resolved.headers.as_ref(),
                        resolved.cors.as_ref(),
                        origin.as_deref(),
                    );
                    return resp.map(BodyExt::boxed);
                }
                Err(e)
                    if e.is_connect()
                        && resolved.wake_deadline.is_some_and(|d| Instant::now() < d) =>
                {
                    tracing::debug!(%backend, "woken backend still binding; retrying: {e}");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                }
                Err(e) if attempt + 1 < attempts && is_retryable_error(&e) => {
                    attempt += 1;
                    tracing::debug!(
                        %backend,
                        attempt,
                        "ingress retrying request on next backend: {e}"
                    );
                    continue;
                }
                Err(e) => return format_error(backend, &e),
            }
        }
    }

    async fn send_once(
        &self,
        req: Request<Body>,
        backend: SocketAddr,
        resolved: &ResolvedRoute,
        origin: Option<&str>,
        metric_guard: &mut RequestGuard,
    ) -> Response<Body> {
        let res = match resolved.protocol {
            BackendProtocol::Http1 => self.client.request(req).await,
            BackendProtocol::H2c => self.h2_client.request(req).await,
        };
        match res {
            Ok(mut resp) => {
                metric_guard.record_response();
                clean_response_headers(resp.headers_mut(), resolved.protocol);
                apply_response_controls(
                    resp.headers_mut(),
                    resolved.headers.as_ref(),
                    resolved.cors.as_ref(),
                    origin,
                );
                resp.map(BodyExt::boxed)
            }
            Err(e) => format_error(backend, &e),
        }
    }

    /// Handles RFC 8441 Extended CONNECT (`:protocol = websocket` etc.):
    /// - Against an HTTP/1.1 backend: translates `:protocol = websocket` into
    ///   an HTTP/1.1 WebSocket upgrade (`101 Switching Protocols` → HTTP/2 `200 OK`).
    /// - Against an `h2c` backend: forwards the Extended CONNECT directly.
    #[allow(clippy::too_many_arguments)]
    async fn handle_h2_connect(
        &self,
        mut req: Request<Incoming>,
        client: SocketAddr,
        host: &str,
        pq: &str,
        resolved: &ResolvedRoute,
        ext_proto: hyper::ext::Protocol,
        metric_guard: &mut RequestGuard,
    ) -> Response<Body> {
        let backend = resolved.addr(0);
        let authority = req.uri().authority().map(|a| a.as_str().to_owned());

        match resolved.protocol {
            BackendProtocol::Http1 => {
                if !ext_proto.as_str().eq_ignore_ascii_case("websocket") {
                    return reply(
                        StatusCode::NOT_IMPLEMENTED,
                        &format!(
                            "HTTP/2 Extended CONNECT protocol {:?} requires an h2c backend",
                            ext_proto.as_str()
                        ),
                    );
                }
                let client_side = hyper::upgrade::on(&mut req);
                let mut headers = req.headers().clone();
                hop_by_hop(&mut headers, true);
                self.apply_forwarded_headers(&mut headers, client, host, authority.as_deref());
                headers.insert(
                    hyper::header::CONNECTION,
                    HeaderValue::from_static("upgrade"),
                );
                headers.insert(
                    hyper::header::UPGRADE,
                    HeaderValue::from_static("websocket"),
                );
                if !headers.contains_key("sec-websocket-version") {
                    headers.insert("sec-websocket-version", HeaderValue::from_static("13"));
                }
                let mut key_bytes = [0u8; 16];
                if self.rng.fill(&mut key_bytes).is_err() {
                    return reply(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "failed to generate WebSocket key",
                    );
                }
                let key = STANDARD.encode(key_bytes);
                if let Ok(v) = HeaderValue::from_str(&key) {
                    headers.insert("sec-websocket-key", v);
                }
                let uri: hyper::Uri = match format!("http://{backend}{pq}").parse() {
                    Ok(u) => u,
                    Err(e) => return reply(StatusCode::BAD_REQUEST, &format!("{pq}: {e}")),
                };
                let mut builder = Request::builder()
                    .method(Method::GET)
                    .version(Version::HTTP_11)
                    .uri(uri);
                if let Some(h) = builder.headers_mut() {
                    *h = headers;
                }
                let out_req = match builder.body(full_body(Bytes::new())) {
                    Ok(r) => r,
                    Err(e) => return reply(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
                };
                let mut resp = match self.client.request(out_req).await {
                    Ok(r) => {
                        metric_guard.record_response();
                        r
                    }
                    Err(e) => return format_error(backend, &e),
                };
                if resp.status() != StatusCode::SWITCHING_PROTOCOLS {
                    hop_by_hop(resp.headers_mut(), false);
                    return resp.map(BodyExt::boxed);
                }
                let backend_side = hyper::upgrade::on(&mut resp);
                tokio::spawn(async move {
                    let (Ok(c), Ok(b)) = (client_side.await, backend_side.await) else {
                        return;
                    };
                    let (mut c, mut b) = (TokioIo::new(c), TokioIo::new(b));
                    let _ = tokio::io::copy_bidirectional(&mut c, &mut b).await;
                });
                let mut h2_resp = Response::new(full_body(Bytes::new()));
                *h2_resp.status_mut() = StatusCode::OK;
                let mut resp_headers = resp.headers().clone();
                hop_by_hop(&mut resp_headers, false);
                resp_headers.remove(HeaderName::from_static("sec-websocket-accept"));
                *h2_resp.headers_mut() = resp_headers;
                h2_resp
            }
            BackendProtocol::H2c => {
                let client_side = hyper::upgrade::on(&mut req);
                let mut headers = req.headers().clone();
                hop_by_hop_h2(&mut headers);
                self.apply_forwarded_headers(&mut headers, client, host, authority.as_deref());
                headers.remove(HOST);
                let uri: hyper::Uri = match format!("http://{backend}{pq}").parse() {
                    Ok(u) => u,
                    Err(e) => return reply(StatusCode::BAD_REQUEST, &format!("{pq}: {e}")),
                };
                let mut builder = Request::builder()
                    .method(Method::CONNECT)
                    .version(Version::HTTP_2)
                    .uri(uri)
                    .extension(ext_proto);
                if let Some(h) = builder.headers_mut() {
                    *h = headers;
                }
                let out_req = match builder.body(full_body(Bytes::new())) {
                    Ok(r) => r,
                    Err(e) => return reply(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
                };
                let mut resp = match self.h2_client.request(out_req).await {
                    Ok(r) => {
                        metric_guard.record_response();
                        r
                    }
                    Err(e) => return format_error(backend, &e),
                };
                if resp.status().is_success() {
                    let backend_side = hyper::upgrade::on(&mut resp);
                    tokio::spawn(async move {
                        let (Ok(c), Ok(b)) = (client_side.await, backend_side.await) else {
                            return;
                        };
                        let (mut c, mut b) = (TokioIo::new(c), TokioIo::new(b));
                        let _ = tokio::io::copy_bidirectional(&mut c, &mut b).await;
                    });
                }
                hop_by_hop_h2(resp.headers_mut());
                resp.map(BodyExt::boxed)
            }
        }
    }
}

fn set_backend_target(
    req: &mut Request<Body>,
    backend: SocketAddr,
    pq: &str,
    protocol: BackendProtocol,
) -> Result<(), String> {
    *req.version_mut() = match protocol {
        BackendProtocol::Http1 => Version::HTTP_11,
        BackendProtocol::H2c => Version::HTTP_2,
    };
    *req.uri_mut() = format!("http://{backend}{pq}")
        .parse()
        .map_err(|e| format!("{pq}: {e}"))?;
    Ok(())
}

fn clean_response_headers(headers: &mut HeaderMap, protocol: BackendProtocol) {
    match protocol {
        BackendProtocol::Http1 => hop_by_hop(headers, false),
        BackendProtocol::H2c => hop_by_hop_h2(headers),
    }
}

/// How many retries on distinct backends a request may attempt.
fn retry_budget(method: &Method, configured: Option<u32>, backend_count: usize) -> u32 {
    if backend_count <= 1 {
        return 0;
    }
    let max_other = (backend_count - 1) as u32;
    match configured {
        Some(0) => 0,
        Some(n)
            if matches!(
                *method,
                Method::GET | Method::HEAD | Method::OPTIONS | Method::PUT | Method::DELETE
            ) =>
        {
            n.min(max_other)
        }
        Some(_) => 0,
        None if matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS) => 1.min(max_other),
        None => 0,
    }
}

/// Whether a backend failure happened before response headers and is safe to
/// retry on another ready task.
fn is_retryable_error(e: &hyper_util::client::legacy::Error) -> bool {
    if e.is_connect() {
        return true;
    }
    std::iter::successors(Some(e as &(dyn std::error::Error + 'static)), |e| {
        e.source()
    })
    .any(|e| {
        if let Some(he) = e.downcast_ref::<hyper::Error>()
            && (he.is_closed() || he.is_incomplete_message() || he.is_canceled())
        {
            return true;
        }
        e.downcast_ref::<std::io::Error>().is_some_and(|io| {
            matches!(
                io.kind(),
                std::io::ErrorKind::ConnectionRefused
                    | std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::ConnectionAborted
                    | std::io::ErrorKind::BrokenPipe
                    | std::io::ErrorKind::UnexpectedEof
                    | std::io::ErrorKind::TimedOut
            )
        })
    })
}

/// Whether a backend did not accept the connection in time.
fn timed_out(e: &(dyn std::error::Error + 'static)) -> bool {
    std::iter::successors(Some(e), |e| e.source()).any(|e| {
        e.downcast_ref::<std::io::Error>()
            .is_some_and(|e| e.kind() == std::io::ErrorKind::TimedOut)
    })
}

/// Drops the headers meant for one connection alone (RFC 9110 §7.6.1):
/// those `Connection` names, and the usual ones. The client's would reach
/// the backend otherwise, and could have it drop the `X-Forwarded-*` the
/// proxy adds; the backend's would reach the client. An upgrade keeps what
/// it needs.
fn hop_by_hop(headers: &mut HeaderMap, upgrade: bool) {
    use hyper::header::{CONNECTION, TE, TRAILER, TRANSFER_ENCODING, UPGRADE};
    let named: Vec<String> = headers
        .get_all(CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(|n| n.trim().to_ascii_lowercase())
        .filter(|n| !n.is_empty() && !(upgrade && n == "upgrade"))
        // Never hop-by-hop: the backend needs it to know the site asked
        // for, and an HTTP/1.1 request names it nowhere else.
        .filter(|n| n != "host")
        .collect();
    for name in &named {
        headers.remove(name.as_str());
    }
    for name in ["keep-alive", "proxy-connection"] {
        headers.remove(name);
    }
    for name in [TE, TRAILER, TRANSFER_ENCODING] {
        headers.remove(name);
    }
    if !upgrade {
        headers.remove(CONNECTION);
        headers.remove(UPGRADE);
    } else {
        headers.insert(CONNECTION, HeaderValue::from_static("upgrade"));
    }
}

/// Drops HTTP/1.1 hop-by-hop headers forbidden in HTTP/2 (RFC 9113 §8.2.2)
/// while keeping `TE: trailers` (required by gRPC) and `Trailer`.
fn hop_by_hop_h2(headers: &mut HeaderMap) {
    use hyper::header::{CONNECTION, TE, TRANSFER_ENCODING, UPGRADE};
    let named: Vec<String> = headers
        .get_all(CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(|n| n.trim().to_ascii_lowercase())
        .filter(|n| !n.is_empty() && n != "host" && n != "te")
        .collect();
    for name in &named {
        headers.remove(name.as_str());
    }
    for name in ["keep-alive", "proxy-connection"] {
        headers.remove(name);
    }
    let keep_trailers = headers
        .get_all(TE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|t| t.trim().eq_ignore_ascii_case("trailers"));
    headers.remove(TE);
    if keep_trailers {
        headers.insert(TE, HeaderValue::from_static("trailers"));
    }
    for name in [CONNECTION, TRANSFER_ENCODING, UPGRADE] {
        headers.remove(name);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use legion_api::dispatch::{EndpointPort, NamespacedRoute, ServiceEndpoints};
    use legion_api::route::RouteSpec;
    use std::sync::atomic::AtomicU32;
    use tokio::net::TcpStream;

    /// A backend answering with its name, and the headers it was sent.
    async fn backend(name: &'static str) -> u16 {
        counted_backend(name).await.0
    }

    /// [`backend`], with the connections made to it so far.
    async fn counted_backend(name: &'static str) -> (u16, Arc<AtomicU32>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let connections = Arc::new(AtomicU32::new(0));
        let counted = connections.clone();
        tokio::spawn(async move {
            loop {
                let (s, _) = listener.accept().await.unwrap();
                counted.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(async move {
                    let svc =
                        hyper::service::service_fn(move |req: Request<Incoming>| async move {
                            let h = |k: &str| {
                                req.headers()
                                    .get(k)
                                    .map_or("-".to_owned(), |v| v.to_str().unwrap().to_owned())
                            };
                            let mut body = format!(
                                "{name} {} host={} xff={} xfh={}",
                                req.uri(),
                                h("host"),
                                h("x-forwarded-for"),
                                h("x-forwarded-host")
                            );
                            // Only when there, as they should not be.
                            for k in ["connection", "keep-alive"] {
                                if req.headers().contains_key(k) {
                                    body.push_str(&format!(" {k}={}", h(k)));
                                }
                            }
                            Ok::<_, Infallible>(Response::new(Full::new(Bytes::from(body))))
                        });
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(TokioIo::new(s), svc)
                        .await;
                });
            }
        });
        (port, connections)
    }

    fn route(name: &str, host: &str, path: &str, service: &str) -> NamespacedRoute {
        NamespacedRoute {
            namespace: "shop".into(),
            name: name.into(),
            spec: RouteSpec {
                host: host.into(),
                path: path.into(),
                service: service.into(),
                ..Default::default()
            },
            challenges: Default::default(),
        }
    }

    fn service(name: &str, target: u16, ready: Vec<Ipv4Addr>) -> ServiceEndpoints {
        ServiceEndpoints {
            namespace: "shop".into(),
            name: name.into(),
            uid: name.into(),
            labels: Default::default(),
            vip: None,
            ports: vec![EndpointPort {
                protocol: Protocol::Tcp,
                port: 80,
                target,
                published: None,
            }],
            ready: ready.clone(),
            alive: ready,
            ordinals: Default::default(),
            job: false,
            load_balancer: None,
            scale_to_zero: None,
        }
    }

    async fn get(proxy: SocketAddr, host: &str, path: &str) -> (StatusCode, String) {
        let stream = TcpStream::connect(proxy).await.unwrap();
        let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .unwrap();
        tokio::spawn(conn);
        let req = Request::get(path)
            .header(HOST, host)
            .body(Full::new(Bytes::new()))
            .unwrap();
        let resp = sender.send_request(req).await.unwrap();
        let status = resp.status();
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        (status, String::from_utf8_lossy(&body).trim().to_owned())
    }

    #[tokio::test]
    async fn every_forwarded_for_line_is_kept() {
        let web = backend("web").await;
        let (_routes_tx, routes) =
            watch::channel(vec![route("www", "shop.example.org", "/", "web")]);
        let (_endpoints_tx, endpoints) =
            watch::channel(vec![service("web", web, vec![Ipv4Addr::LOCALHOST])]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = listener.local_addr().unwrap();
        tokio::spawn(serve(listener, routes, endpoints));

        let stream = TcpStream::connect(proxy).await.unwrap();
        let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .unwrap();
        tokio::spawn(conn);
        let req = Request::get("/")
            .header(HOST, "shop.example.org")
            .header("x-forwarded-for", "10.0.0.1, 10.0.0.2")
            .header("x-forwarded-for", "10.0.0.3")
            .body(Full::new(Bytes::new()))
            .unwrap();
        let resp = sender.send_request(req).await.unwrap();
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        assert!(
            String::from_utf8_lossy(&body).contains("xff=10.0.0.1, 10.0.0.2, 10.0.0.3, 127.0.0.1 "),
            "{body:?}"
        );
    }

    /// What the client means for its connection to the proxy alone does
    /// not reach the backend: above all no header it names to drop the
    /// proxy's own.
    #[tokio::test]
    async fn connection_headers_stay_with_their_connection() {
        let web = backend("web").await;
        let (_routes_tx, routes) =
            watch::channel(vec![route("www", "shop.example.org", "/", "web")]);
        let (_endpoints_tx, endpoints) =
            watch::channel(vec![service("web", web, vec![Ipv4Addr::LOCALHOST])]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = listener.local_addr().unwrap();
        tokio::spawn(serve(listener, routes, endpoints));

        let stream = TcpStream::connect(proxy).await.unwrap();
        let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .unwrap();
        tokio::spawn(conn);
        let req = Request::get("/")
            .header(HOST, "shop.example.org")
            .header(
                "connection",
                "keep-alive, X-Forwarded-For, x-forwarded-host, Host",
            )
            .header("keep-alive", "timeout=5")
            .header("x-forwarded-for", "10.9.9.9")
            .body(Full::new(Bytes::new()))
            .unwrap();
        let resp = sender.send_request(req).await.unwrap();
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        let body = String::from_utf8_lossy(&body);
        // The client's own forwarded-for was named, so it goes; the
        // proxy's stay, and so does the host, named or not.
        assert_eq!(
            body,
            "web / host=shop.example.org xff=127.0.0.1 xfh=shop.example.org"
        );
    }

    #[tokio::test]
    async fn requests_go_to_the_routed_service() {
        let (web, api) = (backend("web").await, backend("api").await);
        let local = Ipv4Addr::LOCALHOST;
        let (routes_tx, routes) = watch::channel(vec![
            route("www", "shop.example.org", "/", "web"),
            route("api", "shop.example.org", "/api", "api"),
            route("any", "*.example.org", "/", "api"),
            route("down", "down.example.org", "/", "down"),
        ]);
        let (endpoints_tx, endpoints) = watch::channel(vec![
            service("web", web, vec![local]),
            service("api", api, vec![local]),
            service("down", 1, vec![]),
        ]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = listener.local_addr().unwrap();
        tokio::spawn(serve(listener, routes, endpoints));

        let (status, body) = get(proxy, "Shop.Example.org:8080", "/cart?x=1").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            body,
            "web /cart?x=1 host=Shop.Example.org:8080 xff=127.0.0.1 xfh=shop.example.org"
        );
        assert!(
            get(proxy, "shop.example.org", "/api/orders")
                .await
                .1
                .starts_with("api /api/orders")
        );
        assert!(
            get(proxy, "shop.example.org", "/apis")
                .await
                .1
                .starts_with("web ")
        );
        assert!(
            get(proxy, "www.example.org", "/")
                .await
                .1
                .starts_with("api ")
        );
        assert_eq!(
            get(proxy, "example.com", "/").await.0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            get(proxy, "down.example.org", "/").await.0,
            StatusCode::SERVICE_UNAVAILABLE
        );

        // Routes and endpoints follow their streams.
        routes_tx.send_modify(|r| r.retain(|r| r.name != "api"));
        assert!(
            get(proxy, "shop.example.org", "/api/orders")
                .await
                .1
                .starts_with("web ")
        );
        endpoints_tx.send_modify(|e| e[0].ready.clear());
        assert_eq!(
            get(proxy, "shop.example.org", "/").await.0,
            StatusCode::SERVICE_UNAVAILABLE
        );
        // A ready task that does not answer.
        endpoints_tx.send_modify(|e| {
            e[0].ready = vec![local];
            e[0].ports[0].target = 1;
        });
        assert_eq!(
            get(proxy, "shop.example.org", "/").await.0,
            StatusCode::BAD_GATEWAY
        );
    }

    #[tokio::test]
    async fn acme_challenges_answered_for_their_host() {
        let web = backend("web").await;
        let mut shop = route("www", "shop.example.org", "/", "web");
        shop.challenges
            .insert("tok-1".into(), "tok-1.thumbprint".into());
        let (_routes_tx, routes) =
            watch::channel(vec![shop, route("other", "other.example.org", "/", "web")]);
        let (_endpoints_tx, endpoints) =
            watch::channel(vec![service("web", web, vec![Ipv4Addr::LOCALHOST])]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = listener.local_addr().unwrap();
        tokio::spawn(serve(listener, routes, endpoints));

        let path = "/.well-known/acme-challenge/tok-1";
        assert_eq!(
            get(proxy, "Shop.example.org:80", path).await,
            (StatusCode::OK, "tok-1.thumbprint".to_owned())
        );
        // Other tokens, and the token on another host, go to the backend.
        let (status, body) = get(
            proxy,
            "shop.example.org",
            "/.well-known/acme-challenge/tok-2",
        )
        .await;
        assert_eq!(
            (status, body.split(' ').next()),
            (StatusCode::OK, Some("web"))
        );
        let (status, body) = get(proxy, "other.example.org", path).await;
        assert_eq!(
            (status, body.split(' ').next()),
            (StatusCode::OK, Some("web"))
        );
    }

    #[tokio::test]
    async fn http2_clients_and_backend_connections_kept() {
        let (web, connections) = counted_backend("web").await;
        let (_routes_tx, routes) =
            watch::channel(vec![route("www", "shop.example.org", "/", "web")]);
        let (_endpoints_tx, endpoints) =
            watch::channel(vec![service("web", web, vec![Ipv4Addr::LOCALHOST])]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = listener.local_addr().unwrap();
        tokio::spawn(serve(listener, routes, endpoints));

        // HTTP/1.1 requests on connections of their own share one to the
        // backend.
        for _ in 0..3 {
            let (status, body) = get(proxy, "shop.example.org", "/").await;
            assert_eq!(
                (status, body.split(' ').next()),
                (StatusCode::OK, Some("web"))
            );
        }
        assert_eq!(connections.load(Ordering::SeqCst), 1);

        // HTTP/2 in the clear, its host in its URI: the backend gets it as
        // `Host`.
        let stream = TcpStream::connect(proxy).await.unwrap();
        let (mut sender, conn) =
            hyper::client::conn::http2::handshake(TokioExecutor::new(), TokioIo::new(stream))
                .await
                .unwrap();
        tokio::spawn(conn);
        let req = Request::get("http://shop.example.org/h2?x=1")
            .body(Full::new(Bytes::new()))
            .unwrap();
        let resp = sender.send_request(req).await.unwrap();
        assert_eq!(
            (resp.status(), resp.version()),
            (StatusCode::OK, Version::HTTP_2)
        );
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(
            String::from_utf8_lossy(&body),
            "web /h2?x=1 host=shop.example.org xff=127.0.0.1 xfh=shop.example.org"
        );
        assert_eq!(connections.load(Ordering::SeqCst), 1);
    }

    /// A backend that switches to echoing whatever comes.
    async fn echo_backend() -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                let (s, _) = listener.accept().await.unwrap();
                tokio::spawn(async move {
                    let svc = hyper::service::service_fn(|mut req: Request<Incoming>| async move {
                        let ws_proto = req.headers().get("sec-websocket-protocol").cloned();
                        let up_hdr = req
                            .headers()
                            .get("upgrade")
                            .cloned()
                            .unwrap_or_else(|| HeaderValue::from_static("echo"));
                        tokio::spawn(async move {
                            let up = hyper::upgrade::on(&mut req).await.unwrap();
                            let mut io = TokioIo::new(up);
                            let (mut r, mut w) = tokio::io::split(&mut io);
                            let _ = tokio::io::copy(&mut r, &mut w).await;
                        });
                        let mut builder = Response::builder()
                            .status(StatusCode::SWITCHING_PROTOCOLS)
                            .header("upgrade", up_hdr)
                            .header("connection", "upgrade")
                            .header("sec-websocket-accept", "dummy-accept");
                        if let Some(p) = ws_proto {
                            builder = builder.header("sec-websocket-protocol", p);
                        }
                        let resp = builder.body(Full::new(Bytes::new())).unwrap();
                        Ok::<_, Infallible>(resp)
                    });
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(TokioIo::new(s), svc)
                        .with_upgrades()
                        .await;
                });
            }
        });
        port
    }

    #[tokio::test]
    async fn upgrades_pass_through() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let port = echo_backend().await;
        let (_routes_tx, routes) = watch::channel(vec![route("ws", "ws.example.org", "/", "ws")]);
        let (_endpoints_tx, endpoints) =
            watch::channel(vec![service("ws", port, vec![Ipv4Addr::LOCALHOST])]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = listener.local_addr().unwrap();
        tokio::spawn(serve(listener, routes, endpoints));

        let stream = TcpStream::connect(proxy).await.unwrap();
        let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .unwrap();
        tokio::spawn(conn.with_upgrades());
        let req = Request::get("/socket")
            .header(HOST, "ws.example.org")
            .header("upgrade", "echo")
            .header("connection", "upgrade")
            .body(Full::new(Bytes::new()))
            .unwrap();
        let resp = sender.send_request(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::SWITCHING_PROTOCOLS);
        let mut io = TokioIo::new(hyper::upgrade::on(resp).await.unwrap());
        io.write_all(b"ping").await.unwrap();
        let mut got = [0u8; 4];
        io.read_exact(&mut got).await.unwrap();
        assert_eq!(&got, b"ping");
    }

    #[tokio::test]
    async fn h2c_and_grpc_trailers_pass_through() {
        // An HTTP/2 cleartext backend mimicking gRPC: asserts HTTP/2, checks
        // `te: trailers`, echoes the request body and sends `grpc-status` in
        // HTTP/2 trailers.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                let (s, _) = listener.accept().await.unwrap();
                tokio::spawn(async move {
                    let svc = hyper::service::service_fn(|req: Request<Incoming>| async move {
                        assert_eq!(req.version(), Version::HTTP_2);
                        let te = req
                            .headers()
                            .get("te")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("-")
                            .to_owned();
                        let xfh = req
                            .headers()
                            .get("x-forwarded-host")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("-")
                            .to_owned();
                        let req_bytes = req.into_body().collect().await.unwrap().to_bytes();
                        let payload = Bytes::from(format!(
                            "h2c te={te} xfh={xfh} body={}",
                            String::from_utf8_lossy(&req_bytes)
                        ));
                        let mut trailers = HeaderMap::new();
                        trailers.insert("grpc-status", HeaderValue::from_static("0"));
                        trailers.insert("grpc-message", HeaderValue::from_static("ok"));
                        let body =
                            Full::new(payload).with_trailers(async move { Some(Ok(trailers)) });
                        let resp = Response::builder()
                            .status(StatusCode::OK)
                            .header("content-type", "application/grpc")
                            .body(body)
                            .unwrap();
                        Ok::<_, Infallible>(resp)
                    });
                    let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                        .serve_connection(TokioIo::new(s), svc)
                        .await;
                });
            }
        });

        let mut grpc_route = route("grpc", "grpc.example.org", "/", "grpc-svc");
        grpc_route.spec.protocol = BackendProtocol::H2c;
        let (_routes_tx, routes) = watch::channel(vec![grpc_route]);
        let (_endpoints_tx, endpoints) =
            watch::channel(vec![service("grpc-svc", port, vec![Ipv4Addr::LOCALHOST])]);
        let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = proxy_listener.local_addr().unwrap();
        tokio::spawn(serve(proxy_listener, routes, endpoints));

        let stream = TcpStream::connect(proxy).await.unwrap();
        let (mut sender, conn) =
            hyper::client::conn::http2::handshake(TokioExecutor::new(), TokioIo::new(stream))
                .await
                .unwrap();
        tokio::spawn(conn);
        let req = Request::post("http://grpc.example.org/pkg.Svc/Call")
            .header("content-type", "application/grpc")
            .header("te", "trailers")
            .body(Full::new(Bytes::from_static(b"hello-grpc")))
            .unwrap();
        let resp = sender.send_request(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(resp.version(), Version::HTTP_2);
        assert_eq!(
            resp.headers().get("content-type").unwrap(),
            "application/grpc"
        );
        let collected = resp.into_body().collect().await.unwrap();
        let trailers = collected.trailers().expect("gRPC trailers preserved");
        assert_eq!(trailers.get("grpc-status").unwrap(), "0");
        assert_eq!(trailers.get("grpc-message").unwrap(), "ok");
        assert_eq!(
            String::from_utf8_lossy(&collected.to_bytes()),
            "h2c te=trailers xfh=grpc.example.org body=hello-grpc"
        );
    }

    #[tokio::test]
    async fn websocket_over_http2_to_http1_backend() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let port = echo_backend().await;
        let (_routes_tx, routes) = watch::channel(vec![route("ws", "ws.example.org", "/", "ws")]);
        let (_endpoints_tx, endpoints) =
            watch::channel(vec![service("ws", port, vec![Ipv4Addr::LOCALHOST])]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = listener.local_addr().unwrap();
        tokio::spawn(serve(listener, routes, endpoints));

        let stream = TcpStream::connect(proxy).await.unwrap();
        let (mut sender, conn) =
            hyper::client::conn::http2::handshake(TokioExecutor::new(), TokioIo::new(stream))
                .await
                .unwrap();
        tokio::spawn(conn);
        // Wait briefly for the server's SETTINGS_ENABLE_CONNECT_PROTOCOL frame.
        tokio::time::sleep(Duration::from_millis(20)).await;
        let req = Request::builder()
            .method(Method::CONNECT)
            .uri("http://ws.example.org/chat")
            .extension(hyper::ext::Protocol::from_static("websocket"))
            .header("sec-websocket-protocol", "chat")
            .body(Full::new(Bytes::new()))
            .unwrap();
        let resp = sender.send_request(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers().get("sec-websocket-protocol").unwrap(),
            "chat"
        );
        assert!(!resp.headers().contains_key("sec-websocket-accept"));
        let mut io = TokioIo::new(hyper::upgrade::on(resp).await.unwrap());
        io.write_all(b"h2-ws").await.unwrap();
        let mut got = [0u8; 5];
        io.read_exact(&mut got).await.unwrap();
        assert_eq!(&got, b"h2-ws");
    }

    #[tokio::test]
    async fn websocket_over_http2_to_h2c_backend() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (s, _) = listener.accept().await.unwrap();
            let svc = hyper::service::service_fn(|mut req: Request<Incoming>| async move {
                assert_eq!(req.method(), Method::CONNECT);
                assert_eq!(
                    req.extensions()
                        .get::<hyper::ext::Protocol>()
                        .map(|p| p.as_str()),
                    Some("websocket")
                );
                tokio::spawn(async move {
                    let up = hyper::upgrade::on(&mut req).await.unwrap();
                    let mut io = TokioIo::new(up);
                    let (mut r, mut w) = tokio::io::split(&mut io);
                    let _ = tokio::io::copy(&mut r, &mut w).await;
                });
                Ok::<_, Infallible>(Response::new(Full::new(Bytes::new())))
            });
            let mut b = hyper::server::conn::http2::Builder::new(TokioExecutor::new());
            b.enable_connect_protocol();
            let _ = b.serve_connection(TokioIo::new(s), svc).await;
        });

        let mut ws_route = route("ws2", "ws2.example.org", "/", "ws2");
        ws_route.spec.protocol = BackendProtocol::H2c;
        let (_routes_tx, routes) = watch::channel(vec![ws_route]);
        let (_endpoints_tx, endpoints) =
            watch::channel(vec![service("ws2", port, vec![Ipv4Addr::LOCALHOST])]);
        let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = proxy_listener.local_addr().unwrap();
        tokio::spawn(serve(proxy_listener, routes, endpoints));

        let stream = TcpStream::connect(proxy).await.unwrap();
        let (mut sender, conn) =
            hyper::client::conn::http2::handshake(TokioExecutor::new(), TokioIo::new(stream))
                .await
                .unwrap();
        tokio::spawn(conn);
        tokio::time::sleep(Duration::from_millis(20)).await;
        let req = Request::builder()
            .method(Method::CONNECT)
            .uri("http://ws2.example.org/stream")
            .extension(hyper::ext::Protocol::from_static("websocket"))
            .body(Full::new(Bytes::new()))
            .unwrap();
        let resp = sender.send_request(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let mut io = TokioIo::new(hyper::upgrade::on(resp).await.unwrap());
        io.write_all(b"h2-end2end").await.unwrap();
        let mut got = [0u8; 10];
        io.read_exact(&mut got).await.unwrap();
        assert_eq!(&got, b"h2-end2end");
    }

    #[tokio::test]
    async fn retries_safe_and_idempotent_requests_on_dead_backend() {
        // Bind a good backend on 127.0.0.1 and use a second loopback IP
        // (127.0.0.2 on the same port, where nothing listens) as the failing
        // backend. Wait: on macOS/FreeBSD/Windows 127.0.0.2 might not be
        // configured or might bind differently, so instead accept & immediately
        // drop connections on the first backend, and answer 200 on the second!
        // Since ServiceEndpoints shares one target port across IPs, use a
        // backend that resets the first connection on 127.0.0.1 and answers
        // on the next — we can give the service two entries of 127.0.0.1!
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let hits = Arc::new(AtomicU32::new(0));
        let hits_srv = hits.clone();
        tokio::spawn(async move {
            loop {
                let (s, _) = listener.accept().await.unwrap();
                let n = hits_srv.fetch_add(1, Ordering::SeqCst);
                // Every even connection drops immediately before sending headers
                // (simulating a task stopping mid-rollout); odd connections serve.
                if n.is_multiple_of(2) {
                    drop(s);
                    continue;
                }
                tokio::spawn(async move {
                    let svc = hyper::service::service_fn(|req: Request<Incoming>| async move {
                        let method = req.method().clone();
                        let body = req.into_body().collect().await.unwrap().to_bytes();
                        Ok::<_, Infallible>(Response::new(Full::new(Bytes::from(format!(
                            "ok {method} {}",
                            String::from_utf8_lossy(&body)
                        )))))
                    });
                    let _ = hyper::server::conn::http1::Builder::new()
                        .keep_alive(false)
                        .serve_connection(TokioIo::new(s), svc)
                        .await;
                });
            }
        });

        let mut no_retry = route("nr", "noretry.example.org", "/", "flaky");
        no_retry.spec.retries = Some(0);
        let mut with_retry = route("wr", "retry.example.org", "/", "flaky");
        with_retry.spec.retries = Some(2);
        let (_routes_tx, routes) = watch::channel(vec![
            route("def", "default.example.org", "/", "flaky"),
            no_retry,
            with_retry,
        ]);
        let (_endpoints_tx, endpoints) = watch::channel(vec![service(
            "flaky",
            port,
            vec![Ipv4Addr::LOCALHOST, Ipv4Addr::LOCALHOST],
        )]);
        let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = proxy_listener.local_addr().unwrap();
        tokio::spawn(serve(proxy_listener, routes, endpoints));

        // 1. Default route: GET hits dropped conn #0, retries on conn #1 -> 200 OK!
        let (status, body) = get(proxy, "default.example.org", "/").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, "ok GET");

        // 2. Explicit retries: 0 -> hits dropped conn #2, does NOT retry -> 502!
        let (status, _) = get(proxy, "noretry.example.org", "/").await;
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        // Consume conn #3 so next test starts on an even (dropping) conn.
        let _ = get(proxy, "noretry.example.org", "/").await;

        // 3. Explicit retries: 2 -> PUT with body buffers & retries onto healthy conn!
        let stream = TcpStream::connect(proxy).await.unwrap();
        let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .unwrap();
        tokio::spawn(conn);
        let req = Request::put("/item")
            .header(HOST, "retry.example.org")
            .body(Full::new(Bytes::from_static(b"payload-42")))
            .unwrap();
        let resp = sender.send_request(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(String::from_utf8_lossy(&body), "ok PUT payload-42");

        // 4. POST is never retried even when retries: 2 -> hits dropped conn -> 502!
        let req = Request::post("/submit")
            .header(HOST, "retry.example.org")
            .body(Full::new(Bytes::from_static(b"once")))
            .unwrap();
        let resp = sender.send_request(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);
    }

    /// A self-signed certificate for `names`, with its key, in PEM.
    fn certificate(names: &[&str]) -> (String, CertificateDer<'static>) {
        let names: Vec<String> = names.iter().map(|n| (*n).to_owned()).collect();
        let c = rcgen::generate_simple_self_signed(names).unwrap();
        let pem = format!("{}{}", c.cert.pem(), c.signing_key.serialize_pem());
        (pem, c.cert.der().clone())
    }

    /// The certificate the proxy shows for `sni`, and the response to a GET.
    async fn get_tls(
        proxy: SocketAddr,
        sni: &str,
        trusted: &[CertificateDer<'static>],
    ) -> Result<String, String> {
        get_tls_alpn(proxy, sni, trusted, false).await
    }

    /// [`get_tls`], over HTTP/2 if `h2`, which ALPN agrees.
    async fn get_tls_alpn(
        proxy: SocketAddr,
        sni: &str,
        trusted: &[CertificateDer<'static>],
        h2: bool,
    ) -> Result<String, String> {
        use tokio_rustls::rustls::{ClientConfig, RootCertStore, pki_types::ServerName};
        let mut roots = RootCertStore::empty();
        for c in trusted {
            roots.add(c.clone()).unwrap();
        }
        let mut config = ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth();
        if h2 {
            config.alpn_protocols = vec![b"h2".to_vec()];
        }
        let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
        let tcp = TcpStream::connect(proxy).await.unwrap();
        let name = ServerName::try_from(sni.to_owned()).unwrap();
        let tls = connector
            .connect(name, tcp)
            .await
            .map_err(|e| e.to_string())?;
        if h2 {
            assert_eq!(tls.get_ref().1.alpn_protocol(), Some(&b"h2"[..]));
            let (mut sender, conn) =
                hyper::client::conn::http2::handshake(TokioExecutor::new(), TokioIo::new(tls))
                    .await
                    .map_err(|e| e.to_string())?;
            tokio::spawn(conn);
            let req = Request::get(format!("https://{sni}/"))
                .body(Full::new(Bytes::new()))
                .unwrap();
            let resp = sender.send_request(req).await.map_err(|e| e.to_string())?;
            assert_eq!(resp.version(), Version::HTTP_2);
            let body = resp.into_body().collect().await.unwrap().to_bytes();
            return Ok(String::from_utf8_lossy(&body).trim().to_owned());
        }
        let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(tls))
            .await
            .map_err(|e| e.to_string())?;
        tokio::spawn(conn);
        let req = Request::get("/")
            .header(HOST, sni)
            .header("x-forwarded-proto", "made-up")
            .body(Full::new(Bytes::new()))
            .unwrap();
        let resp = sender.send_request(req).await.map_err(|e| e.to_string())?;
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        Ok(String::from_utf8_lossy(&body).trim().to_owned())
    }

    /// Seen at once, as coalesced updates are: the host's old route gone
    /// and a new one in another namespace, its Secret not there.
    #[tokio::test]
    async fn a_host_moved_to_another_namespace_keeps_no_certificate_of_the_old() {
        let mut shop = route("www", "shop.example.org", "/", "web");
        shop.spec.tls = Some(legion_api::route::RouteTls {
            secret: "cert".into(),
            acme: None,
        });
        let mut other = shop.clone();
        other.namespace = "other".into();
        let (routes_tx, routes) = watch::channel(vec![shop]);
        let (pem, _) = certificate(&["shop.example.org"]);
        let certificates: Arc<Certificates> = Arc::default();
        let read = move |namespace: String, _: String| {
            let found = (namespace == "shop").then(|| pem.clone().into_bytes());
            async move { Ok(found) }
        };
        tokio::spawn(follow_certificates(routes, certificates.clone(), read));
        for _ in 0..100 {
            if certificates.get("shop.example.org").is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(certificates.get("shop.example.org").is_some());

        routes_tx.send_replace(vec![other]);
        for _ in 0..100 {
            if certificates.get("shop.example.org").is_none() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the old namespace's certificate is still served");
    }

    #[tokio::test]
    async fn https_with_each_route_certificate() {
        let web = backend("web").await;
        let mut shop = route("www", "shop.example.org", "/", "web");
        shop.spec.tls = Some(legion_api::route::RouteTls {
            secret: "shop-cert".into(),
            acme: None,
        });
        let mut any = route("any", "*.example.org", "/", "web");
        any.spec.tls = Some(legion_api::route::RouteTls {
            secret: "wild-cert".into(),
            acme: None,
        });
        let (routes_tx, routes) = watch::channel(vec![shop, any]);
        let (_endpoints_tx, endpoints) =
            watch::channel(vec![service("web", web, vec![Ipv4Addr::LOCALHOST])]);
        let (shop_pem, shop_der) = certificate(&["shop.example.org"]);
        let (wild_pem, wild_der) = certificate(&["*.example.org"]);
        let secrets = Arc::new(std::sync::Mutex::new(BTreeMap::from([
            ("shop-cert".to_owned(), shop_pem.into_bytes()),
            ("wild-cert".to_owned(), wild_pem.into_bytes()),
            ("broken".to_owned(), b"not PEM".to_vec()),
        ])));
        let certificates: Arc<Certificates> = Arc::default();
        let read = {
            let secrets = secrets.clone();
            move |namespace: String, name: String| {
                let found = secrets.lock().unwrap().get(&name).cloned();
                async move {
                    assert_eq!(namespace, "shop");
                    Ok(found)
                }
            }
        };
        tokio::spawn(follow_certificates(
            routes.clone(),
            certificates.clone(),
            read,
        ));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = listener.local_addr().unwrap();
        tokio::spawn(serve_tls(listener, routes, endpoints, certificates.clone()));

        // Each host gets its own certificate, a wildcard the rest.
        let mut got = Err(String::new());
        for _ in 0..50 {
            got = get_tls(proxy, "shop.example.org", std::slice::from_ref(&shop_der)).await;
            if got.is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let body = got.unwrap();
        assert!(body.starts_with("web / host=shop.example.org"), "{body}");
        let body = get_tls_alpn(
            proxy,
            "shop.example.org",
            std::slice::from_ref(&shop_der),
            true,
        )
        .await
        .unwrap();
        assert!(body.starts_with("web / host=shop.example.org"), "{body}");
        assert!(
            get_tls(proxy, "www.example.org", std::slice::from_ref(&wild_der))
                .await
                .is_ok()
        );
        assert!(
            get_tls(proxy, "www.example.org", std::slice::from_ref(&shop_der))
                .await
                .is_err(),
            "the wildcard's certificate, not the shop's"
        );
        assert!(
            get_tls(
                proxy,
                "other.example.com",
                &[shop_der.clone(), wild_der.clone()]
            )
            .await
            .is_err(),
            "no certificate for a host without a route"
        );

        // A renewed certificate takes over once read again; a broken one
        // keeps the last good one.
        let (renewed_pem, renewed_der) = certificate(&["shop.example.org"]);
        secrets
            .lock()
            .unwrap()
            .insert("shop-cert".into(), renewed_pem.into_bytes());
        routes_tx.send_modify(|_| {});
        let mut renewed = false;
        for _ in 0..50 {
            if get_tls(
                proxy,
                "shop.example.org",
                std::slice::from_ref(&renewed_der),
            )
            .await
            .is_ok()
            {
                renewed = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(renewed);
        routes_tx.send_modify(|r| r[0].spec.tls.as_mut().unwrap().secret = "broken".into());
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(
            get_tls(
                proxy,
                "shop.example.org",
                std::slice::from_ref(&renewed_der)
            )
            .await
            .is_ok()
        );

        // A route gone takes its certificate with it.
        routes_tx.send_modify(|r| r.retain(|r| r.name != "www"));
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(
            certificates
                .get("shop.example.org")
                .is_some_and(|c| { c.cert[0] == wild_der }),
            "only the wildcard is left for the shop"
        );
    }

    async fn send_req(
        proxy: SocketAddr,
        method: Method,
        host: &str,
        path: &str,
        extra_headers: &[(&str, &str)],
    ) -> (StatusCode, HeaderMap, String) {
        let stream = TcpStream::connect(proxy).await.unwrap();
        let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .unwrap();
        tokio::spawn(conn);
        let mut b = Request::builder()
            .method(method)
            .uri(path)
            .header(HOST, host);
        for (k, v) in extra_headers {
            b = b.header(*k, *v);
        }
        let req = b.body(Full::new(Bytes::new())).unwrap();
        let resp = sender.send_request(req).await.unwrap();
        let status = resp.status();
        let headers = resp.headers().clone();
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            headers,
            String::from_utf8_lossy(&body).trim().to_owned(),
        )
    }

    #[tokio::test]
    async fn weighted_backends_split_traffic_and_honor_header_cookie_matches() {
        use legion_api::route::{RouteBackend, RouteMatch};
        let v1 = backend("v1").await;
        let v2 = backend("v2").await;
        let v3 = backend("v3").await;

        let mut r = route("canary", "app.example.org", "/", "");
        r.spec.backends = vec![
            RouteBackend {
                service: "v1".into(),
                port: None,
                weight: 80,
            },
            RouteBackend {
                service: "v2".into(),
                port: None,
                weight: 20,
            },
            RouteBackend {
                service: "v3".into(),
                port: None,
                weight: 0,
            },
        ];
        r.spec.matches = vec![RouteMatch {
            headers: [("x-canary".into(), "yes".into())].into_iter().collect(),
            cookies: [("beta".into(), "1".into())].into_iter().collect(),
            service: "v3".into(),
            port: None,
        }];

        let (_routes_tx, routes) = watch::channel(vec![r]);
        let (_endpoints_tx, endpoints) = watch::channel(vec![
            service("v1", v1, vec![Ipv4Addr::LOCALHOST]),
            service("v2", v2, vec![Ipv4Addr::LOCALHOST]),
            service("v3", v3, vec![Ipv4Addr::LOCALHOST]),
        ]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = listener.local_addr().unwrap();
        tokio::spawn(serve(listener, routes, endpoints));

        let mut counts = BTreeMap::new();
        for _ in 0..20 {
            let (st, body) = get(proxy, "app.example.org", "/").await;
            assert_eq!(st, StatusCode::OK);
            let who = body.split_whitespace().next().unwrap().to_owned();
            *counts.entry(who).or_insert(0usize) += 1;
        }
        assert_eq!(counts.get("v1"), Some(&16));
        assert_eq!(counts.get("v2"), Some(&4));
        assert_eq!(counts.get("v3"), None);

        // Header alone does not satisfy AND condition.
        let (st, _, body) = send_req(
            proxy,
            Method::GET,
            "app.example.org",
            "/",
            &[("X-Canary", "yes")],
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert!(!body.starts_with("v3 "), "unexpected v3 match: {body}");

        // Header + Cookie together route directly to zero-weight canary v3.
        let (st, _, body) = send_req(
            proxy,
            Method::GET,
            "app.example.org",
            "/test",
            &[("X-Canary", "yes"), ("Cookie", "a=0; beta=1; c=2")],
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert!(body.starts_with("v3 /test "), "expected v3, got: {body}");
    }

    #[tokio::test]
    async fn strip_prefix_and_rewrite_path_preserve_query() {
        let api = backend("api").await;

        let mut strip = route("strip", "api.example.org", "/api", "api");
        strip.spec.strip_prefix = true;

        let mut rewrite = route("rewrite", "api.example.org", "/v2", "api");
        rewrite.spec.rewrite_path = Some("/internal/v2".into());

        let (_routes_tx, routes) = watch::channel(vec![strip, rewrite]);
        let (_endpoints_tx, endpoints) =
            watch::channel(vec![service("api", api, vec![Ipv4Addr::LOCALHOST])]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = listener.local_addr().unwrap();
        tokio::spawn(serve(listener, routes, endpoints));

        let (st, body) = get(proxy, "api.example.org", "/api/items?page=2").await;
        assert_eq!(st, StatusCode::OK);
        assert!(body.starts_with("api /items?page=2 "), "{body}");

        let (st, body) = get(proxy, "api.example.org", "/api").await;
        assert_eq!(st, StatusCode::OK);
        assert!(body.starts_with("api / "), "{body}");

        let (st, body) = get(proxy, "api.example.org", "/v2/orders?id=7").await;
        assert_eq!(st, StatusCode::OK);
        assert!(body.starts_with("api /internal/v2/orders?id=7 "), "{body}");

        let (st, body) = get(proxy, "api.example.org", "/v2").await;
        assert_eq!(st, StatusCode::OK);
        assert!(body.starts_with("api /internal/v2 "), "{body}");
    }

    #[tokio::test]
    async fn custom_response_headers_and_cors_preflight() {
        // Backend returning extra response headers we will remove/override.
        let listener_be = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let be_port = listener_be.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                let (s, _) = listener_be.accept().await.unwrap();
                tokio::spawn(async move {
                    let svc =
                        hyper::service::service_fn(move |_req: Request<Incoming>| async move {
                            let resp = Response::builder()
                                .header("server", "secret-backend")
                                .header("x-custom", "old")
                                .body(Full::new(Bytes::from("ok")))
                                .unwrap();
                            Ok::<_, Infallible>(resp)
                        });
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(TokioIo::new(s), svc)
                        .await;
                });
            }
        });

        let mut r = route("cors", "api.example.org", "/", "api");
        r.spec.headers = Some(RouteHeaders {
            response_set: [
                ("x-custom".into(), "new".into()),
                ("x-frame-options".into(), "DENY".into()),
            ]
            .into_iter()
            .collect(),
            response_remove: vec!["server".into()],
        });
        r.spec.cors = Some(RouteCors {
            allow_origins: vec!["https://app.example.org".into()],
            allow_methods: vec!["GET".into(), "POST".into()],
            allow_headers: vec!["Authorization".into()],
            expose_headers: vec!["X-Custom".into()],
            allow_credentials: true,
            max_age_seconds: Some(300),
        });

        let (_routes_tx, routes) = watch::channel(vec![r]);
        let (_endpoints_tx, endpoints) =
            watch::channel(vec![service("api", be_port, vec![Ipv4Addr::LOCALHOST])]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = listener.local_addr().unwrap();
        tokio::spawn(serve(listener, routes, endpoints));

        // Preflight OPTIONS for allowed origin.
        let (st, hdrs, _) = send_req(
            proxy,
            Method::OPTIONS,
            "api.example.org",
            "/data",
            &[
                ("Origin", "https://app.example.org"),
                ("Access-Control-Request-Method", "POST"),
            ],
        )
        .await;
        assert_eq!(st, StatusCode::NO_CONTENT);
        assert_eq!(
            hdrs["access-control-allow-origin"],
            "https://app.example.org"
        );
        assert_eq!(hdrs["access-control-allow-methods"], "GET, POST");
        assert_eq!(hdrs["access-control-allow-headers"], "Authorization");
        assert_eq!(hdrs["access-control-allow-credentials"], "true");
        assert_eq!(hdrs["access-control-max-age"], "300");
        assert_eq!(hdrs["vary"], "Origin");
        assert_eq!(hdrs["x-frame-options"], "DENY");

        // Actual GET for allowed origin: removes `server`, overrides `x-custom`.
        let (st, hdrs, body) = send_req(
            proxy,
            Method::GET,
            "api.example.org",
            "/data",
            &[("Origin", "https://app.example.org")],
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(body, "ok");
        assert!(hdrs.get("server").is_none());
        assert_eq!(hdrs["x-custom"], "new");
        assert_eq!(hdrs["x-frame-options"], "DENY");
        assert_eq!(
            hdrs["access-control-allow-origin"],
            "https://app.example.org"
        );
        assert_eq!(hdrs["access-control-expose-headers"], "X-Custom");
        assert_eq!(hdrs["vary"], "Origin");

        // Disallowed origin receives no ACAO header.
        let (st, hdrs, _) = send_req(
            proxy,
            Method::GET,
            "api.example.org",
            "/data",
            &[("Origin", "https://evil.example")],
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert!(hdrs.get("access-control-allow-origin").is_none());
    }

    #[tokio::test]
    async fn rate_limiting_returns_429_with_retry_after_and_skips_acme_challenges() {
        use legion_api::route::{RateLimitKey, RouteRateLimit};
        let web = backend("web").await;
        let mut r = route("rl", "rl.example.org", "/", "web");
        r.spec.rate_limit = Some(RouteRateLimit {
            requests_per_second: 1,
            burst: Some(2),
            by: RateLimitKey::ClientIp,
        });
        r.challenges.insert("tok123".into(), "tok123.thumb".into());

        let (_routes_tx, routes) = watch::channel(vec![r]);
        let (_endpoints_tx, endpoints) =
            watch::channel(vec![service("web", web, vec![Ipv4Addr::LOCALHOST])]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = listener.local_addr().unwrap();
        tokio::spawn(serve(listener, routes, endpoints));

        let (st1, _, _) = send_req(proxy, Method::GET, "rl.example.org", "/", &[]).await;
        let (st2, _, _) = send_req(proxy, Method::GET, "rl.example.org", "/", &[]).await;
        let (st3, hdrs3, body3) = send_req(proxy, Method::GET, "rl.example.org", "/", &[]).await;
        assert_eq!(st1, StatusCode::OK);
        assert_eq!(st2, StatusCode::OK);
        assert_eq!(st3, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(hdrs3["retry-after"], "1");
        assert!(body3.contains("rate limit"), "{body3}");

        // ACME HTTP-01 challenge still succeeds despite rate limit.
        let (st_acme, _, body_acme) = send_req(
            proxy,
            Method::GET,
            "rl.example.org",
            "/.well-known/acme-challenge/tok123",
            &[],
        )
        .await;
        assert_eq!(st_acme, StatusCode::OK);
        assert_eq!(body_acme, "tok123.thumb");
    }

    #[tokio::test]
    async fn scale_to_zero_holds_request_wakes_and_forwards_transparently() {
        use std::sync::atomic::AtomicUsize;

        let probe = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);

        let cfg = ScaleToZeroEndpoint {
            wake_timeout_ms: 5_000,
            max_wake_queue: 16,
        };
        let mut svc_zero = service("api", port, Vec::new());
        svc_zero.scale_to_zero = Some(cfg);
        let mut svc_ready = service("api", port, vec![Ipv4Addr::LOCALHOST]);
        svc_ready.scale_to_zero = Some(cfg);

        let (_routes_tx, routes) =
            watch::channel(vec![route("api", "api.example.org", "/", "api")]);
        let (endpoints_tx, endpoints) = watch::channel(vec![svc_zero]);
        let metrics = Arc::new(IngressMetrics::new());
        let wakes = Arc::new(AtomicUsize::new(0));
        let wakes2 = wakes.clone();
        let eps_tx = endpoints_tx.clone();
        let wake = Arc::new(WakeCoordinator::new(Arc::new(move |ns, svc| {
            let wakes = wakes2.clone();
            let eps_tx = eps_tx.clone();
            let svc_ready = svc_ready.clone();
            Box::pin(async move {
                assert_eq!(ns, "shop");
                assert_eq!(svc, "api");
                wakes.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(80)).await;
                    eps_tx.send_replace(vec![svc_ready]);
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    let listener = TcpListener::bind(("127.0.0.1", port)).await.unwrap();
                    loop {
                        let (stream, _) = listener.accept().await.unwrap();
                        tokio::spawn(async move {
                            let svc = hyper::service::service_fn(|_| async move {
                                Ok::<_, Infallible>(Response::new(Full::new(Bytes::from("awake"))))
                            });
                            let _ = hyper::server::conn::http1::Builder::new()
                                .serve_connection(TokioIo::new(stream), svc)
                                .await;
                        });
                    }
                });
                Ok(true)
            })
        })));

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = listener.local_addr().unwrap();
        tokio::spawn(serve_with(
            listener,
            routes,
            endpoints,
            metrics.clone(),
            Some(wake),
        ));

        let (r1, r2) = tokio::join!(
            get(proxy, "api.example.org", "/hello"),
            get(proxy, "api.example.org", "/world"),
        );
        assert_eq!(r1, (StatusCode::OK, "awake".into()));
        assert_eq!(r2, (StatusCode::OK, "awake".into()));
        assert_eq!(wakes.load(Ordering::SeqCst), 1);

        let snap = metrics.snapshot();
        assert_eq!(snap.len(), 1);
        assert_eq!(snap[0].service, "api");
        assert!(
            snap[0].rps >= 2.0,
            "expected rps >= 2.0, got {}",
            snap[0].rps
        );
        assert_eq!(snap[0].in_flight, 0);
    }

    #[tokio::test]
    async fn scale_to_zero_queue_full_and_timeout_responses() {
        let cfg = ScaleToZeroEndpoint {
            wake_timeout_ms: 500,
            max_wake_queue: 1,
        };
        let mut svc_zero = service("api", 8080, Vec::new());
        svc_zero.scale_to_zero = Some(cfg);

        let (_routes_tx, routes) =
            watch::channel(vec![route("api", "api.example.org", "/", "api")]);
        let (_endpoints_tx, endpoints) = watch::channel(vec![svc_zero]);
        let metrics = Arc::new(IngressMetrics::new());
        let wake = Arc::new(WakeCoordinator::new(Arc::new(|_, _| {
            Box::pin(async { Ok(true) })
        })));

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = listener.local_addr().unwrap();
        tokio::spawn(serve_with(listener, routes, endpoints, metrics, Some(wake)));

        let req1 = tokio::spawn(send_req(proxy, Method::GET, "api.example.org", "/", &[]));
        tokio::time::sleep(Duration::from_millis(80)).await;
        let (st2, hdrs2, _) = send_req(proxy, Method::GET, "api.example.org", "/", &[]).await;
        assert_eq!(st2, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(hdrs2["retry-after"], "1");

        let (st1, _, _) = req1.await.unwrap();
        assert_eq!(st1, StatusCode::GATEWAY_TIMEOUT);
    }
}
