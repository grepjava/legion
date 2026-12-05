//! `Route`: HTTP requests for a host and path, sent to one or more services'
//! ready tasks by every node's ingress proxy (DESIGN.md §5.8).

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::admit::{Invalid, Spec, check_name};

/// How the ingress proxy speaks to the backend service's tasks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BackendProtocol {
    /// HTTP/1.1 over persistent keep-alive connections, with HTTP/1.1 Upgrade
    /// pass-through (and RFC 8441 HTTP/2 WebSocket translation).
    #[default]
    Http1,
    /// HTTP/2 cleartext (prior knowledge), preserving trailing headers for
    /// gRPC backends and supporting RFC 8441 Extended CONNECT.
    #[serde(alias = "grpc")]
    H2c,
}

fn is_default_protocol(p: &BackendProtocol) -> bool {
    *p == BackendProtocol::Http1
}

/// Minimum agent protocol version required to understand protocol-6 Route
/// traffic-control fields (`backends`, `matches`, `stripPrefix`, `rewritePath`,
/// `headers`, `cors`, `rateLimit`).
pub const ROUTE_CONTROLS_PROTOCOL: u32 = 6;

/// Maximum retries a Route may ask the ingress proxy to attempt on other tasks.
pub const MAX_RETRIES: u32 = 5;

/// Maximum weighted backends on a single Route.
pub const MAX_BACKENDS: usize = 16;

/// Maximum relative weight for a single backend.
pub const MAX_WEIGHT: u32 = 10_000;

/// Maximum targeted canary match rules on a single Route.
pub const MAX_MATCHES: usize = 32;

/// Maximum custom response header entries or CORS list items on a single Route.
pub const MAX_HEADERS: usize = 32;

/// Maximum sustained rate-limit requests per second or burst size.
pub const MAX_RATE_LIMIT_RPS: u32 = 1_000_000;

/// Maximum CORS preflight cache duration in seconds (24 hours).
pub const MAX_CORS_MAX_AGE: u32 = 86_400;

/// Maximum DNS-01 propagation wait timeout, in seconds.
pub const MAX_DNS_PROPAGATION_SECONDS: u64 = 300;

/// Default DNS-01 propagation wait timeout, in seconds.
pub const DEFAULT_DNS_PROPAGATION_SECONDS: u64 = 60;

/// Default Cloudflare API v4 base URL.
pub const CLOUDFLARE_API_BASE: &str = "https://api.cloudflare.com/client/v4";

/// Default TSIG algorithm for RFC 2136 DNS updates.
pub const DEFAULT_TSIG_ALGORITHM: &str = "hmac-sha256";

/// Default weight when omitted on a [`RouteBackend`].
pub const DEFAULT_WEIGHT: u32 = 1;

fn default_weight() -> u32 {
    DEFAULT_WEIGHT
}

/// A weighted backend Service on a [`RouteSpec`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RouteBackend {
    /// A Service of the route's namespace.
    pub service: String,
    /// The service's port, needed when it has more than one TCP port.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    /// Relative traffic weight (`0..=10000`, default `1`). `0` keeps a
    /// standby/canary backend out of weighted traffic while leaving it ready
    /// for promotion or header/cookie-matched testing.
    #[serde(default = "default_weight")]
    pub weight: u32,
}

/// A targeted canary routing rule evaluated in order before weighted backends.
/// All specified `headers` and `cookies` must match (AND semantics).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RouteMatch {
    /// Request headers that must match (case-insensitive name, exact value).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    /// Request cookies (`Cookie` header `name=value` pairs) that must match.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub cookies: BTreeMap<String, String>,
    /// Target Service of the route's namespace when this rule matches.
    pub service: String,
    /// Optional target port on `service`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
}

/// Custom response header edits applied by the ingress proxy.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RouteHeaders {
    /// Response headers to set (replacing any backend header with the same name).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub response_set: BTreeMap<String, String>,
    /// Response headers to remove from backend responses.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub response_remove: Vec<String>,
}

/// Cross-Origin Resource Sharing (CORS) policy enforced by the ingress proxy.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RouteCors {
    /// Allowed `Origin` values (e.g. `https://app.example.org`, or `*`).
    pub allow_origins: Vec<String>,
    /// Allowed HTTP methods for CORS preflight (`OPTIONS`). Defaults to
    /// `GET, POST, PUT, PATCH, DELETE, HEAD, OPTIONS` when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allow_methods: Vec<String>,
    /// Allowed request headers for CORS preflight (`Access-Control-Allow-Headers`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allow_headers: Vec<String>,
    /// Response headers exposed to browser scripts (`Access-Control-Expose-Headers`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub expose_headers: Vec<String>,
    /// Whether to send `Access-Control-Allow-Credentials: true`. Cannot be set
    /// when `allowOrigins` includes `*`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_credentials: bool,
    /// Preflight cache duration in seconds (`Access-Control-Max-Age`, max 86400).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_age_seconds: Option<u32>,
}

/// How rate-limit token buckets are keyed on each ingress proxy node.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RateLimitKey {
    /// One token bucket per direct client IP address.
    #[default]
    ClientIp,
    /// One shared token bucket for the whole route on each ingress node.
    Route,
}

fn is_default_rate_limit_key(k: &RateLimitKey) -> bool {
    *k == RateLimitKey::ClientIp
}

/// Token-bucket rate limit enforced per ingress proxy node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RouteRateLimit {
    /// Sustained requests per second allowed (`1..=1_000_000`).
    pub requests_per_second: u32,
    /// Maximum burst size (`1..=1_000_000`; defaults to `requestsPerSecond`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub burst: Option<u32>,
    /// Keying strategy (`clientIp` default, or `route`).
    #[serde(default, skip_serializing_if = "is_default_rate_limit_key")]
    pub by: RateLimitKey,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RouteSpec {
    /// The request's host, without a port, in lower case; `*.example.org`
    /// matches any one label in front of `example.org`.
    pub host: String,
    /// The path prefix, whole segments: `/shop` matches `/shop` and
    /// `/shop/cart` but not `/shopping`.
    #[serde(default = "root")]
    pub path: String,
    /// A single backend Service of the route's namespace (mutually exclusive
    /// with `backends`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub service: String,
    /// The service's port, needed when it has more than one TCP port (only
    /// valid with single `service`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    /// Weighted multi-service backends for canary / blue-green traffic
    /// splitting (mutually exclusive with `service`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub backends: Vec<RouteBackend>,
    /// Ordered header/cookie match rules evaluated before weighted backends.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub matches: Vec<RouteMatch>,
    /// Strip the matched `path` prefix before forwarding to the backend
    /// (mutually exclusive with `rewritePath`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub strip_prefix: bool,
    /// Replace the matched `path` prefix with this path before forwarding
    /// (mutually exclusive with `stripPrefix`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rewrite_path: Option<String>,
    /// Custom response headers added, replaced, or removed on responses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headers: Option<RouteHeaders>,
    /// Cross-Origin Resource Sharing policy enforced by the ingress proxy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cors: Option<RouteCors>,
    /// Per-node token-bucket rate limit (`429 Too Many Requests` + `Retry-After`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limit: Option<RouteRateLimit>,
    /// How the proxy talks to the backend tasks (`http1` by default, or
    /// `h2c` / `grpc` for HTTP/2 cleartext and gRPC backends).
    #[serde(default, skip_serializing_if = "is_default_protocol")]
    pub protocol: BackendProtocol,
    /// Maximum retries on other ready tasks when a backend refuses or resets
    /// the connection before sending response headers. Unset: 1 retry for
    /// safe methods (`GET`, `HEAD`, `OPTIONS`) with no body. `0` disables
    /// retries; `1..=5` retries idempotent methods (`GET`, `HEAD`, `OPTIONS`,
    /// `PUT`, `DELETE`, with bodies up to 64 KiB).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retries: Option<u32>,
    /// HTTPS for the host, with the certificate in a Secret.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls: Option<RouteTls>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RouteTls {
    /// A Secret of the route's namespace holding, in PEM, the certificate
    /// chain for the host and its private key. Every node may read it.
    pub secret: String,
    /// Have the leader keep the Secret holding a certificate from an ACME
    /// authority, validated over HTTP-01 (default) or DNS-01 (`dns`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acme: Option<RouteAcme>,
}

/// Let's Encrypt's directory.
pub const LETS_ENCRYPT: &str = "https://acme-v02.api.letsencrypt.org/directory";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RouteAcme {
    /// The authority's directory, Let's Encrypt's if not given.
    #[serde(default = "lets_encrypt")]
    pub directory: String,
    /// Where the authority may write about the account, such as expiry
    /// warnings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    /// Answer DNS-01 challenges instead of HTTP-01 (required for `*.`
    /// wildcard hosts, and usable for routes not reachable on port 80).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dns: Option<RouteAcmeDns>,
}

/// DNS-01 challenge solver configuration (exactly one provider must be set).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RouteAcmeDns {
    /// Cloudflare DNS API (`Zone:DNS:Edit` API token in a Secret).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloudflare: Option<AcmeDnsCloudflare>,
    /// Dynamic DNS updates over RFC 2136 with TSIG authentication.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rfc2136: Option<AcmeDnsRfc2136>,
    /// Generic HTTP(S) webhook solver (`present` / `cleanup` JSON POST).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webhook: Option<AcmeDnsWebhook>,
    /// Maximum seconds to wait for `_acme-challenge` TXT propagation before
    /// notifying the ACME authority (default 60, max 300; `0` skips polling).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub propagation_timeout_seconds: Option<u64>,
    /// Optional DNS server (`host` or `host:port`) queried for TXT propagation
    /// checks instead of the default resolver.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub propagation_nameserver: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AcmeDnsCloudflare {
    /// Secret in the route's namespace holding the Cloudflare API token.
    pub api_token_secret: String,
    /// Optional Cloudflare Zone ID; discovered automatically when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zone_id: Option<String>,
    /// Optional API base URL (defaults to Cloudflare's public v4 API).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_base: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AcmeDnsRfc2136 {
    /// Authoritative DNS server (`host` or `host:port`; port defaults to 53).
    pub server: String,
    /// Zone name to update (e.g. `example.org`).
    pub zone: String,
    /// TSIG key name (e.g. `legion-acme.`).
    pub tsig_key_name: String,
    /// TSIG HMAC algorithm (`hmac-sha256`, `hmac-sha384`, or `hmac-sha512`).
    #[serde(default = "default_tsig_algorithm")]
    pub tsig_algorithm: String,
    /// Secret in the route's namespace holding the base64-encoded TSIG key.
    pub tsig_secret: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AcmeDnsWebhook {
    /// HTTPS URL (or loopback HTTP in tests) receiving `present` / `cleanup`
    /// JSON POST requests.
    pub endpoint: String,
    /// Optional Secret in the route's namespace holding the bearer token or
    /// header credential sent to `endpoint`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_secret: Option<String>,
    /// Header name carrying `auth_secret` (defaults to `Authorization`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_header: Option<String>,
    /// Optional prefix prepended to `auth_secret` (defaults to `Bearer ` when
    /// `auth_header` is unset).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_prefix: Option<String>,
}

fn default_tsig_algorithm() -> String {
    DEFAULT_TSIG_ALGORITHM.into()
}

fn lets_encrypt() -> String {
    LETS_ENCRYPT.into()
}

/// What a route's status says of its ACME certificate.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RouteStatus {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acme: Option<AcmeStatus>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcmeStatus {
    /// HTTP-01 challenges being validated, token to key authorization,
    /// which the ingress proxies answer.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub challenges: BTreeMap<String, String>,
    /// When the certificate in the Secret expires (RFC 3339).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_after: Option<String>,
    /// Why the last attempt failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Attempts failed in a row.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub failures: u32,
    /// When the next attempt is, after a failure (RFC 3339).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_at: Option<String>,
    /// The generation of the route this status is for: a route changed
    /// since its last failure is tried again without waiting.
    #[serde(default, skip_serializing_if = "is_zero_generation")]
    pub generation: u64,
}

fn is_zero_generation(n: &u64) -> bool {
    *n == 0
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

fn root() -> String {
    "/".into()
}

fn normalise_path(field: &str, raw: &str) -> Result<String, Invalid> {
    if !raw.starts_with('/')
        || raw.contains(['?', '#'])
        || !raw.bytes().all(|b| b.is_ascii_graphic())
    {
        return Err(Invalid::new(
            field,
            "a path starting with /, of printable ASCII without spaces, ? or #",
        ));
    }
    let trimmed = raw.trim_end_matches('/');
    Ok(if trimmed.is_empty() { "/" } else { trimmed }.to_owned())
}

fn is_token_byte(b: u8) -> bool {
    matches!(
        b,
        b'0'..=b'9'
            | b'A'..=b'Z'
            | b'a'..=b'z'
            | b'!'
            | b'#'
            | b'$'
            | b'%'
            | b'&'
            | b'\''
            | b'*'
            | b'+'
            | b'-'
            | b'.'
            | b'^'
            | b'_'
            | b'`'
            | b'|'
            | b'~'
    )
}

fn is_forbidden_response_header(lower: &str) -> bool {
    matches!(
        lower,
        "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "proxy-connection"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
            | "content-length"
            | "host"
    )
}

fn check_header_name(field: &str, name: &str, forbid_framing: bool) -> Result<String, Invalid> {
    if name.is_empty() || name.len() > 128 || !name.bytes().all(is_token_byte) {
        return Err(Invalid::new(
            field,
            format!("{name:?} is not a valid HTTP header name"),
        ));
    }
    let lower = name.to_ascii_lowercase();
    if forbid_framing && is_forbidden_response_header(&lower) {
        return Err(Invalid::new(
            field,
            format!("header {lower:?} cannot be modified by a Route"),
        ));
    }
    Ok(lower)
}

fn check_header_value(field: &str, value: &str) -> Result<(), Invalid> {
    if value.len() > 4096
        || !value
            .bytes()
            .all(|b| b == b'\t' || (0x20..=0x7e).contains(&b))
    {
        return Err(Invalid::new(
            field,
            "header value must be printable ASCII (up to 4096 bytes) without newlines",
        ));
    }
    Ok(())
}

fn check_cookie_name(field: &str, name: &str) -> Result<(), Invalid> {
    if name.is_empty() || name.len() > 128 || !name.bytes().all(is_token_byte) {
        return Err(Invalid::new(
            field,
            format!("{name:?} is not a valid cookie name"),
        ));
    }
    Ok(())
}

fn check_cookie_value(field: &str, value: &str) -> Result<(), Invalid> {
    if value.len() > 1024
        || value
            .bytes()
            .any(|b| b == b';' || b == b'\r' || b == b'\n' || !(0x20..=0x7e).contains(&b))
    {
        return Err(Invalid::new(
            field,
            "cookie value must be printable ASCII without `;` or newlines",
        ));
    }
    Ok(())
}

fn check_cors_origin(field: &str, origin: &str) -> Result<(), Invalid> {
    if origin == "*" {
        return Ok(());
    }
    let rest = origin
        .strip_prefix("https://")
        .or_else(|| origin.strip_prefix("http://"))
        .ok_or_else(|| {
            Invalid::new(
                field,
                format!("{origin:?} must be `*` or an http:// or https:// origin"),
            )
        })?;
    if rest.is_empty()
        || rest.contains(['/', '?', '#', ' ', '\t', '\r', '\n'])
        || !rest.bytes().all(|b| b.is_ascii_graphic())
    {
        return Err(Invalid::new(
            field,
            format!("{origin:?} must be an origin without path, query, or whitespace"),
        ));
    }
    Ok(())
}

impl Spec for RouteSpec {
    fn admit(&mut self) -> Result<(), Invalid> {
        let name = self.host.strip_prefix("*.").unwrap_or(&self.host);
        let labels: Vec<&str> = name.split('.').collect();
        if self.host.len() > 253 || labels.iter().any(|l| crate::validate_name(l).is_err()) {
            return Err(Invalid::new(
                "host",
                format!(
                    "{:?} is not a host name: lower-case labels of letters, digits and hyphens, \
                     optionally after `*.`",
                    self.host
                ),
            ));
        }
        // A request's path is printable ASCII, other bytes percent-encoded:
        // a route with anything else would match nothing.
        // `/shop/` is `/shop`, and `//` is `/`.
        self.path = normalise_path("path", &self.path)?;

        if !self.backends.is_empty() {
            if !self.service.is_empty() {
                return Err(Invalid::new(
                    "backends",
                    "set either `service` or `backends`, not both",
                ));
            }
            if self.port.is_some() {
                return Err(Invalid::new(
                    "port",
                    "set `port` on each entry in `backends`, not at top level",
                ));
            }
            if self.backends.len() > MAX_BACKENDS {
                return Err(Invalid::new(
                    "backends",
                    format!("at most {MAX_BACKENDS} backends"),
                ));
            }
            let mut seen = BTreeSet::new();
            let mut total_weight = 0u64;
            for (i, b) in self.backends.iter().enumerate() {
                check_name(&format!("backends[{i}].service"), &b.service)?;
                if b.port == Some(0) {
                    return Err(Invalid::new(
                        format!("backends[{i}].port"),
                        "a port above 0",
                    ));
                }
                if b.weight > MAX_WEIGHT {
                    return Err(Invalid::new(
                        format!("backends[{i}].weight"),
                        format!("at most {MAX_WEIGHT}"),
                    ));
                }
                if !seen.insert((b.service.as_str(), b.port)) {
                    return Err(Invalid::new(
                        format!("backends[{i}]"),
                        format!("duplicate backend {:?}", b.service),
                    ));
                }
                total_weight += u64::from(b.weight);
            }
            if total_weight == 0 {
                return Err(Invalid::new(
                    "backends",
                    "at least one backend must have weight above 0",
                ));
            }
        } else {
            if self.service.is_empty() {
                return Err(Invalid::new(
                    "service",
                    "set either `service` or `backends`",
                ));
            }
            check_name("service", &self.service)?;
            if self.port == Some(0) {
                return Err(Invalid::new("port", "a port above 0"));
            }
        }

        if self.matches.len() > MAX_MATCHES {
            return Err(Invalid::new(
                "matches",
                format!("at most {MAX_MATCHES} match rules"),
            ));
        }
        for (i, m) in self.matches.iter_mut().enumerate() {
            if m.headers.is_empty() && m.cookies.is_empty() {
                return Err(Invalid::new(
                    format!("matches[{i}]"),
                    "set at least one header or cookie match",
                ));
            }
            check_name(&format!("matches[{i}].service"), &m.service)?;
            if m.port == Some(0) {
                return Err(Invalid::new(format!("matches[{i}].port"), "a port above 0"));
            }
            if m.headers.len() > MAX_HEADERS {
                return Err(Invalid::new(
                    format!("matches[{i}].headers"),
                    format!("at most {MAX_HEADERS} headers"),
                ));
            }
            let mut norm_headers = BTreeMap::new();
            for (k, v) in std::mem::take(&mut m.headers) {
                let lower = check_header_name(&format!("matches[{i}].headers"), &k, false)?;
                check_header_value(&format!("matches[{i}].headers.{lower}"), &v)?;
                if norm_headers.insert(lower.clone(), v).is_some() {
                    return Err(Invalid::new(
                        format!("matches[{i}].headers"),
                        format!("duplicate header match {lower:?}"),
                    ));
                }
            }
            m.headers = norm_headers;

            if m.cookies.len() > MAX_HEADERS {
                return Err(Invalid::new(
                    format!("matches[{i}].cookies"),
                    format!("at most {MAX_HEADERS} cookies"),
                ));
            }
            for (k, v) in &m.cookies {
                check_cookie_name(&format!("matches[{i}].cookies"), k)?;
                check_cookie_value(&format!("matches[{i}].cookies.{k}"), v)?;
            }
        }

        if self.strip_prefix && self.rewrite_path.is_some() {
            return Err(Invalid::new(
                "rewritePath",
                "set either `stripPrefix` or `rewritePath`, not both",
            ));
        }
        if let Some(rw) = &mut self.rewrite_path {
            *rw = normalise_path("rewritePath", rw)?;
        }

        if let Some(h) = &mut self.headers {
            if h.response_set.len() > MAX_HEADERS {
                return Err(Invalid::new(
                    "headers.responseSet",
                    format!("at most {MAX_HEADERS} headers"),
                ));
            }
            if h.response_remove.len() > MAX_HEADERS {
                return Err(Invalid::new(
                    "headers.responseRemove",
                    format!("at most {MAX_HEADERS} headers"),
                ));
            }
            let mut norm_set = BTreeMap::new();
            for (k, v) in std::mem::take(&mut h.response_set) {
                let lower = check_header_name("headers.responseSet", &k, true)?;
                check_header_value(&format!("headers.responseSet.{lower}"), &v)?;
                if norm_set.insert(lower.clone(), v).is_some() {
                    return Err(Invalid::new(
                        "headers.responseSet",
                        format!("duplicate response header {lower:?}"),
                    ));
                }
            }
            h.response_set = norm_set;

            let mut norm_remove = Vec::with_capacity(h.response_remove.len());
            let mut seen_remove = BTreeSet::new();
            for k in std::mem::take(&mut h.response_remove) {
                let lower = check_header_name("headers.responseRemove", &k, true)?;
                if seen_remove.insert(lower.clone()) {
                    norm_remove.push(lower);
                }
            }
            h.response_remove = norm_remove;
            if h.response_set.is_empty() && h.response_remove.is_empty() {
                self.headers = None;
            }
        }

        if let Some(c) = &mut self.cors {
            if c.allow_origins.is_empty() {
                return Err(Invalid::new(
                    "cors.allowOrigins",
                    "at least one allowed origin",
                ));
            }
            if c.allow_origins.len() > MAX_HEADERS {
                return Err(Invalid::new(
                    "cors.allowOrigins",
                    format!("at most {MAX_HEADERS} origins"),
                ));
            }
            for o in &c.allow_origins {
                check_cors_origin("cors.allowOrigins", o)?;
            }
            if c.allow_credentials && c.allow_origins.iter().any(|o| o == "*") {
                return Err(Invalid::new(
                    "cors.allowCredentials",
                    "cannot be true when `cors.allowOrigins` contains `*`",
                ));
            }
            if c.allow_methods.len() > MAX_HEADERS {
                return Err(Invalid::new(
                    "cors.allowMethods",
                    format!("at most {MAX_HEADERS} methods"),
                ));
            }
            for m in &mut c.allow_methods {
                *m = m.to_ascii_uppercase();
                if m.is_empty()
                    || m.len() > 24
                    || !m.bytes().all(|b| b.is_ascii_uppercase() || b == b'-')
                {
                    return Err(Invalid::new(
                        "cors.allowMethods",
                        format!("{m:?} is not a valid HTTP method"),
                    ));
                }
            }
            if c.allow_headers.len() > MAX_HEADERS {
                return Err(Invalid::new(
                    "cors.allowHeaders",
                    format!("at most {MAX_HEADERS} headers"),
                ));
            }
            for h in &c.allow_headers {
                if h != "*" {
                    check_header_name("cors.allowHeaders", h, false)?;
                }
            }
            if c.expose_headers.len() > MAX_HEADERS {
                return Err(Invalid::new(
                    "cors.exposeHeaders",
                    format!("at most {MAX_HEADERS} headers"),
                ));
            }
            for h in &c.expose_headers {
                if h != "*" {
                    check_header_name("cors.exposeHeaders", h, false)?;
                }
            }
            if let Some(age) = c.max_age_seconds
                && age > MAX_CORS_MAX_AGE
            {
                return Err(Invalid::new(
                    "cors.maxAgeSeconds",
                    format!("at most {MAX_CORS_MAX_AGE} seconds"),
                ));
            }
        }

        if let Some(rl) = &self.rate_limit {
            if rl.requests_per_second == 0 || rl.requests_per_second > MAX_RATE_LIMIT_RPS {
                return Err(Invalid::new(
                    "rateLimit.requestsPerSecond",
                    format!("between 1 and {MAX_RATE_LIMIT_RPS}"),
                ));
            }
            if let Some(burst) = rl.burst
                && (burst == 0 || burst > MAX_RATE_LIMIT_RPS)
            {
                return Err(Invalid::new(
                    "rateLimit.burst",
                    format!("between 1 and {MAX_RATE_LIMIT_RPS}"),
                ));
            }
        }

        if let Some(retries) = self.retries
            && retries > MAX_RETRIES
        {
            return Err(Invalid::new(
                "retries",
                format!("at most {MAX_RETRIES} retries"),
            ));
        }
        if let Some(tls) = &mut self.tls {
            check_name("tls.secret", &tls.secret)?;
            if let Some(acme) = &mut tls.acme {
                if self.host.starts_with("*.") && acme.dns.is_none() {
                    return Err(Invalid::new(
                        "tls.acme",
                        "a `*.` host needs a DNS-01 challenge (`tls.acme.dns`), or give the \
                         certificate in the Secret",
                    ));
                }
                if !directory_allowed(&acme.directory) {
                    return Err(Invalid::new(
                        "tls.acme.directory",
                        "an https:// URL (http:// only to this host's loopback)",
                    ));
                }
                if let Some(email) = &acme.email
                    && (email
                        .split_once('@')
                        .is_none_or(|(u, d)| u.is_empty() || d.is_empty())
                        || email.contains([' ', ',', '<', '>']))
                {
                    return Err(Invalid::new("tls.acme.email", "an email address"));
                }
                if let Some(dns) = &mut acme.dns {
                    admit_dns(dns)?;
                }
            }
        }
        Ok(())
    }
}

fn admit_dns(dns: &mut RouteAcmeDns) -> Result<(), Invalid> {
    let providers = usize::from(dns.cloudflare.is_some())
        + usize::from(dns.rfc2136.is_some())
        + usize::from(dns.webhook.is_some());
    if providers != 1 {
        return Err(Invalid::new(
            "tls.acme.dns",
            "set exactly one DNS-01 provider: `cloudflare`, `rfc2136`, or `webhook`",
        ));
    }
    if let Some(secs) = dns.propagation_timeout_seconds
        && secs > MAX_DNS_PROPAGATION_SECONDS
    {
        return Err(Invalid::new(
            "tls.acme.dns.propagationTimeoutSeconds",
            format!("at most {MAX_DNS_PROPAGATION_SECONDS} seconds"),
        ));
    }
    if let Some(ns) = &dns.propagation_nameserver {
        check_host_port("tls.acme.dns.propagationNameserver", ns)?;
    }
    if let Some(cf) = &dns.cloudflare {
        check_name(
            "tls.acme.dns.cloudflare.apiTokenSecret",
            &cf.api_token_secret,
        )?;
        if let Some(zone_id) = &cf.zone_id
            && (zone_id.is_empty()
                || zone_id.len() > 64
                || !zone_id.bytes().all(|b| b.is_ascii_alphanumeric()))
        {
            return Err(Invalid::new(
                "tls.acme.dns.cloudflare.zoneId",
                "an alphanumeric Cloudflare zone ID",
            ));
        }
        if let Some(base) = &cf.api_base
            && !directory_allowed(base)
        {
            return Err(Invalid::new(
                "tls.acme.dns.cloudflare.apiBase",
                "an https:// URL (http:// only to this host's loopback)",
            ));
        }
    }
    if let Some(r) = &mut dns.rfc2136 {
        check_host_port("tls.acme.dns.rfc2136.server", &r.server)?;
        check_dns_name("tls.acme.dns.rfc2136.zone", &r.zone)?;
        check_dns_name("tls.acme.dns.rfc2136.tsigKeyName", &r.tsig_key_name)?;
        r.tsig_algorithm = r.tsig_algorithm.to_ascii_lowercase();
        if !matches!(
            r.tsig_algorithm.as_str(),
            "hmac-sha256" | "hmac-sha384" | "hmac-sha512"
        ) {
            return Err(Invalid::new(
                "tls.acme.dns.rfc2136.tsigAlgorithm",
                "one of `hmac-sha256`, `hmac-sha384`, or `hmac-sha512`",
            ));
        }
        check_name("tls.acme.dns.rfc2136.tsigSecret", &r.tsig_secret)?;
    }
    if let Some(w) = &dns.webhook {
        if !directory_allowed(&w.endpoint) {
            return Err(Invalid::new(
                "tls.acme.dns.webhook.endpoint",
                "an https:// URL (http:// only to this host's loopback)",
            ));
        }
        if let Some(secret) = &w.auth_secret {
            check_name("tls.acme.dns.webhook.authSecret", secret)?;
        }
        if let Some(header) = &w.auth_header
            && (header.is_empty()
                || !header
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
        {
            return Err(Invalid::new(
                "tls.acme.dns.webhook.authHeader",
                "a valid HTTP header name",
            ));
        }
        if let Some(prefix) = &w.auth_prefix
            && prefix.bytes().any(|b| b == b'\r' || b == b'\n')
        {
            return Err(Invalid::new(
                "tls.acme.dns.webhook.authPrefix",
                "must not contain newlines",
            ));
        }
    }
    Ok(())
}

fn check_dns_name(field: &str, raw: &str) -> Result<(), Invalid> {
    let trimmed = raw.strip_suffix('.').unwrap_or(raw);
    if trimmed.is_empty() || trimmed.len() > 253 {
        return Err(Invalid::new(field, "a non-empty DNS name"));
    }
    for label in trimmed.split('.') {
        if label.is_empty()
            || label.len() > 63
            || !label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(Invalid::new(
                field,
                format!("{raw:?} is not a valid DNS name"),
            ));
        }
    }
    Ok(())
}

fn check_host_port(field: &str, raw: &str) -> Result<(), Invalid> {
    if raw.is_empty() || raw.bytes().any(|b| !b.is_ascii_graphic()) {
        return Err(Invalid::new(field, "a host or host:port"));
    }
    if let Some(rest) = raw.strip_prefix('[') {
        let Some((ip, tail)) = rest.split_once(']') else {
            return Err(Invalid::new(field, "unclosed IPv6 bracket"));
        };
        if ip.parse::<std::net::Ipv6Addr>().is_err() {
            return Err(Invalid::new(field, "an IPv6 address inside brackets"));
        }
        if !tail.is_empty() {
            let port = tail
                .strip_prefix(':')
                .and_then(|p| p.parse::<u16>().ok())
                .filter(|&p| p > 0);
            if port.is_none() {
                return Err(Invalid::new(field, "a port between 1 and 65535"));
            }
        }
        return Ok(());
    }
    // Bare IPv6 without port.
    if raw.parse::<std::net::Ipv6Addr>().is_ok() {
        return Ok(());
    }
    let host = match raw.rsplit_once(':') {
        Some((h, port)) => {
            if port.parse::<u16>().ok().filter(|&p| p > 0).is_none() {
                return Err(Invalid::new(field, "a port between 1 and 65535"));
            }
            h
        }
        None => raw,
    };
    if host.is_empty() {
        return Err(Invalid::new(field, "a host or host:port"));
    }
    if host.parse::<std::net::Ipv4Addr>().is_ok() {
        return Ok(());
    }
    check_dns_name(field, host)
}

/// An ACME directory (or DNS-01 HTTPS API) is fetched over HTTPS; plain HTTP
/// only from the manager's own loopback, which managers reach only when testing.
pub fn directory_allowed(url: &str) -> bool {
    if url
        .strip_prefix("https://")
        .is_some_and(|rest| !rest.is_empty())
    {
        return true;
    }
    let Some(rest) = url.strip_prefix("http://") else {
        return false;
    };
    let authority = rest.split('/').next().unwrap_or_default();
    let host = match authority.rsplit_once(':') {
        Some((h, port)) if !port.is_empty() && port.bytes().all(|c| c.is_ascii_digit()) => h,
        _ => authority,
    };
    matches!(host, "127.0.0.1" | "[::1]" | "localhost")
}

/// Whether routes for hosts `a` and `b` may take the same requests: the
/// same host, or a `*.` host and one it covers. A host, and a `*.` host
/// with those under it, belong to the routes of one namespace.
pub fn hosts_overlap(a: &str, b: &str) -> bool {
    let covers = |wild: &str, host: &str| {
        wild.strip_prefix("*.")
            .is_some_and(|domain| host.split_once('.').is_some_and(|(_, rest)| rest == domain))
    };
    a == b || covers(a, b) || covers(b, a)
}

/// The hosts that routes of more than one namespace claim, of routes given
/// as (namespace, host). Admission refuses such a route, but routes from
/// before it may be left; no namespace's route is served for them.
pub fn contested<'a>(routes: impl IntoIterator<Item = (&'a str, &'a str)>) -> BTreeSet<String> {
    let mut by_host: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for (namespace, host) in routes {
        by_host.entry(host).or_default().insert(namespace);
    }
    let mut contested = BTreeSet::new();
    for (host, namespaces) in &by_host {
        if namespaces.len() > 1 {
            contested.insert(host.to_string());
        }
        let Some((_, domain)) = host.split_once('.').filter(|_| !host.starts_with("*.")) else {
            continue;
        };
        let wild = format!("*.{domain}");
        if let Some(others) = by_host.get(wild.as_str())
            && namespaces.union(others).nth(1).is_some()
        {
            contested.insert(host.to_string());
            contested.insert(wild);
        }
    }
    contested
}

impl RouteSpec {
    /// Whether the route takes a request for `host` (lower case, without a
    /// port) and `path`, and how well: longer matches win, an exact host
    /// over a wildcard.
    pub fn matches(&self, host: &str, path: &str) -> Option<(bool, usize)> {
        let exact = match self.host.strip_prefix("*.") {
            Some(domain) => {
                let (first, rest) = host.split_once('.')?;
                if first.is_empty() || rest != domain {
                    return None;
                }
                false
            }
            None if self.host == host => true,
            None => return None,
        };
        let prefix = self.path.as_str();
        let under = prefix == "/"
            || path == prefix
            || path
                .strip_prefix(prefix)
                .is_some_and(|rest| rest.starts_with('/') || rest.starts_with('?'));
        under.then_some((exact, prefix.len()))
    }

    /// Returns the effective weighted backend list, expanding the single-service
    /// shorthand (`service` + `port`) into a single weight-1 entry.
    pub fn effective_backends(&self) -> Vec<RouteBackend> {
        if !self.backends.is_empty() {
            self.backends.clone()
        } else if !self.service.is_empty() {
            vec![RouteBackend {
                service: self.service.clone(),
                port: self.port,
                weight: DEFAULT_WEIGHT,
            }]
        } else {
            Vec::new()
        }
    }

    /// All Service names referenced by this route (single `service`, weighted
    /// `backends`, and canary `matches`).
    pub fn referenced_services(&self) -> BTreeSet<&str> {
        let mut out = BTreeSet::new();
        if !self.service.is_empty() {
            out.insert(self.service.as_str());
        }
        for b in &self.backends {
            if !b.service.is_empty() {
                out.insert(b.service.as_str());
            }
        }
        for m in &self.matches {
            if !m.service.is_empty() {
                out.insert(m.service.as_str());
            }
        }
        out
    }

    /// Whether this route uses protocol-6 traffic-control fields that agents
    /// speaking protocol `< 6` cannot decode (`deny_unknown_fields`).
    pub fn uses_v6_features(&self) -> bool {
        !self.backends.is_empty()
            || !self.matches.is_empty()
            || self.strip_prefix
            || self.rewrite_path.is_some()
            || self.headers.is_some()
            || self.cors.is_some()
            || self.rate_limit.is_some()
    }

    /// Rewrites a request's `path_and_query` according to `stripPrefix` or
    /// `rewritePath`, preserving any `?query` string.
    pub fn rewrite_request_path<'a>(&self, path_and_query: &'a str) -> Cow<'a, str> {
        if !self.strip_prefix && self.rewrite_path.is_none() {
            return Cow::Borrowed(path_and_query);
        }
        let (req_path, query) = match path_and_query.split_once('?') {
            Some((p, q)) => (p, Some(q)),
            None => (path_and_query, None),
        };
        let new_path: Cow<'_, str> = if self.strip_prefix {
            if self.path == "/" {
                return Cow::Borrowed(path_and_query);
            }
            let suffix = req_path.strip_prefix(&self.path).unwrap_or(req_path);
            if suffix.is_empty() {
                Cow::Borrowed("/")
            } else {
                Cow::Borrowed(suffix)
            }
        } else if let Some(target) = &self.rewrite_path {
            if self.path == "/" {
                if target == "/" {
                    return Cow::Borrowed(path_and_query);
                } else if req_path == "/" {
                    Cow::Borrowed(target.as_str())
                } else {
                    Cow::Owned(format!("{target}{req_path}"))
                }
            } else {
                let suffix = req_path.strip_prefix(&self.path).unwrap_or(req_path);
                if target == "/" {
                    if suffix.is_empty() {
                        Cow::Borrowed("/")
                    } else {
                        Cow::Borrowed(suffix)
                    }
                } else {
                    Cow::Owned(format!("{target}{suffix}"))
                }
            }
        } else {
            return Cow::Borrowed(path_and_query);
        };
        match query {
            Some(q) => Cow::Owned(format!("{new_path}?{q}")),
            None => Cow::Owned(new_path.into_owned()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn route(host: &str, path: &str) -> RouteSpec {
        let mut r = RouteSpec {
            host: host.into(),
            path: path.into(),
            service: "web".into(),
            ..Default::default()
        };
        r.admit().unwrap();
        r
    }

    #[test]
    fn hosts_and_paths() {
        let shop = route("shop.example.org", "/shop/");
        assert_eq!(shop.path, "/shop");
        assert_eq!(shop.matches("shop.example.org", "/shop"), Some((true, 5)));
        assert!(shop.matches("shop.example.org", "/shop/cart").is_some());
        assert!(shop.matches("shop.example.org", "/shop?x=1").is_some());
        assert!(shop.matches("shop.example.org", "/shopping").is_none());
        assert!(shop.matches("www.example.org", "/shop").is_none());

        // Only slashes is the root, and admitting it again changes nothing.
        let mut root = route("shop.example.org", "//");
        assert_eq!(root.path, "/");
        root.admit().unwrap();
        assert_eq!(root.path, "/");
        assert!(root.matches("shop.example.org", "/x").is_some());

        let any = route("*.example.org", "/");
        assert_eq!(any.matches("www.example.org", "/x"), Some((false, 1)));
        assert!(any.matches("example.org", "/").is_none());
        assert!(any.matches("a.b.example.org", "/").is_none());
    }

    #[test]
    fn hosts_of_one_namespace() {
        assert!(hosts_overlap("a.example.org", "a.example.org"));
        assert!(hosts_overlap("*.example.org", "a.example.org"));
        assert!(hosts_overlap("a.example.org", "*.example.org"));
        assert!(!hosts_overlap("*.example.org", "a.b.example.org"));
        assert!(!hosts_overlap("*.example.org", "example.org"));
        assert!(!hosts_overlap("a.example.org", "b.example.org"));

        let routes = [
            ("shop", "shop.example.org"),
            ("shop", "*.example.org"),
            ("blog", "blog.example.org"),
            ("blog", "blog.example.net"),
            ("evil", "blog.example.net"),
            ("api", "api.example.com"),
            ("api", "*.example.com"),
        ];
        let contested: Vec<String> = contested(routes).into_iter().collect();
        assert_eq!(
            contested,
            ["*.example.org", "blog.example.net", "blog.example.org"]
        );
    }

    #[test]
    fn admission() {
        for (host, path) in [
            ("Shop.example.org", "/"),
            ("shop_1.example.org", "/"),
            ("*.", "/"),
            ("shop.example.org", "shop"),
            ("shop.example.org", "/a?b"),
            ("shop.example.org", "/a b"),
            ("shop.example.org", "/a\tb"),
            ("shop.example.org", "/caf\u{e9}"),
            // 253 characters after the `*.`, 255 with it.
            (
                format!("*.{}.{}", vec!["a".repeat(63); 3].join("."), "a".repeat(61)).as_str(),
                "/",
            ),
        ] {
            let mut r = RouteSpec {
                host: host.into(),
                path: path.into(),
                service: "web".into(),
                ..Default::default()
            };
            assert!(r.admit().is_err(), "{host} {path}");
        }
    }

    #[test]
    fn protocol_and_retries() {
        // Default protocol, retries, and protocol-6 fields are omitted when serialized (older agent compat).
        let r = route("shop.example.org", "/");
        assert!(!r.uses_v6_features());
        let json = serde_json::to_string(&r).unwrap();
        for absent in [
            "protocol",
            "retries",
            "backends",
            "matches",
            "stripPrefix",
            "rewritePath",
            "headers",
            "cors",
            "rateLimit",
        ] {
            assert!(!json.contains(absent), "unexpected {absent} in {json}");
        }

        let mut grpc: RouteSpec = serde_json::from_value(serde_json::json!({
            "host": "api.example.org",
            "service": "api",
            "protocol": "grpc",
            "retries": 2,
        }))
        .unwrap();
        grpc.admit().unwrap();
        assert_eq!(grpc.protocol, BackendProtocol::H2c);
        assert_eq!(grpc.retries, Some(2));
        assert!(!grpc.uses_v6_features());

        let mut h2c: RouteSpec = serde_json::from_value(serde_json::json!({
            "host": "api.example.org",
            "service": "api",
            "protocol": "h2c",
            "retries": 0,
        }))
        .unwrap();
        h2c.admit().unwrap();
        assert_eq!(h2c.protocol, BackendProtocol::H2c);
        assert_eq!(h2c.retries, Some(0));

        let mut too_many: RouteSpec = serde_json::from_value(serde_json::json!({
            "host": "api.example.org",
            "service": "api",
            "retries": 6,
        }))
        .unwrap();
        assert!(too_many.admit().is_err());
    }

    #[test]
    fn weighted_backends_and_matches_admission() {
        let mut weighted: RouteSpec = serde_json::from_value(serde_json::json!({
            "host": "shop.example.org",
            "backends": [
                { "service": "web-v1", "port": 8080, "weight": 90 },
                { "service": "web-v2", "port": 8080, "weight": 10 },
                { "service": "web-v3", "weight": 0 }
            ],
            "matches": [
                {
                    "headers": { "X-Canary": "yes" },
                    "cookies": { "beta": "1" },
                    "service": "web-v3",
                    "port": 8080
                }
            ]
        }))
        .unwrap();
        weighted.admit().unwrap();
        assert!(weighted.uses_v6_features());
        assert_eq!(weighted.effective_backends().len(), 3);
        assert!(weighted.matches[0].headers.contains_key("x-canary"));
        let svcs: Vec<&str> = weighted.referenced_services().into_iter().collect();
        assert_eq!(svcs, ["web-v1", "web-v2", "web-v3"]);

        // Invalid combinations:
        for bad in [
            // Neither service nor backends.
            serde_json::json!({ "host": "a.example.org" }),
            // Both service and backends.
            serde_json::json!({
                "host": "a.example.org",
                "service": "web",
                "backends": [{ "service": "web", "weight": 1 }]
            }),
            // Top-level port with backends.
            serde_json::json!({
                "host": "a.example.org",
                "port": 80,
                "backends": [{ "service": "web", "weight": 1 }]
            }),
            // All weights zero.
            serde_json::json!({
                "host": "a.example.org",
                "backends": [{ "service": "web", "weight": 0 }]
            }),
            // Duplicate (service, port).
            serde_json::json!({
                "host": "a.example.org",
                "backends": [
                    { "service": "web", "port": 80, "weight": 50 },
                    { "service": "web", "port": 80, "weight": 50 }
                ]
            }),
            // Weight over MAX_WEIGHT.
            serde_json::json!({
                "host": "a.example.org",
                "backends": [{ "service": "web", "weight": 10001 }]
            }),
            // Empty match rule.
            serde_json::json!({
                "host": "a.example.org",
                "service": "web",
                "matches": [{ "service": "canary" }]
            }),
            // Duplicate case-folded header match.
            serde_json::json!({
                "host": "a.example.org",
                "service": "web",
                "matches": [{
                    "headers": { "X-Env": "a", "x-env": "b" },
                    "service": "canary"
                }]
            }),
            // Invalid cookie value containing ';'.
            serde_json::json!({
                "host": "a.example.org",
                "service": "web",
                "matches": [{
                    "cookies": { "beta": "1; evil=2" },
                    "service": "canary"
                }]
            }),
        ] {
            let mut r: RouteSpec = serde_json::from_value(bad.clone()).unwrap();
            assert!(r.admit().is_err(), "expected error for {bad}");
        }
    }

    #[test]
    fn path_rewrites_headers_cors_and_rate_limit() {
        let mut r: RouteSpec = serde_json::from_value(serde_json::json!({
            "host": "api.example.org",
            "path": "/v1/",
            "service": "api",
            "stripPrefix": true,
            "headers": {
                "responseSet": {
                    "Strict-Transport-Security": "max-age=31536000",
                    "X-Frame-Options": "DENY"
                },
                "responseRemove": ["Server", "X-Powered-By", "server"]
            },
            "cors": {
                "allowOrigins": ["https://app.example.org"],
                "allowMethods": ["get", "post"],
                "allowHeaders": ["Authorization", "Content-Type"],
                "exposeHeaders": ["X-Request-Id"],
                "allowCredentials": true,
                "maxAgeSeconds": 600
            },
            "rateLimit": {
                "requestsPerSecond": 50,
                "burst": 100,
                "by": "clientIp"
            }
        }))
        .unwrap();
        r.admit().unwrap();
        assert!(r.uses_v6_features());
        assert_eq!(r.path, "/v1");
        assert_eq!(r.rewrite_request_path("/v1"), "/");
        assert_eq!(r.rewrite_request_path("/v1/"), "/");
        assert_eq!(r.rewrite_request_path("/v1?a=1"), "/?a=1");
        assert_eq!(r.rewrite_request_path("/v1/items/42?a=1"), "/items/42?a=1");
        let h = r.headers.as_ref().unwrap();
        assert!(h.response_set.contains_key("strict-transport-security"));
        assert_eq!(h.response_remove, ["server", "x-powered-by"]);
        assert_eq!(r.cors.as_ref().unwrap().allow_methods, ["GET", "POST"]);

        // rewritePath cases.
        let mut rw: RouteSpec = serde_json::from_value(serde_json::json!({
            "host": "api.example.org",
            "path": "/v1",
            "service": "api",
            "rewritePath": "/internal/api/"
        }))
        .unwrap();
        rw.admit().unwrap();
        assert_eq!(rw.rewrite_path.as_deref(), Some("/internal/api"));
        assert_eq!(rw.rewrite_request_path("/v1"), "/internal/api");
        assert_eq!(rw.rewrite_request_path("/v1/"), "/internal/api/");
        assert_eq!(
            rw.rewrite_request_path("/v1/users?active=1"),
            "/internal/api/users?active=1"
        );

        let mut root_rw: RouteSpec = serde_json::from_value(serde_json::json!({
            "host": "api.example.org",
            "path": "/",
            "service": "api",
            "rewritePath": "/app"
        }))
        .unwrap();
        root_rw.admit().unwrap();
        assert_eq!(root_rw.rewrite_request_path("/"), "/app");
        assert_eq!(
            root_rw.rewrite_request_path("/login?next=/"),
            "/app/login?next=/"
        );

        // Empty headers normalises to None (does not trigger v6).
        let mut empty_h: RouteSpec = serde_json::from_value(serde_json::json!({
            "host": "api.example.org",
            "service": "api",
            "headers": {}
        }))
        .unwrap();
        empty_h.admit().unwrap();
        assert!(empty_h.headers.is_none());
        assert!(!empty_h.uses_v6_features());

        // Invalid rewrite/headers/cors/rateLimit cases:
        for bad in [
            // Both stripPrefix and rewritePath.
            serde_json::json!({
                "host": "a.example.org",
                "service": "web",
                "stripPrefix": true,
                "rewritePath": "/x"
            }),
            // Forbidden response header.
            serde_json::json!({
                "host": "a.example.org",
                "service": "web",
                "headers": { "responseSet": { "Transfer-Encoding": "chunked" } }
            }),
            serde_json::json!({
                "host": "a.example.org",
                "service": "web",
                "headers": { "responseRemove": ["Content-Length"] }
            }),
            // Header value with newline.
            serde_json::json!({
                "host": "a.example.org",
                "service": "web",
                "headers": { "responseSet": { "X-Test": "a\r\nb" } }
            }),
            // CORS credentials with wildcard origin.
            serde_json::json!({
                "host": "a.example.org",
                "service": "web",
                "cors": { "allowOrigins": ["*"], "allowCredentials": true }
            }),
            // CORS empty allowOrigins.
            serde_json::json!({
                "host": "a.example.org",
                "service": "web",
                "cors": { "allowOrigins": [] }
            }),
            // CORS origin with path.
            serde_json::json!({
                "host": "a.example.org",
                "service": "web",
                "cors": { "allowOrigins": ["https://a.example.org/path"] }
            }),
            // Rate limit zero RPS or zero burst.
            serde_json::json!({
                "host": "a.example.org",
                "service": "web",
                "rateLimit": { "requestsPerSecond": 0 }
            }),
            serde_json::json!({
                "host": "a.example.org",
                "service": "web",
                "rateLimit": { "requestsPerSecond": 10, "burst": 0 }
            }),
        ] {
            let mut spec: RouteSpec = serde_json::from_value(bad.clone()).unwrap();
            assert!(spec.admit().is_err(), "expected error for {bad}");
        }
    }

    #[test]
    fn acme() {
        let with = |host: &str, acme: &str| -> Result<RouteSpec, Invalid> {
            let mut r: RouteSpec = serde_json::from_value(serde_json::json!({
                "host": host,
                "service": "web",
                "tls": { "secret": "cert", "acme": serde_json::from_str::<serde_json::Value>(acme).unwrap() },
            }))
            .unwrap();
            r.admit().map(|()| r)
        };
        let r = with("shop.example.org", "{}").unwrap();
        let acme = r.tls.unwrap().acme.unwrap();
        assert_eq!((acme.directory.as_str(), acme.email), (LETS_ENCRYPT, None));
        with("shop.example.org", r#"{"email": "ops@example.org"}"#).unwrap();
        with(
            "shop.example.org",
            r#"{"directory": "http://127.0.0.1:14000/dir"}"#,
        )
        .unwrap();
        with(
            "shop.example.org",
            r#"{"directory": "http://localhost/dir"}"#,
        )
        .unwrap();
        // Wildcard with DNS-01 providers: cloudflare, rfc2136, webhook.
        with(
            "*.example.org",
            r#"{"dns": {"cloudflare": {"apiTokenSecret": "cf-token"}}}"#,
        )
        .unwrap();
        with(
            "*.example.org",
            r#"{"dns": {"rfc2136": {"server": "198.51.100.10:53", "zone": "example.org", "tsigKeyName": "acme-key.", "tsigSecret": "tsig-key"}}}"#,
        )
        .unwrap();
        with(
            "*.example.org",
            r#"{"dns": {"webhook": {"endpoint": "https://dns.example.org/acme", "authSecret": "hook-tok"}, "propagationTimeoutSeconds": 30}}"#,
        )
        .unwrap();
        // Non-wildcard with DNS-01 (private route) is also allowed.
        with(
            "internal.example.org",
            r#"{"dns": {"webhook": {"endpoint": "http://127.0.0.1:8080/hook"}, "propagationTimeoutSeconds": 0}}"#,
        )
        .unwrap();

        for (host, acme) in [
            ("*.example.org", "{}"),
            ("*.example.org", r#"{"dns": {}}"#),
            (
                "*.example.org",
                r#"{"dns": {"cloudflare": {"apiTokenSecret": "cf"}, "webhook": {"endpoint": "https://dns.example.org/h"}}}"#,
            ),
            (
                "*.example.org",
                r#"{"dns": {"webhook": {"endpoint": "http://dns.example.org/h"}}}"#,
            ),
            (
                "*.example.org",
                r#"{"dns": {"cloudflare": {"apiTokenSecret": "cf", "apiBase": "http://cf.example.org/"}}}"#,
            ),
            (
                "*.example.org",
                r#"{"dns": {"rfc2136": {"server": "198.51.100.10:0", "zone": "example.org", "tsigKeyName": "k", "tsigSecret": "s"}}}"#,
            ),
            (
                "*.example.org",
                r#"{"dns": {"rfc2136": {"server": "198.51.100.10:53", "zone": "example.org", "tsigKeyName": "k", "tsigAlgorithm": "hmac-md5", "tsigSecret": "s"}}}"#,
            ),
            (
                "*.example.org",
                r#"{"dns": {"webhook": {"endpoint": "https://dns.example.org/h"}, "propagationTimeoutSeconds": 301}}"#,
            ),
            (
                "shop.example.org",
                r#"{"directory": "http://acme.example.org/dir"}"#,
            ),
            (
                "shop.example.org",
                r#"{"directory": "http://127.0.0.1.example.org/dir"}"#,
            ),
            (
                "shop.example.org",
                r#"{"directory": "ftp://acme.example.org/"}"#,
            ),
            ("shop.example.org", r#"{"email": "ops"}"#),
            ("shop.example.org", r#"{"email": "a@b, c@d"}"#),
        ] {
            assert!(with(host, acme).is_err(), "{host} {acme}");
        }
    }
}
