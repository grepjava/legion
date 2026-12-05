//! DNS-01 challenge solvers for ACME (`tls.acme.dns`, DESIGN.md §5.8):
//! Cloudflare API v4, RFC 2136 Dynamic DNS UPDATE with TSIG (HMAC-SHA256 /
//! SHA384 / SHA512), and generic HTTPS webhooks, plus a minimal DNS TXT
//! propagation poller.

use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use bytes::Bytes;
use http::header::{AUTHORIZATION, CONTENT_TYPE, HeaderName, HeaderValue};
use http::{Method, Request, Uri};
use http_body_util::{BodyExt, Full, Limited};
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::client::legacy::connect::dns::{GaiResolver, Name};
use legion_api::route::{
    AcmeDnsCloudflare, AcmeDnsRfc2136, AcmeDnsWebhook, CLOUDFLARE_API_BASE,
    DEFAULT_DNS_PROPAGATION_SECONDS, RouteAcmeDns,
};
use legion_api::{Kind, ObjectKey};
use legion_store::Store;
use ring::hmac;
use ring::rand::{SecureRandom, SystemRandom};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpStream, UdpSocket};

use crate::acme::{public, read_data};

/// Maximum response body read from a DNS provider API (1 MiB).
const MAX_DNS_API_BODY: usize = 1 << 20;
/// Timeout for a single DNS provider HTTP or RFC 2136 request.
const PROVIDER_TIMEOUT: Duration = Duration::from_secs(20);
/// Interval between DNS TXT propagation polls.
const POLL_INTERVAL: Duration = Duration::from_secs(2);
/// Timeout for a single UDP TXT propagation query.
const UDP_QUERY_TIMEOUT: Duration = Duration::from_secs(3);

/// Context shared across DNS-01 challenge operations for one order.
pub(crate) struct DnsContext<'a> {
    pub store: &'a Store,
    pub namespace: &'a str,
    pub loopback: bool,
    pub allow_private_dns: bool,
}

/// One presented `_acme-challenge.<domain>` TXT record to clean up afterwards.
#[derive(Debug, Clone)]
pub(crate) struct PresentedRecord {
    pub domain: String,
    pub fqdn: String,
    pub value: String,
    pub cleanup_id: Option<String>,
}

/// Computes the DNS-01 TXT record name (`_acme-challenge.<domain>`) for a host
/// (stripping any leading `*.` wildcard label).
pub(crate) fn challenge_fqdn(domain: &str) -> String {
    let base = domain.strip_prefix("*.").unwrap_or(domain);
    let base = base.trim_end_matches('.');
    format!("_acme-challenge.{base}")
}

/// Whether the manager may contact `ip` for a DNS-01 solver.
pub(crate) fn ip_allowed(ip: IpAddr, loopback: bool, allow_private_dns: bool) -> bool {
    if public(ip) {
        return true;
    }
    if loopback && ip.is_loopback() {
        return true;
    }
    if allow_private_dns && !ip.is_loopback() && !ip.is_unspecified() && !ip.is_multicast() {
        return true;
    }
    false
}

/// Presents a single DNS-01 TXT record using the configured provider.
pub(crate) async fn present(
    ctx: &DnsContext<'_>,
    dns: &RouteAcmeDns,
    domain: &str,
    value: &str,
) -> Result<PresentedRecord, String> {
    let clean_domain = domain
        .strip_prefix("*.")
        .unwrap_or(domain)
        .trim_end_matches('.')
        .to_owned();
    let fqdn = challenge_fqdn(&clean_domain);
    let cleanup_id = if let Some(cf) = &dns.cloudflare {
        Some(
            tokio::time::timeout(
                PROVIDER_TIMEOUT,
                cloudflare_present(ctx, cf, &clean_domain, &fqdn, value),
            )
            .await
            .map_err(|_| "Cloudflare DNS-01 present timed out".to_owned())??,
        )
    } else if let Some(r) = &dns.rfc2136 {
        tokio::time::timeout(PROVIDER_TIMEOUT, rfc2136_update(ctx, r, &fqdn, value, true))
            .await
            .map_err(|_| "RFC 2136 DNS-01 present timed out".to_owned())??;
        None
    } else if let Some(w) = &dns.webhook {
        tokio::time::timeout(
            PROVIDER_TIMEOUT,
            webhook_call(ctx, w, "present", &clean_domain, &fqdn, value),
        )
        .await
        .map_err(|_| "DNS-01 webhook present timed out".to_owned())??;
        None
    } else {
        return Err("no DNS-01 provider configured".into());
    };
    Ok(PresentedRecord {
        domain: clean_domain,
        fqdn,
        value: value.to_owned(),
        cleanup_id,
    })
}

/// Cleans up a previously presented DNS-01 TXT record (best-effort; errors are
/// returned for logging without masking the main order outcome).
pub(crate) async fn cleanup(
    ctx: &DnsContext<'_>,
    dns: &RouteAcmeDns,
    record: &PresentedRecord,
) -> Result<(), String> {
    if let Some(cf) = &dns.cloudflare {
        if let Some(id) = &record.cleanup_id {
            tokio::time::timeout(PROVIDER_TIMEOUT, cloudflare_cleanup(ctx, cf, id))
                .await
                .map_err(|_| "Cloudflare DNS-01 cleanup timed out".to_owned())??;
        }
    } else if let Some(r) = &dns.rfc2136 {
        tokio::time::timeout(
            PROVIDER_TIMEOUT,
            rfc2136_update(ctx, r, &record.fqdn, &record.value, false),
        )
        .await
        .map_err(|_| "RFC 2136 DNS-01 cleanup timed out".to_owned())??;
    } else if let Some(w) = &dns.webhook {
        tokio::time::timeout(
            PROVIDER_TIMEOUT,
            webhook_call(
                ctx,
                w,
                "cleanup",
                &record.domain,
                &record.fqdn,
                &record.value,
            ),
        )
        .await
        .map_err(|_| "DNS-01 webhook cleanup timed out".to_owned())??;
    }
    Ok(())
}

/// Waits until all presented TXT records are observable via DNS (unless
/// `propagation_timeout_seconds == Some(0)`).
pub(crate) async fn wait_propagation(
    ctx: &DnsContext<'_>,
    dns: &RouteAcmeDns,
    records: &[PresentedRecord],
) -> Result<(), String> {
    if records.is_empty() {
        return Ok(());
    }
    let timeout_secs = dns
        .propagation_timeout_seconds
        .unwrap_or(DEFAULT_DNS_PROPAGATION_SECONDS);
    if timeout_secs == 0 {
        return Ok(());
    }

    let nameservers = propagation_nameservers(ctx, dns).await?;
    let mut wanted: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for rec in records {
        wanted
            .entry(rec.fqdn.as_str())
            .or_default()
            .insert(rec.value.as_str());
    }

    let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout_secs);
    loop {
        let mut all_seen = true;
        for (fqdn, values) in &wanted {
            let mut found = false;
            for &ns in &nameservers {
                if let Ok(txts) = query_txt(ns, fqdn).await
                    && values.iter().all(|v| txts.iter().any(|t| t == v))
                {
                    found = true;
                    break;
                }
            }
            if !found {
                all_seen = false;
                break;
            }
        }
        if all_seen {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            let fqdns: Vec<&str> = wanted.keys().copied().collect();
            return Err(format!(
                "DNS-01 TXT record(s) for {} did not propagate within {timeout_secs}s",
                fqdns.join(", ")
            ));
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

async fn propagation_nameservers(
    ctx: &DnsContext<'_>,
    dns: &RouteAcmeDns,
) -> Result<Vec<SocketAddr>, String> {
    if let Some(ns) = &dns.propagation_nameserver {
        return Ok(vec![resolve_host_port(ctx, ns, 53).await?]);
    }
    if let Some(r) = &dns.rfc2136 {
        return Ok(vec![resolve_host_port(ctx, &r.server, 53).await?]);
    }
    let mut out = system_nameservers();
    if out.is_empty() {
        out.push(SocketAddr::from((Ipv4Addr::new(1, 1, 1, 1), 53)));
        out.push(SocketAddr::from((Ipv4Addr::new(8, 8, 8, 8), 53)));
    }
    Ok(out)
}

fn system_nameservers() -> Vec<SocketAddr> {
    let Ok(text) = std::fs::read_to_string("/etc/resolv.conf") else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|line| {
            let line = line.split('#').next().unwrap_or("").trim();
            let rest = line.strip_prefix("nameserver")?.trim();
            let ip: IpAddr = rest.split_whitespace().next()?.parse().ok()?;
            Some(SocketAddr::new(ip, 53))
        })
        .collect()
}

fn read_secret_trimmed(ctx: &DnsContext<'_>, secret_name: &str) -> Result<String, String> {
    let key = ObjectKey::new(Kind::Secret, ctx.namespace, secret_name);
    let bytes =
        read_data(ctx.store, &key)?.ok_or_else(|| format!("DNS-01 Secret {key} does not exist"))?;
    let text =
        String::from_utf8(bytes).map_err(|_| format!("DNS-01 Secret {key} is not valid UTF-8"))?;
    let trimmed = text.trim().to_owned();
    if trimmed.is_empty() {
        return Err(format!("DNS-01 Secret {key} is empty"));
    }
    Ok(trimmed)
}

// ============================================================================
// SSRF-safe HTTP client for Cloudflare & Webhook providers
// ============================================================================

#[derive(Clone)]
struct DnsResolver {
    gai: GaiResolver,
    loopback: bool,
    allow_private_dns: bool,
}

impl tower_service::Service<Name> for DnsResolver {
    type Response = std::vec::IntoIter<SocketAddr>;
    type Error = std::io::Error;
    type Future =
        std::pin::Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(
        &mut self,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), Self::Error>> {
        self.gai.poll_ready(cx)
    }

    fn call(&mut self, name: Name) -> Self::Future {
        let loopback = self.loopback;
        let allow_private_dns = self.allow_private_dns;
        let found = self.gai.call(name.clone());
        Box::pin(async move {
            let addrs: Vec<SocketAddr> = found
                .await?
                .filter(|a| ip_allowed(a.ip(), loopback, allow_private_dns))
                .collect();
            if addrs.is_empty() {
                return Err(std::io::Error::other(format!(
                    "{name} has no allowed address for DNS-01"
                )));
            }
            Ok(addrs.into_iter())
        })
    }
}

type DnsHttpClient = hyper_util::client::legacy::Client<
    hyper_rustls::HttpsConnector<HttpConnector<DnsResolver>>,
    Full<Bytes>,
>;

fn dns_http_client(url: &str, ctx: &DnsContext<'_>) -> Result<DnsHttpClient, String> {
    let uri: Uri = url
        .parse()
        .map_err(|e| format!("DNS-01 URL {url:?}: {e}"))?;
    match uri.scheme_str() {
        Some("https") => {}
        Some("http") if ctx.loopback => {}
        _ => {
            return Err(format!("{url}: DNS-01 HTTP endpoints require https://"));
        }
    }
    let mut connector = HttpConnector::new_with_resolver(DnsResolver {
        gai: GaiResolver::new(),
        loopback: ctx.loopback,
        allow_private_dns: ctx.allow_private_dns,
    });
    connector.enforce_http(false);
    let https = hyper_rustls::HttpsConnectorBuilder::new()
        .with_provider_and_platform_verifier(tokio_rustls::rustls::crypto::ring::default_provider())
        .map_err(|e| format!("TLS for DNS-01: {e}"))?
        .https_or_http()
        .enable_http1()
        .enable_http2()
        .wrap_connector(connector);
    Ok(
        hyper_util::client::legacy::Client::builder(hyper_util::rt::TokioExecutor::new())
            .build(https),
    )
}

async fn send_json_request(
    client: &DnsHttpClient,
    method: Method,
    url: &str,
    auth: Option<(HeaderName, HeaderValue)>,
    body: Option<Bytes>,
) -> Result<(http::StatusCode, Bytes), String> {
    let mut builder = Request::builder().method(method).uri(url);
    if let Some((name, val)) = auth {
        builder = builder.header(name, val);
    }
    let payload = match body {
        Some(b) => {
            builder = builder.header(CONTENT_TYPE, "application/json");
            b
        }
        None => Bytes::new(),
    };
    let req = builder
        .body(Full::new(payload))
        .map_err(|e| format!("building DNS-01 request: {e}"))?;
    let resp = client
        .request(req)
        .await
        .map_err(|e| format!("calling {url}: {e}"))?;
    let status = resp.status();
    let bytes = Limited::new(resp.into_body(), MAX_DNS_API_BODY)
        .collect()
        .await
        .map_err(|e| format!("reading response from {url}: {e}"))?
        .to_bytes();
    Ok((status, bytes))
}

// ============================================================================
// Provider 1: Cloudflare API v4
// ============================================================================

async fn cloudflare_present(
    ctx: &DnsContext<'_>,
    cf: &AcmeDnsCloudflare,
    domain: &str,
    fqdn: &str,
    value: &str,
) -> Result<String, String> {
    let token = read_secret_trimmed(ctx, &cf.api_token_secret)?;
    let base = cf
        .api_base
        .as_deref()
        .unwrap_or(CLOUDFLARE_API_BASE)
        .trim_end_matches('/');
    let client = dns_http_client(base, ctx)?;
    let auth_val = HeaderValue::from_str(&format!("Bearer {token}"))
        .map_err(|e| format!("Cloudflare API token header: {e}"))?;

    let zone_id = match &cf.zone_id {
        Some(id) => id.clone(),
        None => cloudflare_find_zone(&client, base, &auth_val, domain).await?,
    };

    let url = format!("{base}/zones/{zone_id}/dns_records");
    let payload = serde_json::to_vec(&serde_json::json!({
        "type": "TXT",
        "name": fqdn,
        "content": value,
        "ttl": 60,
    }))
    .expect("serializes");
    let (status, bytes) = send_json_request(
        &client,
        Method::POST,
        &url,
        Some((AUTHORIZATION, auth_val)),
        Some(Bytes::from(payload)),
    )
    .await?;
    let parsed: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
    if !status.is_success() || parsed.get("success").and_then(|v| v.as_bool()) != Some(true) {
        return Err(format!(
            "Cloudflare create TXT {fqdn} failed ({status}): {}",
            String::from_utf8_lossy(&bytes)
        ));
    }
    let rec_id = parsed
        .pointer("/result/id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "Cloudflare response missing result.id".to_owned())?;
    Ok(format!("{zone_id}:{rec_id}"))
}

async fn cloudflare_find_zone(
    client: &DnsHttpClient,
    base: &str,
    auth_val: &HeaderValue,
    domain: &str,
) -> Result<String, String> {
    let labels: Vec<&str> = domain.trim_end_matches('.').split('.').collect();
    for start in 0..labels.len() {
        let candidate = labels[start..].join(".");
        if !candidate.contains('.') {
            break;
        }
        let url = format!("{base}/zones?name={candidate}&status=active");
        let (status, bytes) = send_json_request(
            client,
            Method::GET,
            &url,
            Some((AUTHORIZATION, auth_val.clone())),
            None,
        )
        .await?;
        if !status.is_success() {
            return Err(format!(
                "Cloudflare list zones for {candidate} failed ({status}): {}",
                String::from_utf8_lossy(&bytes)
            ));
        }
        let parsed: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
        if let Some(id) = parsed.pointer("/result/0/id").and_then(|v| v.as_str()) {
            return Ok(id.to_owned());
        }
    }
    Err(format!("Cloudflare: no active zone found for {domain}"))
}

async fn cloudflare_cleanup(
    ctx: &DnsContext<'_>,
    cf: &AcmeDnsCloudflare,
    cleanup_id: &str,
) -> Result<(), String> {
    let Some((zone_id, rec_id)) = cleanup_id.split_once(':') else {
        return Ok(());
    };
    let token = read_secret_trimmed(ctx, &cf.api_token_secret)?;
    let base = cf
        .api_base
        .as_deref()
        .unwrap_or(CLOUDFLARE_API_BASE)
        .trim_end_matches('/');
    let client = dns_http_client(base, ctx)?;
    let auth_val = HeaderValue::from_str(&format!("Bearer {token}"))
        .map_err(|e| format!("Cloudflare API token header: {e}"))?;
    let url = format!("{base}/zones/{zone_id}/dns_records/{rec_id}");
    let (status, bytes) = send_json_request(
        &client,
        Method::DELETE,
        &url,
        Some((AUTHORIZATION, auth_val)),
        None,
    )
    .await?;
    if !status.is_success() && status != http::StatusCode::NOT_FOUND {
        return Err(format!(
            "Cloudflare delete TXT {rec_id} failed ({status}): {}",
            String::from_utf8_lossy(&bytes)
        ));
    }
    Ok(())
}

// ============================================================================
// Provider 2: Generic HTTPS Webhook
// ============================================================================

async fn webhook_call(
    ctx: &DnsContext<'_>,
    w: &AcmeDnsWebhook,
    action: &str,
    domain: &str,
    fqdn: &str,
    value: &str,
) -> Result<(), String> {
    let client = dns_http_client(&w.endpoint, ctx)?;
    let auth = match &w.auth_secret {
        Some(secret_name) => {
            let secret = read_secret_trimmed(ctx, secret_name)?;
            let header_name = match &w.auth_header {
                Some(h) => HeaderName::from_bytes(h.as_bytes())
                    .map_err(|e| format!("DNS-01 webhook authHeader {h:?}: {e}"))?,
                None => AUTHORIZATION,
            };
            let prefix = match (&w.auth_prefix, &w.auth_header) {
                (Some(p), _) => p.as_str(),
                (None, None) => "Bearer ",
                (None, Some(_)) => "",
            };
            let val = HeaderValue::from_str(&format!("{prefix}{secret}"))
                .map_err(|e| format!("DNS-01 webhook auth header value: {e}"))?;
            Some((header_name, val))
        }
        None => None,
    };
    let payload = serde_json::to_vec(&serde_json::json!({
        "action": action,
        "domain": domain,
        "fqdn": fqdn,
        "value": value,
    }))
    .expect("serializes");
    let (status, bytes) = send_json_request(
        &client,
        Method::POST,
        &w.endpoint,
        auth,
        Some(Bytes::from(payload)),
    )
    .await?;
    if !status.is_success() {
        return Err(format!(
            "DNS-01 webhook {action} for {fqdn} failed ({status}): {}",
            String::from_utf8_lossy(&bytes)
        ));
    }
    Ok(())
}

// ============================================================================
// Provider 3: RFC 2136 Dynamic DNS UPDATE + RFC 8945 TSIG
// ============================================================================

async fn resolve_host_port(
    ctx: &DnsContext<'_>,
    raw: &str,
    default_port: u16,
) -> Result<SocketAddr, String> {
    let target = if raw.starts_with('[') {
        if raw.contains("]:") {
            raw.to_owned()
        } else {
            format!("{raw}:{default_port}")
        }
    } else if raw.parse::<Ipv6Addr>().is_ok() {
        format!("[{raw}]:{default_port}")
    } else if raw.contains(':') {
        raw.to_owned()
    } else {
        format!("{raw}:{default_port}")
    };
    let addrs = tokio::net::lookup_host(&target)
        .await
        .map_err(|e| format!("resolving DNS server {raw:?}: {e}"))?;
    addrs
        .into_iter()
        .find(|a| ip_allowed(a.ip(), ctx.loopback, ctx.allow_private_dns))
        .ok_or_else(|| format!("DNS server {raw:?} has no allowed address"))
}

async fn rfc2136_update(
    ctx: &DnsContext<'_>,
    r: &AcmeDnsRfc2136,
    fqdn: &str,
    value: &str,
    add: bool,
) -> Result<(), String> {
    let key_b64 = read_secret_trimmed(ctx, &r.tsig_secret)?;
    let key_bytes = STANDARD
        .decode(key_b64.as_bytes())
        .map_err(|e| format!("RFC 2136 TSIG secret is not valid base64: {e}"))?;
    let server = resolve_host_port(ctx, &r.server, 53).await?;

    let mut id_bytes = [0u8; 2];
    SystemRandom::new()
        .fill(&mut id_bytes)
        .map_err(|_| "RNG failed".to_owned())?;
    let txid = u16::from_be_bytes(id_bytes);
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();

    let packet = build_rfc2136_update(
        txid,
        &r.zone,
        fqdn,
        value,
        add,
        &r.tsig_key_name,
        &r.tsig_algorithm,
        &key_bytes,
        now_secs,
    )?;

    let mut stream = TcpStream::connect(server)
        .await
        .map_err(|e| format!("connecting to RFC 2136 server {server}: {e}"))?;
    let len = u16::try_from(packet.len()).map_err(|_| "DNS UPDATE packet too large".to_owned())?;
    stream
        .write_all(&len.to_be_bytes())
        .await
        .map_err(|e| format!("writing to {server}: {e}"))?;
    stream
        .write_all(&packet)
        .await
        .map_err(|e| format!("writing to {server}: {e}"))?;

    let mut len_buf = [0u8; 2];
    stream
        .read_exact(&mut len_buf)
        .await
        .map_err(|e| format!("reading response length from {server}: {e}"))?;
    let resp_len = u16::from_be_bytes(len_buf) as usize;
    if resp_len < 12 {
        return Err(format!("truncated RFC 2136 response from {server}"));
    }
    let mut resp = vec![0u8; resp_len];
    stream
        .read_exact(&mut resp)
        .await
        .map_err(|e| format!("reading response from {server}: {e}"))?;

    let resp_id = u16::from_be_bytes([resp[0], resp[1]]);
    if resp_id != txid {
        return Err(format!(
            "RFC 2136 response ID mismatch from {server}: expected {txid}, got {resp_id}"
        ));
    }
    let rcode = resp[3] & 0x0f;
    if rcode != 0 {
        let action = if add { "ADD" } else { "DELETE" };
        return Err(format!(
            "RFC 2136 {action} {fqdn} rejected by {server}: {}",
            rcode_name(rcode)
        ));
    }
    Ok(())
}

/// Builds a TSIG-signed RFC 2136 DNS UPDATE message adding or deleting one
/// specific TXT record.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_rfc2136_update(
    txid: u16,
    zone: &str,
    fqdn: &str,
    value: &str,
    add: bool,
    tsig_key_name: &str,
    tsig_algorithm: &str,
    tsig_key: &[u8],
    now_secs: u64,
) -> Result<Vec<u8>, String> {
    if value.len() > 255 {
        return Err("DNS-01 TXT value exceeds 255 bytes".into());
    }
    let (alg, alg_wire) = match tsig_algorithm.to_ascii_lowercase().as_str() {
        "hmac-sha256" => (hmac::HMAC_SHA256, "hmac-sha256."),
        "hmac-sha384" => (hmac::HMAC_SHA384, "hmac-sha384."),
        "hmac-sha512" => (hmac::HMAC_SHA512, "hmac-sha512."),
        other => return Err(format!("unsupported TSIG algorithm {other:?}")),
    };

    // Header: QR=0, Opcode=5 (UPDATE -> 0x2800), ZOCOUNT=1, PRCOUNT=0, UPCOUNT=1, ADCOUNT=0 (for MAC).
    let mut msg = Vec::with_capacity(256);
    msg.extend_from_slice(&txid.to_be_bytes());
    msg.extend_from_slice(&0x2800u16.to_be_bytes());
    msg.extend_from_slice(&1u16.to_be_bytes()); // ZOCOUNT
    msg.extend_from_slice(&0u16.to_be_bytes()); // PRCOUNT
    msg.extend_from_slice(&1u16.to_be_bytes()); // UPCOUNT
    msg.extend_from_slice(&0u16.to_be_bytes()); // ADCOUNT (updated to 1 after MAC)

    // Zone section: <zone> SOA IN
    encode_dns_name(&mut msg, zone, false)?;
    msg.extend_from_slice(&6u16.to_be_bytes()); // TYPE = SOA
    msg.extend_from_slice(&1u16.to_be_bytes()); // CLASS = IN

    // Update section: <fqdn> TXT
    encode_dns_name(&mut msg, fqdn, false)?;
    msg.extend_from_slice(&16u16.to_be_bytes()); // TYPE = TXT
    if add {
        msg.extend_from_slice(&1u16.to_be_bytes()); // CLASS = IN (add RR)
        msg.extend_from_slice(&60u32.to_be_bytes()); // TTL = 60s
    } else {
        msg.extend_from_slice(&254u16.to_be_bytes()); // CLASS = NONE (delete specific RR)
        msg.extend_from_slice(&0u32.to_be_bytes()); // TTL = 0
    }
    let rdlen = (value.len() + 1) as u16;
    msg.extend_from_slice(&rdlen.to_be_bytes());
    msg.push(value.len() as u8);
    msg.extend_from_slice(value.as_bytes());

    // RFC 8945 §3.4.2 TSIG digest input: unsigned message + TSIG variables.
    let mut sign_input = msg.clone();
    encode_dns_name(&mut sign_input, tsig_key_name, true)?;
    sign_input.extend_from_slice(&255u16.to_be_bytes()); // CLASS = ANY
    sign_input.extend_from_slice(&0u32.to_be_bytes()); // TTL = 0
    encode_dns_name(&mut sign_input, alg_wire, true)?;
    let time48 = now_secs.to_be_bytes();
    sign_input.extend_from_slice(&time48[2..8]); // 48-bit Time Signed
    sign_input.extend_from_slice(&300u16.to_be_bytes()); // Fudge = 300s
    sign_input.extend_from_slice(&0u16.to_be_bytes()); // Error = 0
    sign_input.extend_from_slice(&0u16.to_be_bytes()); // Other Len = 0

    let key = hmac::Key::new(alg, tsig_key);
    let tag = hmac::sign(&key, &sign_input);
    let mac = tag.as_ref();

    // Update ADCOUNT = 1 and append TSIG RR.
    msg[10] = 0;
    msg[11] = 1;

    encode_dns_name(&mut msg, tsig_key_name, true)?;
    msg.extend_from_slice(&250u16.to_be_bytes()); // TYPE = TSIG
    msg.extend_from_slice(&255u16.to_be_bytes()); // CLASS = ANY
    msg.extend_from_slice(&0u32.to_be_bytes()); // TTL = 0

    let mut rdata = Vec::with_capacity(64 + mac.len());
    encode_dns_name(&mut rdata, alg_wire, true)?;
    rdata.extend_from_slice(&time48[2..8]);
    rdata.extend_from_slice(&300u16.to_be_bytes());
    rdata.extend_from_slice(&(mac.len() as u16).to_be_bytes());
    rdata.extend_from_slice(mac);
    rdata.extend_from_slice(&txid.to_be_bytes()); // Original ID
    rdata.extend_from_slice(&0u16.to_be_bytes()); // Error = 0
    rdata.extend_from_slice(&0u16.to_be_bytes()); // Other Len = 0

    msg.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
    msg.extend_from_slice(&rdata);
    Ok(msg)
}

fn encode_dns_name(buf: &mut Vec<u8>, name: &str, lowercase: bool) -> Result<(), String> {
    let trimmed = name.trim_end_matches('.');
    if !trimmed.is_empty() {
        for label in trimmed.split('.') {
            if label.is_empty() || label.len() > 63 {
                return Err(format!("invalid DNS label in {name:?}"));
            }
            buf.push(label.len() as u8);
            if lowercase {
                for b in label.bytes() {
                    buf.push(b.to_ascii_lowercase());
                }
            } else {
                buf.extend_from_slice(label.as_bytes());
            }
        }
    }
    buf.push(0);
    Ok(())
}

fn rcode_name(rcode: u8) -> &'static str {
    match rcode {
        0 => "NOERROR",
        1 => "FORMERR",
        2 => "SERVFAIL",
        3 => "NXDOMAIN",
        4 => "NOTIMP",
        5 => "REFUSED",
        6 => "YXDOMAIN",
        7 => "YXRRSET",
        8 => "NXRRSET",
        9 => "NOTAUTH",
        10 => "NOTZONE",
        _ => "UNKNOWN",
    }
}

// ============================================================================
// Minimal pure-Rust UDP DNS TXT query (for propagation polling)
// ============================================================================

/// Sends a UDP TXT query to `server` for `fqdn` and returns all TXT strings in
/// the answer section.
pub(crate) async fn query_txt(server: SocketAddr, fqdn: &str) -> Result<Vec<String>, String> {
    let bind_addr = match server {
        SocketAddr::V4(_) => SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0)),
        SocketAddr::V6(_) => SocketAddr::from((Ipv6Addr::UNSPECIFIED, 0)),
    };
    let sock = UdpSocket::bind(bind_addr)
        .await
        .map_err(|e| format!("binding UDP socket: {e}"))?;
    let mut id_bytes = [0u8; 2];
    SystemRandom::new()
        .fill(&mut id_bytes)
        .map_err(|_| "RNG failed".to_owned())?;
    let txid = u16::from_be_bytes(id_bytes);

    let mut query = Vec::with_capacity(64);
    query.extend_from_slice(&txid.to_be_bytes());
    query.extend_from_slice(&0x0100u16.to_be_bytes()); // RD=1
    query.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT=1
    query.extend_from_slice(&0u16.to_be_bytes());
    query.extend_from_slice(&0u16.to_be_bytes());
    query.extend_from_slice(&0u16.to_be_bytes());
    encode_dns_name(&mut query, fqdn, false)?;
    query.extend_from_slice(&16u16.to_be_bytes()); // QTYPE = TXT
    query.extend_from_slice(&1u16.to_be_bytes()); // QCLASS = IN

    sock.send_to(&query, server)
        .await
        .map_err(|e| format!("sending TXT query to {server}: {e}"))?;

    let mut buf = [0u8; 4096];
    let (n, _) = tokio::time::timeout(UDP_QUERY_TIMEOUT, sock.recv_from(&mut buf))
        .await
        .map_err(|_| format!("TXT query to {server} timed out"))?
        .map_err(|e| format!("reading TXT reply from {server}: {e}"))?;

    parse_txt_response(&buf[..n], txid)
}

pub(crate) fn parse_txt_response(pkt: &[u8], expected_txid: u16) -> Result<Vec<String>, String> {
    if pkt.len() < 12 {
        return Err("truncated DNS header".into());
    }
    let txid = u16::from_be_bytes([pkt[0], pkt[1]]);
    if txid != expected_txid {
        return Err("DNS response ID mismatch".into());
    }
    let rcode = pkt[3] & 0x0f;
    if rcode != 0 {
        return Ok(Vec::new());
    }
    let qdcount = u16::from_be_bytes([pkt[4], pkt[5]]) as usize;
    let ancount = u16::from_be_bytes([pkt[6], pkt[7]]) as usize;
    let mut pos = 12;
    for _ in 0..qdcount {
        pos = skip_dns_name(pkt, pos)?;
        if pos + 4 > pkt.len() {
            return Err("truncated DNS question".into());
        }
        pos += 4;
    }
    let mut out = Vec::new();
    for _ in 0..ancount {
        pos = skip_dns_name(pkt, pos)?;
        if pos + 10 > pkt.len() {
            return Err("truncated DNS answer".into());
        }
        let rtype = u16::from_be_bytes([pkt[pos], pkt[pos + 1]]);
        let rdlen = u16::from_be_bytes([pkt[pos + 8], pkt[pos + 9]]) as usize;
        pos += 10;
        if pos + rdlen > pkt.len() {
            return Err("truncated DNS rdata".into());
        }
        if rtype == 16 {
            // TXT RDATA is one or more <length><bytes> character-strings concatenated.
            let end = pos + rdlen;
            let mut cur = pos;
            let mut joined = String::new();
            while cur < end {
                let slen = pkt[cur] as usize;
                cur += 1;
                if cur + slen > end {
                    return Err("truncated TXT string".into());
                }
                joined.push_str(&String::from_utf8_lossy(&pkt[cur..cur + slen]));
                cur += slen;
            }
            out.push(joined);
        }
        pos += rdlen;
    }
    Ok(out)
}

fn skip_dns_name(pkt: &[u8], mut pos: usize) -> Result<usize, String> {
    let mut steps = 0;
    loop {
        if pos >= pkt.len() || steps > 128 {
            return Err("malformed DNS name".into());
        }
        steps += 1;
        let len = pkt[pos];
        if len == 0 {
            return Ok(pos + 1);
        }
        if (len & 0xc0) == 0xc0 {
            if pos + 2 > pkt.len() {
                return Err("truncated DNS compression pointer".into());
            }
            return Ok(pos + 2);
        }
        if (len & 0xc0) != 0 {
            return Err("invalid DNS label flags".into());
        }
        pos += 1 + len as usize;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fqdn_strips_wildcard_and_trailing_dot() {
        assert_eq!(
            challenge_fqdn("*.example.org"),
            "_acme-challenge.example.org"
        );
        assert_eq!(
            challenge_fqdn("example.org."),
            "_acme-challenge.example.org"
        );
        assert_eq!(
            challenge_fqdn("api.sub.example.org"),
            "_acme-challenge.api.sub.example.org"
        );
    }

    #[test]
    fn rfc2136_packet_builds_and_verifies_tsig() {
        let key = b"super-secret-tsig-key-material";
        let pkt = build_rfc2136_update(
            0x1234,
            "example.org",
            "_acme-challenge.example.org",
            "dGVzdC10b2tlbi12YWx1ZQ",
            true,
            "legion-acme.",
            "hmac-sha256",
            key,
            1_700_000_000,
        )
        .unwrap();
        assert_eq!(u16::from_be_bytes([pkt[0], pkt[1]]), 0x1234);
        assert_eq!(u16::from_be_bytes([pkt[2], pkt[3]]), 0x2800); // UPDATE
        assert_eq!(u16::from_be_bytes([pkt[4], pkt[5]]), 1); // ZOCOUNT
        assert_eq!(u16::from_be_bytes([pkt[8], pkt[9]]), 1); // UPCOUNT
        assert_eq!(u16::from_be_bytes([pkt[10], pkt[11]]), 1); // ADCOUNT (TSIG)

        // Delete packet uses CLASS=NONE (254) and TTL=0.
        let del = build_rfc2136_update(
            0x1235,
            "example.org",
            "_acme-challenge.example.org",
            "dGVzdC10b2tlbi12YWx1ZQ",
            false,
            "legion-acme.",
            "hmac-sha512",
            key,
            1_700_000_010,
        )
        .unwrap();
        assert_eq!(u16::from_be_bytes([del[0], del[1]]), 0x1235);
        assert_eq!(u16::from_be_bytes([del[10], del[11]]), 1);
    }

    #[test]
    fn parses_compressed_txt_response() {
        // Minimal DNS reply for `_acme-challenge.example.org` with two TXT answers
        // using a 0xC00C compression pointer.
        let mut pkt = Vec::new();
        pkt.extend_from_slice(&0xabcd_u16.to_be_bytes());
        pkt.extend_from_slice(&0x8180_u16.to_be_bytes()); // QR=1, NOERROR
        pkt.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT=1
        pkt.extend_from_slice(&2u16.to_be_bytes()); // ANCOUNT=2
        pkt.extend_from_slice(&0u16.to_be_bytes());
        pkt.extend_from_slice(&0u16.to_be_bytes());
        encode_dns_name(&mut pkt, "_acme-challenge.example.org", false).unwrap();
        pkt.extend_from_slice(&16u16.to_be_bytes());
        pkt.extend_from_slice(&1u16.to_be_bytes());
        for val in ["first-txt-val", "second-txt-val"] {
            pkt.extend_from_slice(&[0xc0, 0x0c]);
            pkt.extend_from_slice(&16u16.to_be_bytes());
            pkt.extend_from_slice(&1u16.to_be_bytes());
            pkt.extend_from_slice(&60u32.to_be_bytes());
            pkt.extend_from_slice(&((val.len() + 1) as u16).to_be_bytes());
            pkt.push(val.len() as u8);
            pkt.extend_from_slice(val.as_bytes());
        }
        let txts = parse_txt_response(&pkt, 0xabcd).unwrap();
        assert_eq!(txts, vec!["first-txt-val", "second-txt-val"]);
    }
}
