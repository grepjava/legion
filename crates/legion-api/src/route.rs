//! `Route`: HTTP requests for a host and path, sent to a service's ready
//! tasks by every node's ingress proxy (DESIGN.md §5.8).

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

/// Maximum retries a Route may ask the ingress proxy to attempt on other tasks.
pub const MAX_RETRIES: u32 = 5;

/// Maximum DNS-01 propagation wait timeout, in seconds.
pub const MAX_DNS_PROPAGATION_SECONDS: u64 = 300;

/// Default DNS-01 propagation wait timeout, in seconds.
pub const DEFAULT_DNS_PROPAGATION_SECONDS: u64 = 60;

/// Default Cloudflare API v4 base URL.
pub const CLOUDFLARE_API_BASE: &str = "https://api.cloudflare.com/client/v4";

/// Default TSIG algorithm for RFC 2136 DNS updates.
pub const DEFAULT_TSIG_ALGORITHM: &str = "hmac-sha256";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RouteSpec {
    /// The request's host, without a port, in lower case; `*.example.org`
    /// matches any one label in front of `example.org`.
    pub host: String,
    /// The path prefix, whole segments: `/shop` matches `/shop` and
    /// `/shop/cart` but not `/shopping`.
    #[serde(default = "root")]
    pub path: String,
    /// A service of the route's namespace.
    pub service: String,
    /// The service's port, needed when it has more than one TCP port.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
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
        if !self.path.starts_with('/')
            || self.path.contains(['?', '#'])
            || !self.path.bytes().all(|b| b.is_ascii_graphic())
        {
            return Err(Invalid::new(
                "path",
                "a path starting with /, of printable ASCII without spaces, ? or #",
            ));
        }
        // `/shop/` is `/shop`, and `//` is `/`.
        let trimmed = self.path.trim_end_matches('/');
        self.path = if trimmed.is_empty() { "/" } else { trimmed }.to_owned();
        check_name("service", &self.service)?;
        if self.port == Some(0) {
            return Err(Invalid::new("port", "a port above 0"));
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
}

#[cfg(test)]
mod tests {
    use super::*;

    fn route(host: &str, path: &str) -> RouteSpec {
        let mut r = RouteSpec {
            host: host.into(),
            path: path.into(),
            service: "web".into(),
            port: None,
            protocol: BackendProtocol::Http1,
            retries: None,
            tls: None,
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
                port: None,
                protocol: BackendProtocol::Http1,
                retries: None,
                tls: None,
            };
            assert!(r.admit().is_err(), "{host} {path}");
        }
    }

    #[test]
    fn protocol_and_retries() {
        // Default protocol and retries are omitted when serialized (older agent compat).
        let r = route("shop.example.org", "/");
        let json = serde_json::to_string(&r).unwrap();
        assert!(
            !json.contains("protocol") && !json.contains("retries"),
            "{json}"
        );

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
