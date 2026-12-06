//! Per-service ingress traffic metrics and scale-to-zero wake coordination
//! (DESIGN.md §6.13).
//!
//! One [`IngressMetrics`] and one [`WakeCoordinator`] are shared across the
//! node's HTTP and HTTPS ingress proxies so request rates, concurrent in-flight
//! requests, latency histograms, and wake queues aggregate across both
//! listeners.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use legion_api::dispatch::{
    Endpoints, LATENCY_BUCKET_COUNT, ScaleToZeroEndpoint, ServiceIngressMetrics, latency_bucket,
};
use tokio::sync::watch;

/// Sliding window for RPS and p95 latency aggregation (seconds).
const WINDOW_SECS: usize = 5;

/// Entries with zero in-flight requests and no traffic for longer than this
/// are evicted from [`IngressMetrics`].
const IDLE_EVICT: Duration = Duration::from_secs(10);

/// Upper bound on distinct `(namespace, service)` entries tracked in memory.
const MAX_TRACKED_SERVICES: usize = 4_096;

/// Minimum interval between coalesced `Dispatcher.WakeService` RPCs for the
/// same `(namespace, service)`.
const WAKE_COALESCE: Duration = Duration::from_secs(1);

/// How often a waiting request re-triggers a coalesced wake while waiting for
/// endpoints (recovers transparently across leader elections).
const WAKE_RETRY: Duration = Duration::from_secs(2);

#[derive(Clone, Copy)]
struct WindowBucket {
    /// Seconds since [`IngressMetrics::origin`]; `u64::MAX` means unused.
    sec: u64,
    requests: u64,
    latency_buckets: [u64; LATENCY_BUCKET_COUNT],
}

impl Default for WindowBucket {
    fn default() -> Self {
        Self {
            sec: u64::MAX,
            requests: 0,
            latency_buckets: [0; LATENCY_BUCKET_COUNT],
        }
    }
}

struct SlidingWindow {
    buckets: [WindowBucket; WINDOW_SECS],
    /// Earliest second in the current contiguous traffic burst (for instant
    /// ramp-up RPS reporting before a full 5-second window has elapsed).
    first_seen_sec: Option<u64>,
    last_seen: Instant,
}

impl SlidingWindow {
    fn new(now: Instant) -> Self {
        Self {
            buckets: [WindowBucket::default(); WINDOW_SECS],
            first_seen_sec: None,
            last_seen: now,
        }
    }

    fn slot_mut(&mut self, sec: u64) -> &mut WindowBucket {
        let idx = (sec as usize) % WINDOW_SECS;
        let b = &mut self.buckets[idx];
        if b.sec != sec {
            *b = WindowBucket {
                sec,
                requests: 0,
                latency_buckets: [0; LATENCY_BUCKET_COUNT],
            };
        }
        b
    }

    fn has_active_bucket(&self, now_sec: u64) -> bool {
        self.buckets.iter().any(|b| {
            b.sec != u64::MAX
                && now_sec >= b.sec
                && now_sec - b.sec < WINDOW_SECS as u64
                && b.requests > 0
        })
    }

    fn record_arrival(&mut self, now: Instant, now_sec: u64) {
        if !self.has_active_bucket(now_sec) || self.first_seen_sec.is_none() {
            self.first_seen_sec = Some(now_sec);
        }
        self.last_seen = now;
        let b = self.slot_mut(now_sec);
        b.requests = b.requests.saturating_add(1);
    }

    fn record_latency(&mut self, now: Instant, now_sec: u64, latency_ms: u64) {
        self.last_seen = now;
        let bucket_idx = latency_bucket(latency_ms);
        let b = self.slot_mut(now_sec);
        b.latency_buckets[bucket_idx] = b.latency_buckets[bucket_idx].saturating_add(1);
    }

    fn summarize(&mut self, now_sec: u64) -> (f64, [u64; LATENCY_BUCKET_COUNT], u64) {
        let mut total_reqs = 0u64;
        let mut hist = [0u64; LATENCY_BUCKET_COUNT];
        for b in &mut self.buckets {
            if b.sec != u64::MAX && now_sec >= b.sec && now_sec - b.sec < WINDOW_SECS as u64 {
                total_reqs = total_reqs.saturating_add(b.requests);
                for (dst, src) in hist.iter_mut().zip(b.latency_buckets.iter()) {
                    *dst = dst.saturating_add(*src);
                }
            } else {
                *b = WindowBucket::default();
            }
        }
        if total_reqs == 0 {
            self.first_seen_sec = None;
            return (0.0, hist, 0);
        }
        let span = self
            .first_seen_sec
            .map(|first| now_sec.saturating_sub(first) + 1)
            .unwrap_or(WINDOW_SECS as u64)
            .clamp(1, WINDOW_SECS as u64);
        let rps = total_reqs as f64 / span as f64;
        (rps, hist, total_reqs)
    }
}

struct ServiceEntry {
    in_flight: AtomicU32,
    window: Mutex<SlidingWindow>,
}

/// Shared per-node HTTP/HTTPS ingress traffic collector.
pub struct IngressMetrics {
    origin: Instant,
    services: Mutex<HashMap<(String, String), Arc<ServiceEntry>>>,
}

impl Default for IngressMetrics {
    fn default() -> Self {
        Self::new()
    }
}

impl IngressMetrics {
    pub fn new() -> Self {
        Self::with_origin(Instant::now())
    }

    fn with_origin(origin: Instant) -> Self {
        Self {
            origin,
            services: Mutex::new(HashMap::new()),
        }
    }

    /// Records the arrival of a request routed to `namespace/service` and
    /// increments its concurrent in-flight counter until the returned
    /// [`RequestGuard`] is dropped.
    pub fn begin_request(&self, namespace: &str, service: &str) -> RequestGuard {
        self.begin_request_at(namespace, service, Instant::now())
    }

    fn begin_request_at(&self, namespace: &str, service: &str, now: Instant) -> RequestGuard {
        let now_sec = now.saturating_duration_since(self.origin).as_secs();
        let entry = {
            let mut map = self.services.lock().unwrap_or_else(|e| e.into_inner());
            let key = (namespace.to_owned(), service.to_owned());
            if let Some(existing) = map.get(&key) {
                existing.clone()
            } else {
                if map.len() >= MAX_TRACKED_SERVICES {
                    map.retain(|_, e| {
                        e.in_flight.load(Ordering::Relaxed) > 0
                            || now.saturating_duration_since(
                                e.window.lock().unwrap_or_else(|x| x.into_inner()).last_seen,
                            ) < IDLE_EVICT
                    });
                }
                let e = Arc::new(ServiceEntry {
                    in_flight: AtomicU32::new(0),
                    window: Mutex::new(SlidingWindow::new(now)),
                });
                if map.len() < MAX_TRACKED_SERVICES {
                    map.insert(key, e.clone());
                }
                e
            }
        };
        entry.in_flight.fetch_add(1, Ordering::Relaxed);
        entry
            .window
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .record_arrival(now, now_sec);
        RequestGuard {
            entry,
            origin: self.origin,
            latency_start: now,
            record_latency: false,
        }
    }

    /// Produces the current per-service ingress metrics for the node's next
    /// heartbeat and prunes idle entries.
    pub fn snapshot(&self) -> Vec<ServiceIngressMetrics> {
        self.snapshot_at(Instant::now())
    }

    fn snapshot_at(&self, now: Instant) -> Vec<ServiceIngressMetrics> {
        let now_sec = now.saturating_duration_since(self.origin).as_secs();
        let mut map = self.services.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::new();
        map.retain(|(ns, svc), entry| {
            let in_flight = entry.in_flight.load(Ordering::Relaxed);
            let mut win = entry.window.lock().unwrap_or_else(|e| e.into_inner());
            let (rps, latency_buckets, total_reqs) = win.summarize(now_sec);
            if total_reqs > 0 || in_flight > 0 {
                out.push(ServiceIngressMetrics {
                    namespace: ns.clone(),
                    service: svc.clone(),
                    rps,
                    in_flight,
                    latency_buckets,
                });
                true
            } else {
                now.saturating_duration_since(win.last_seen) < IDLE_EVICT
            }
        });
        out
    }
}

/// RAII guard for a single routed HTTP request. Decrements `in_flight` on drop
/// and optionally records backend response latency when marked forwarded.
pub struct RequestGuard {
    entry: Arc<ServiceEntry>,
    origin: Instant,
    latency_start: Instant,
    record_latency: bool,
}

impl RequestGuard {
    /// Resets the latency measurement origin (e.g., right after waking a
    /// scaled-to-zero service so cold-start boot time does not pollute backend
    /// `p95Latency` autoscaling).
    pub fn reset_latency_timer(&mut self) {
        self.latency_start = Instant::now();
    }

    /// Records backend response latency right now (at response headers).
    pub fn record_response(&mut self) {
        self.record_response_at(Instant::now());
    }

    fn record_response_at(&mut self, now: Instant) {
        if self.record_latency {
            return;
        }
        self.record_latency = true;
        let ms = now
            .saturating_duration_since(self.latency_start)
            .as_millis() as u64;
        let now_sec = now.saturating_duration_since(self.origin).as_secs();
        self.entry
            .window
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .record_latency(now, now_sec, ms);
    }
}

impl Drop for RequestGuard {
    fn drop(&mut self) {
        self.entry.in_flight.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Callback invoked by [`WakeCoordinator`] to ask the cluster leader to wake a
/// scaled-to-zero Service (`(namespace, service) -> Result<waking, error>`).
pub type WakeFn = Arc<
    dyn Fn(String, String) -> Pin<Box<dyn Future<Output = Result<bool, String>> + Send>>
        + Send
        + Sync,
>;

/// Failure reason when holding a request for a scaled-to-zero Service.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WakeError {
    /// Per-node `maxWakeQueue` capacity is exhausted -> `503` + `Retry-After: 1`.
    QueueFull,
    /// Service cannot be woken (stopped, paused, deleted, or scale-to-zero disabled) -> `503`.
    CannotWake,
    /// No ready endpoint appeared before `wakeTimeout` -> `504`.
    Timeout,
}

struct WakeState {
    queued: AtomicU32,
    last_wake: Mutex<Option<Instant>>,
}

struct WakeQueueGuard {
    state: Arc<WakeState>,
}

impl Drop for WakeQueueGuard {
    fn drop(&mut self) {
        self.state.queued.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Coordinates per-service bounded wake queues and coalesced `WakeService`
/// RPCs across HTTP and HTTPS ingress proxies.
pub struct WakeCoordinator {
    wake_fn: WakeFn,
    states: Mutex<HashMap<(String, String), Arc<WakeState>>>,
}

impl WakeCoordinator {
    pub fn new(wake_fn: WakeFn) -> Self {
        Self {
            wake_fn,
            states: Mutex::new(HashMap::new()),
        }
    }

    fn state(&self, namespace: &str, service: &str) -> Arc<WakeState> {
        let mut map = self.states.lock().unwrap_or_else(|e| e.into_inner());
        let key = (namespace.to_owned(), service.to_owned());
        if let Some(existing) = map.get(&key) {
            return existing.clone();
        }
        if map.len() >= MAX_TRACKED_SERVICES {
            map.retain(|_, s| s.queued.load(Ordering::Relaxed) > 0);
        }
        let s = Arc::new(WakeState {
            queued: AtomicU32::new(0),
            last_wake: Mutex::new(None),
        });
        if map.len() < MAX_TRACKED_SERVICES {
            map.insert(key, s.clone());
        }
        s
    }

    fn acquire_slot(state: &Arc<WakeState>, max: u32) -> Option<WakeQueueGuard> {
        let mut cur = state.queued.load(Ordering::Relaxed);
        loop {
            if cur >= max {
                return None;
            }
            match state.queued.compare_exchange_weak(
                cur,
                cur + 1,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => {
                    return Some(WakeQueueGuard {
                        state: state.clone(),
                    });
                }
                Err(actual) => cur = actual,
            }
        }
    }

    fn should_send_wake(state: &WakeState, now: Instant) -> bool {
        let mut last = state.last_wake.lock().unwrap_or_else(|e| e.into_inner());
        if last.is_none_or(|t| now.saturating_duration_since(t) >= WAKE_COALESCE) {
            *last = Some(now);
            true
        } else {
            false
        }
    }

    fn reset_wake_throttle(state: &WakeState) {
        *state.last_wake.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// Holds an incoming request while waking `namespace/service` from zero
    /// replicas, returning the wake deadline once at least one ready endpoint
    /// appears in `endpoints`.
    pub async fn wait_for_ready(
        &self,
        namespace: &str,
        service: &str,
        cfg: &ScaleToZeroEndpoint,
        endpoints: &mut watch::Receiver<Endpoints>,
    ) -> Result<Instant, WakeError> {
        let state = self.state(namespace, service);
        let _guard = Self::acquire_slot(&state, cfg.max_wake_queue).ok_or(WakeError::QueueFull)?;
        let deadline =
            Instant::now() + Duration::from_millis(cfg.wake_timeout_ms.max(100));

        // Check once before firing an RPC in case endpoints updated concurrently.
        match check_endpoint(endpoints, namespace, service) {
            EndpointCheck::Ready => return Ok(deadline),
            EndpointCheck::Gone => return Err(WakeError::CannotWake),
            EndpointCheck::StillZero => {}
        }

        // Initial coalesced wake RPC.
        if Self::should_send_wake(&state, Instant::now()) {
            let fut = (self.wake_fn)(namespace.to_owned(), service.to_owned());
            let rem = deadline.saturating_duration_since(Instant::now());
            match tokio::time::timeout(rem, fut).await {
                Ok(Ok(true)) => {}
                Ok(Ok(false)) => {
                    Self::reset_wake_throttle(&state);
                    return Err(WakeError::CannotWake);
                }
                Ok(Err(e)) => {
                    tracing::debug!(namespace, service, "wake_service RPC failed: {e}");
                    Self::reset_wake_throttle(&state);
                }
                Err(_) => return Err(WakeError::Timeout),
            }
        }

        loop {
            match check_endpoint(endpoints, namespace, service) {
                EndpointCheck::Ready => return Ok(deadline),
                EndpointCheck::Gone => return Err(WakeError::CannotWake),
                EndpointCheck::StillZero => {}
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(WakeError::Timeout);
            }
            let wake_deadline = tokio::time::Instant::from_std(deadline);
            tokio::select! {
                changed = endpoints.changed() => {
                    if changed.is_err() {
                        return Err(WakeError::CannotWake);
                    }
                }
                _ = tokio::time::sleep_until(wake_deadline) => {
                    return Err(WakeError::Timeout);
                }
                _ = tokio::time::sleep(WAKE_RETRY) => {
                    if Self::should_send_wake(&state, Instant::now()) {
                        let fut = (self.wake_fn)(namespace.to_owned(), service.to_owned());
                        let rem = deadline.saturating_duration_since(Instant::now());
                        match tokio::time::timeout(rem, fut).await {
                            Ok(Ok(true)) => {}
                            Ok(Ok(false)) => {
                                Self::reset_wake_throttle(&state);
                                return Err(WakeError::CannotWake);
                            }
                            Ok(Err(e)) => {
                                tracing::debug!(namespace, service, "wake_service retry failed: {e}");
                                Self::reset_wake_throttle(&state);
                            }
                            Err(_) => return Err(WakeError::Timeout),
                        }
                    }
                }
            }
        }
    }
}

enum EndpointCheck {
    Ready,
    StillZero,
    Gone,
}

fn check_endpoint(
    endpoints: &mut watch::Receiver<Endpoints>,
    namespace: &str,
    service: &str,
) -> EndpointCheck {
    let eps = endpoints.borrow_and_update();
    let Some(s) = eps
        .iter()
        .find(|s| !s.job && s.namespace == namespace && s.name == service)
    else {
        return EndpointCheck::Gone;
    };
    if !s.ready.is_empty() {
        EndpointCheck::Ready
    } else if s.scale_to_zero.is_some() {
        EndpointCheck::StillZero
    } else {
        EndpointCheck::Gone
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use legion_api::dispatch::{ServiceEndpoints, p95_from_buckets};
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn ingress_metrics_rps_inflight_p95_and_eviction() {
        let origin = Instant::now();
        let m = IngressMetrics::with_origin(origin);

        // 10 requests in second 0, 2 still in flight.
        let mut guards = Vec::new();
        for i in 0..10 {
            let mut g = m.begin_request_at("shop", "web", origin + Duration::from_millis(i * 50));
            if i < 8 {
                let lat = if i == 7 { 220 } else { 15 };
                g.record_response_at(origin + Duration::from_millis(i * 50 + lat));
                drop(g);
            } else {
                guards.push(g);
            }
        }
        let snap = m.snapshot_at(origin + Duration::from_millis(900));
        assert_eq!(snap.len(), 1);
        assert_eq!(snap[0].namespace, "shop");
        assert_eq!(snap[0].service, "web");
        // Instant ramp: 10 requests in 1s span -> 10.0 RPS.
        assert!((snap[0].rps - 10.0).abs() < 0.01);
        assert_eq!(snap[0].in_flight, 2);
        // 7 samples at 15ms (bucket 25) + 1 sample at 220ms (bucket 250) -> p95 = 250ms.
        assert_eq!(p95_from_buckets(&snap[0].latency_buckets), Some(350));

        // 10 more requests in second 1 -> 20 requests over 2s span -> 10.0 RPS.
        for i in 0..10 {
            let mut g =
                m.begin_request_at("shop", "web", origin + Duration::from_millis(1000 + i * 50));
            g.record_response_at(origin + Duration::from_millis(1000 + i * 50 + 10));
        }
        drop(guards);
        let snap2 = m.snapshot_at(origin + Duration::from_millis(1900));
        assert!((snap2[0].rps - 10.0).abs() < 0.01);
        assert_eq!(snap2[0].in_flight, 0);

        // After 5 seconds of silence, window drops to empty (not emitted).
        let snap_idle = m.snapshot_at(origin + Duration::from_secs(7));
        assert!(snap_idle.is_empty());

        // After IDLE_EVICT (10s), internal entry is pruned.
        let _ = m.snapshot_at(origin + Duration::from_secs(15));
        assert!(m.services.lock().unwrap().is_empty());
    }

    fn zero_endpoint(
        cfg: Option<ScaleToZeroEndpoint>,
        ready: Vec<std::net::Ipv4Addr>,
    ) -> Endpoints {
        vec![ServiceEndpoints {
            namespace: "shop".into(),
            name: "api".into(),
            uid: "u1".into(),
            labels: Default::default(),
            vip: None,
            ports: Vec::new(),
            ready,
            alive: Vec::new(),
            ordinals: Default::default(),
            job: false,
            load_balancer: None,
            scale_to_zero: cfg,
        }]
    }

    #[tokio::test]
    async fn wake_coordinator_coalesces_wakes_and_releases_on_ready() {
        let calls = Arc::new(AtomicUsize::new(0));
        let c2 = calls.clone();
        let coord = Arc::new(WakeCoordinator::new(Arc::new(move |_ns, _svc| {
            let c = c2.clone();
            Box::pin(async move {
                c.fetch_add(1, Ordering::SeqCst);
                Ok(true)
            })
        })));
        let cfg = ScaleToZeroEndpoint {
            wake_timeout_ms: 5_000,
            max_wake_queue: 4,
        };
        let (tx, rx) = watch::channel(zero_endpoint(Some(cfg), Vec::new()));

        let mut tasks = Vec::new();
        for _ in 0..4 {
            let coord = coord.clone();
            let mut rx = rx.clone();
            tasks.push(tokio::spawn(async move {
                coord.wait_for_ready("shop", "api", &cfg, &mut rx).await
            }));
        }
        // Let all 4 enter the queue, then check that a 5th overflows with QueueFull.
        tokio::time::sleep(Duration::from_millis(50)).await;
        let mut rx_extra = rx.clone();
        assert_eq!(
            coord
                .wait_for_ready("shop", "api", &cfg, &mut rx_extra)
                .await,
            Err(WakeError::QueueFull)
        );
        // Only ONE coalesced wake RPC was issued for all 4 waiting requests!
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Publish a ready endpoint -> all 4 waiters succeed.
        tx.send_replace(zero_endpoint(Some(cfg), vec![[10, 200, 0, 2].into()]));
        for t in tasks {
            assert!(t.await.unwrap().is_ok());
        }
    }

    #[tokio::test]
    async fn wake_coordinator_timeout_and_cannot_wake() {
        // 1. Timeout when no endpoint becomes ready.
        let coord = WakeCoordinator::new(Arc::new(|_, _| Box::pin(async { Ok(true) })));
        let cfg = ScaleToZeroEndpoint {
            wake_timeout_ms: 500,
            max_wake_queue: 8,
        };
        let (_tx, mut rx) = watch::channel(zero_endpoint(Some(cfg), Vec::new()));
        assert_eq!(
            coord.wait_for_ready("shop", "api", &cfg, &mut rx).await,
            Err(WakeError::Timeout)
        );

        // 2. Immediate CannotWake when wake_fn returns Ok(false).
        let coord2 = WakeCoordinator::new(Arc::new(|_, _| Box::pin(async { Ok(false) })));
        assert_eq!(
            coord2.wait_for_ready("shop", "api", &cfg, &mut rx).await,
            Err(WakeError::CannotWake)
        );
    }
}
