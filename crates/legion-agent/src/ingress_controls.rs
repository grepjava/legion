//! Ingress traffic controls (DESIGN.md §5.8): smooth weighted round-robin
//! backend selection, header/cookie canary matching, bounded per-IP / per-route
//! token-bucket rate limiting, custom response headers, and CORS enforcement.

use std::collections::HashMap;
use std::net::IpAddr;
use std::time::{Duration, Instant};

use hyper::header::{HeaderMap, HeaderName, HeaderValue};
use legion_api::route::{
    RateLimitKey, RouteBackend, RouteCors, RouteHeaders, RouteMatch, RouteRateLimit,
};

/// Maximum concurrent token buckets tracked per ingress proxy instance.
const MAX_RATE_LIMIT_BUCKETS: usize = 16_384;

/// Maximum per-route SWRR entries cached per ingress proxy instance.
const MAX_WEIGHT_STATES: usize = 4_096;

struct WeightedState {
    weights: Vec<u32>,
    current: Vec<i64>,
}

/// GCD-reduced smooth weighted round-robin picker per `(namespace, route)`.
#[derive(Default)]
pub(crate) struct WeightedPicker {
    states: HashMap<(String, String), WeightedState>,
}

impl WeightedPicker {
    /// Picks one backend from `active` (all entries must have `weight > 0`)
    /// with exact long-term ratios and minimal burstiness.
    pub(crate) fn pick<'a>(
        &mut self,
        namespace: &str,
        name: &str,
        active: &[&'a RouteBackend],
    ) -> &'a RouteBackend {
        if active.len() == 1 {
            return active[0];
        }
        let g = active.iter().map(|b| b.weight).fold(0u32, gcd).max(1);
        let reduced: Vec<u32> = active.iter().map(|b| b.weight / g).collect();
        let total: i64 = reduced.iter().map(|&w| i64::from(w)).sum();
        let key = (namespace.to_owned(), name.to_owned());
        if !self.states.contains_key(&key) && self.states.len() >= MAX_WEIGHT_STATES {
            self.states.clear();
        }
        let state = self.states.entry(key).or_insert_with(|| WeightedState {
            weights: reduced.clone(),
            current: vec![0; reduced.len()],
        });
        if state.weights != reduced {
            state.weights = reduced.clone();
            state.current = vec![0; reduced.len()];
        }
        let mut best = 0usize;
        let mut best_val = i64::MIN;
        for (i, &w) in reduced.iter().enumerate() {
            state.current[i] += i64::from(w);
            if state.current[i] > best_val {
                best_val = state.current[i];
                best = i;
            }
        }
        state.current[best] -= total;
        active[best]
    }
}

struct RateBucket {
    tokens: f64,
    last: Instant,
    rps: u32,
    burst: u32,
}

/// Memory-bounded token-bucket rate limiter keyed by `(ns, route, Option<IpAddr>)`.
pub(crate) struct RateLimiter {
    buckets: HashMap<(String, String, Option<IpAddr>), RateBucket>,
    last_sweep: Instant,
}

impl RateLimiter {
    pub(crate) fn new() -> Self {
        Self {
            buckets: HashMap::new(),
            last_sweep: Instant::now(),
        }
    }

    /// Consumes one token for `(namespace, name, client_ip)` under `cfg`, or
    /// returns `Err(retry_after_secs)` when the bucket is empty.
    pub(crate) fn check(
        &mut self,
        namespace: &str,
        name: &str,
        client_ip: IpAddr,
        cfg: &RouteRateLimit,
        now: Instant,
    ) -> Result<(), u64> {
        let rps = cfg.requests_per_second.max(1);
        let burst = cfg.burst.unwrap_or(rps).max(1);
        let capacity = f64::from(burst);

        if now.saturating_duration_since(self.last_sweep) >= Duration::from_secs(30)
            || self.buckets.len() >= MAX_RATE_LIMIT_BUCKETS
        {
            self.sweep(now);
        }

        let scope = match cfg.by {
            RateLimitKey::ClientIp => Some(client_ip),
            RateLimitKey::Route => None,
        };
        let key = (namespace.to_owned(), name.to_owned(), scope);
        if !self.buckets.contains_key(&key) && self.buckets.len() >= MAX_RATE_LIMIT_BUCKETS {
            self.evict_oldest();
        }
        let bucket = self.buckets.entry(key).or_insert(RateBucket {
            tokens: capacity,
            last: now,
            rps,
            burst,
        });
        if bucket.rps != rps || bucket.burst != burst {
            bucket.tokens = capacity;
            bucket.last = now;
            bucket.rps = rps;
            bucket.burst = burst;
        } else {
            let elapsed = now.saturating_duration_since(bucket.last).as_secs_f64();
            bucket.tokens = (bucket.tokens + elapsed * f64::from(rps)).min(capacity);
            bucket.last = now;
        }
        if bucket.tokens >= 1.0 {
            bucket.tokens -= 1.0;
            Ok(())
        } else {
            let wait = ((1.0 - bucket.tokens) / f64::from(rps)).ceil().max(1.0) as u64;
            Err(wait)
        }
    }

    fn sweep(&mut self, now: Instant) {
        self.last_sweep = now;
        self.buckets.retain(|_, b| {
            let ttl_secs = ((2 * u64::from(b.burst)) / u64::from(b.rps.max(1))).max(60);
            now.saturating_duration_since(b.last) < Duration::from_secs(ttl_secs)
        });
    }

    fn evict_oldest(&mut self) {
        let drop_n = (self.buckets.len() / 8).max(1);
        let mut by_age: Vec<_> = self
            .buckets
            .iter()
            .map(|(k, b)| (b.last, k.clone()))
            .collect();
        by_age.sort_unstable_by_key(|(at, _)| *at);
        for (_, k) in by_age.into_iter().take(drop_n) {
            self.buckets.remove(&k);
        }
    }
}

fn gcd(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a
}

/// Evaluates whether all header and cookie conditions in `rule` match `headers`.
pub(crate) fn match_rule_applies(rule: &RouteMatch, headers: &HeaderMap) -> bool {
    for (name, expected) in &rule.headers {
        let matched = headers
            .get_all(name.as_str())
            .iter()
            .any(|v| v.to_str().ok() == Some(expected.as_str()));
        if !matched {
            return false;
        }
    }
    if !rule.cookies.is_empty() {
        let mut cookies = Vec::new();
        for hv in headers.get_all(hyper::header::COOKIE) {
            if let Ok(raw) = hv.to_str() {
                for pair in raw.split(';') {
                    if let Some((k, v)) = pair.split_once('=') {
                        cookies.push((k.trim(), v.trim()));
                    }
                }
            }
        }
        for (name, expected) in &rule.cookies {
            if !cookies
                .iter()
                .any(|(k, v)| *k == name.as_str() && *v == expected.as_str())
            {
                return false;
            }
        }
    }
    true
}

pub(crate) fn apply_route_headers(headers: &mut HeaderMap, cfg: Option<&RouteHeaders>) {
    let Some(cfg) = cfg else {
        return;
    };
    for name in &cfg.response_remove {
        headers.remove(name.as_str());
    }
    for (name, value) in &cfg.response_set {
        if let (Ok(hn), Ok(hv)) = (
            HeaderName::from_bytes(name.as_bytes()),
            HeaderValue::from_str(value),
        ) {
            headers.insert(hn, hv);
        }
    }
}

pub(crate) fn cors_origin_allowed(cors: &RouteCors, origin: &str) -> bool {
    cors.allow_origins.iter().any(|o| o == "*" || o == origin)
}

fn append_vary_origin(headers: &mut HeaderMap) {
    let already = headers
        .get_all(hyper::header::VARY)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|tok| tok.trim().eq_ignore_ascii_case("origin"));
    if !already {
        headers.append(hyper::header::VARY, HeaderValue::from_static("Origin"));
    }
}

pub(crate) fn apply_cors_response(headers: &mut HeaderMap, cors: &RouteCors, origin: &str) {
    if !cors_origin_allowed(cors, origin) {
        return;
    }
    let wildcard = cors.allow_origins.iter().any(|o| o == "*") && !cors.allow_credentials;
    let allow = if wildcard { "*" } else { origin };
    if let Ok(v) = HeaderValue::from_str(allow) {
        headers.insert(hyper::header::ACCESS_CONTROL_ALLOW_ORIGIN, v);
    }
    if !wildcard {
        append_vary_origin(headers);
    }
    if cors.allow_credentials {
        headers.insert(
            hyper::header::ACCESS_CONTROL_ALLOW_CREDENTIALS,
            HeaderValue::from_static("true"),
        );
    }
    if !cors.expose_headers.is_empty()
        && let Ok(v) = HeaderValue::from_str(&cors.expose_headers.join(", "))
    {
        headers.insert(hyper::header::ACCESS_CONTROL_EXPOSE_HEADERS, v);
    }
}

pub(crate) fn apply_cors_preflight(
    headers: &mut HeaderMap,
    cors: &RouteCors,
    origin: &str,
    req_headers: Option<&HeaderValue>,
) {
    apply_cors_response(headers, cors, origin);
    let methods = if cors.allow_methods.is_empty() {
        "GET, POST, PUT, PATCH, DELETE, HEAD, OPTIONS".to_owned()
    } else {
        cors.allow_methods.join(", ")
    };
    if let Ok(v) = HeaderValue::from_str(&methods) {
        headers.insert(hyper::header::ACCESS_CONTROL_ALLOW_METHODS, v);
    }
    if !cors.allow_headers.is_empty() {
        if cors.allow_headers.iter().any(|h| h == "*") {
            if cors.allow_credentials {
                if let Some(req_h) = req_headers {
                    headers.insert(hyper::header::ACCESS_CONTROL_ALLOW_HEADERS, req_h.clone());
                }
            } else {
                headers.insert(
                    hyper::header::ACCESS_CONTROL_ALLOW_HEADERS,
                    HeaderValue::from_static("*"),
                );
            }
        } else if let Ok(v) = HeaderValue::from_str(&cors.allow_headers.join(", ")) {
            headers.insert(hyper::header::ACCESS_CONTROL_ALLOW_HEADERS, v);
        }
    }
    if let Some(age) = cors.max_age_seconds
        && let Ok(v) = HeaderValue::from_str(&age.to_string())
    {
        headers.insert(hyper::header::ACCESS_CONTROL_MAX_AGE, v);
    }
}

pub(crate) fn apply_response_controls(
    headers: &mut HeaderMap,
    route_headers: Option<&RouteHeaders>,
    cors: Option<&RouteCors>,
    origin: Option<&str>,
) {
    apply_route_headers(headers, route_headers);
    if let (Some(cors), Some(orig)) = (cors, origin) {
        apply_cors_response(headers, cors, orig);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    #[test]
    fn swrr_hits_exact_ratios_without_clumping() {
        let mut picker = WeightedPicker::default();
        let b1 = RouteBackend {
            service: "v1".into(),
            port: None,
            weight: 80,
        };
        let b2 = RouteBackend {
            service: "v2".into(),
            port: None,
            weight: 20,
        };
        let active = [&b1, &b2];
        let mut counts = HashMap::new();
        for _ in 0..20 {
            let picked = picker.pick("shop", "web", &active);
            *counts.entry(picked.service.clone()).or_insert(0usize) += 1;
        }
        assert_eq!(counts["v1"], 16);
        assert_eq!(counts["v2"], 4);
    }

    #[test]
    fn rate_limiter_enforces_burst_refills_and_scopes_by_ip_or_route() {
        let mut rl = RateLimiter::new();
        let ip1 = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1));
        let ip2 = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 2));
        let cfg_ip = RouteRateLimit {
            requests_per_second: 2,
            burst: Some(2),
            by: RateLimitKey::ClientIp,
        };
        let t0 = Instant::now();
        assert!(rl.check("shop", "api", ip1, &cfg_ip, t0).is_ok());
        assert!(rl.check("shop", "api", ip1, &cfg_ip, t0).is_ok());
        assert_eq!(rl.check("shop", "api", ip1, &cfg_ip, t0), Err(1));
        // Second IP has its own bucket.
        assert!(rl.check("shop", "api", ip2, &cfg_ip, t0).is_ok());
        // After 500ms at 2 rps, 1 token has refilled.
        let t1 = t0 + Duration::from_millis(500);
        assert!(rl.check("shop", "api", ip1, &cfg_ip, t1).is_ok());
        assert!(rl.check("shop", "api", ip1, &cfg_ip, t1).is_err());

        // Per-route bucket is shared across IPs.
        let cfg_route = RouteRateLimit {
            requests_per_second: 1,
            burst: Some(1),
            by: RateLimitKey::Route,
        };
        assert!(rl.check("shop", "shared", ip1, &cfg_route, t0).is_ok());
        assert!(rl.check("shop", "shared", ip2, &cfg_route, t0).is_err());
    }
}
