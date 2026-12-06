//! Off-node structured JSON log shipping for protocol-10 agents (DESIGN.md §6.15).
//!
//! Tails active containers asynchronously via [`Runtime::logs`] without ever
//! interposing on jail stdout/stderr pipes, buffers lines in a strict two-tier
//! bounded ring (in-memory FIFO + optional on-disk spill segments), and ships
//! structured JSON batches to Loki, OpenTelemetry (OTLP/HTTP), S3, or RFC 5424
//! syslog with capped exponential backoff. An unreachable or slow receiver
//! never stalls a jail, `legion logs`, or exhausts node memory/disk.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use futures::StreamExt;
use legion_api::dispatch::{Assignments, LogSinks};
use legion_api::logsink::{
    LogRecord, LogSinkReport, NodeLogSinkStatus, ResolvedDestination, ResolvedLogSink,
    SyslogFacility, SyslogProtocol,
};
use tokio::io::AsyncWriteExt;
use tokio::sync::{Notify, watch};
use tokio::task::JoinHandle;
use tokio_rustls::rustls::pki_types::ServerName;

use crate::pod::{LABEL_CONTAINER, LABEL_NODE, LABEL_ROLE, LABEL_TASK, Role};
use crate::runtime::{Output, Runtime};

/// Base and maximum exponential backoff when a destination is unreachable.
const BACKOFF_INITIAL: Duration = Duration::from_secs(1);
const BACKOFF_MAX: Duration = Duration::from_secs(30);
/// Network connect & request timeout per batch attempt.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// How often the collector reconciles running containers against active sinks.
const CONTAINER_POLL: Duration = Duration::from_millis(500);
/// Maximum UDP syslog datagram payload (safe under IPv4 65507 limit).
const MAX_UDP_SYSLOG_BYTES: usize = 60_000;

/// Thread-safe snapshot store of per-sink delivery stats, read by heartbeats.
#[derive(Default)]
pub(crate) struct LogSinkStats {
    inner: Mutex<BTreeMap<(String, String), NodeLogSinkStatus>>,
}

impl LogSinkStats {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn update(&self, namespace: &str, name: &str, status: NodeLogSinkStatus) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.insert((namespace.to_owned(), name.to_owned()), status);
    }

    pub(crate) fn remove(&self, namespace: &str, name: &str) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.remove(&(namespace.to_owned(), name.to_owned()));
    }

    pub(crate) fn snapshot(&self) -> Vec<LogSinkReport> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .iter()
            .map(|((namespace, name), status)| LogSinkReport {
                namespace: namespace.clone(),
                name: name.clone(),
                status: status.clone(),
            })
            .collect()
    }
}

/// Strict two-tier bounded FIFO ring buffer for one `LogSink`:
/// 1. In-memory FIFO capped at `max_memory_bytes`.
/// 2. Optional on-disk spill segments under `spill_dir` capped at `max_disk_bytes`.
///
/// Enqueueing is synchronous and bounded: when memory fills, oldest batches
/// spill to numbered segment files on disk; when disk also fills (or is
/// disabled with `max_disk_bytes == 0`), oldest records are dropped and counted
/// in `dropped`. Delivery drains disk segments oldest-first, then memory.
pub(crate) struct BoundedBuffer {
    max_memory_bytes: usize,
    max_disk_bytes: usize,
    spill_dir: PathBuf,
    /// Records decoded from the oldest on-disk segment, awaiting delivery.
    front_spill: VecDeque<Vec<u8>>,
    front_spill_bytes: usize,
    /// On-disk spill segments `(seq, file_bytes, record_count)`, oldest first.
    segments: VecDeque<(u64, usize, usize)>,
    disk_bytes: usize,
    next_seq: u64,
    /// Live in-memory FIFO, oldest first.
    mem: VecDeque<Vec<u8>>,
    mem_bytes: usize,
    /// Lifetime counters.
    pub(crate) sent: u64,
    pub(crate) dropped: u64,
    pub(crate) errors: u64,
    pub(crate) last_sent_ms: Option<i64>,
    pub(crate) last_error: String,
    pub(crate) last_error_ms: Option<i64>,
}

impl BoundedBuffer {
    pub(crate) fn new(max_memory_bytes: usize, max_disk_bytes: usize, spill_dir: PathBuf) -> Self {
        BoundedBuffer {
            max_memory_bytes: max_memory_bytes.max(1024),
            max_disk_bytes,
            spill_dir,
            front_spill: VecDeque::new(),
            front_spill_bytes: 0,
            segments: VecDeque::new(),
            disk_bytes: 0,
            next_seq: 1,
            mem: VecDeque::new(),
            mem_bytes: 0,
            sent: 0,
            dropped: 0,
            errors: 0,
            last_sent_ms: None,
            last_error: String::new(),
            last_error_ms: None,
        }
    }

    pub(crate) fn buffered_bytes(&self) -> u64 {
        (self.mem_bytes + self.disk_bytes + self.front_spill_bytes) as u64
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.front_spill.is_empty() && self.segments.is_empty() && self.mem.is_empty()
    }

    pub(crate) fn status(&self) -> NodeLogSinkStatus {
        NodeLogSinkStatus {
            sent: self.sent,
            dropped: self.dropped,
            errors: self.errors,
            buffered_bytes: self.buffered_bytes(),
            last_sent_ms: self.last_sent_ms,
            last_error: self.last_error.clone(),
            last_error_ms: self.last_error_ms,
        }
    }

    /// Pushes one serialized `LogRecord` without ever blocking on the network.
    pub(crate) fn push(&mut self, record: &LogRecord) {
        let Ok(bytes) = serde_json::to_vec(record) else {
            return;
        };
        self.push_raw(bytes);
    }

    fn push_raw(&mut self, bytes: Vec<u8>) {
        let len = bytes.len();
        if len > self.max_memory_bytes {
            self.dropped = self.dropped.saturating_add(1);
            return;
        }
        while self.mem_bytes + len > self.max_memory_bytes {
            if self.max_disk_bytes > 0 && self.spill_oldest_to_disk() {
                continue;
            }
            // Disk spill disabled or unavailable: drop oldest in-memory record.
            if let Some(old) = self.mem.pop_front() {
                self.mem_bytes = self.mem_bytes.saturating_sub(old.len());
                self.dropped = self.dropped.saturating_add(1);
            } else {
                break;
            }
        }
        self.mem_bytes += len;
        self.mem.push_back(bytes);
    }

    fn segment_path(&self, seq: u64) -> PathBuf {
        self.spill_dir.join(format!("seg-{seq:08}.bin"))
    }

    /// Spills up to ~1/4 of in-memory bytes (at least 1 record) to a disk
    /// segment file, evicting oldest disk segments if `max_disk_bytes` is
    /// exceeded. Returns `true` if memory was freed.
    fn spill_oldest_to_disk(&mut self) -> bool {
        if self.mem.is_empty() || self.max_disk_bytes == 0 {
            return false;
        }
        let target = (self.max_memory_bytes / 4)
            .clamp(4096, 256 << 10)
            .min(self.max_disk_bytes);
        let mut chunk = Vec::new();
        let mut count = 0usize;
        let mut raw_freed = 0usize;
        while let Some(front) = self.mem.front() {
            let framed = 4 + front.len();
            if count > 0 && chunk.len() + framed > target {
                break;
            }
            if framed > self.max_disk_bytes {
                // Single record cannot even fit in disk budget: drop it.
                if let Some(old) = self.mem.pop_front() {
                    self.mem_bytes = self.mem_bytes.saturating_sub(old.len());
                    self.dropped = self.dropped.saturating_add(1);
                }
                return true;
            }
            let rec = self.mem.pop_front().unwrap();
            self.mem_bytes = self.mem_bytes.saturating_sub(rec.len());
            raw_freed += rec.len();
            chunk.extend_from_slice(&(rec.len() as u32).to_be_bytes());
            chunk.extend_from_slice(&rec);
            count += 1;
        }
        if count == 0 {
            return false;
        }
        if std::fs::create_dir_all(&self.spill_dir).is_err() {
            self.dropped = self.dropped.saturating_add(count as u64);
            return raw_freed > 0;
        }
        let seq = self.next_seq;
        self.next_seq += 1;
        let path = self.segment_path(seq);
        if std::fs::write(&path, &chunk).is_err() {
            let _ = std::fs::remove_file(&path);
            self.dropped = self.dropped.saturating_add(count as u64);
            return raw_freed > 0;
        }
        self.disk_bytes += chunk.len();
        self.segments.push_back((seq, chunk.len(), count));
        while self.disk_bytes > self.max_disk_bytes {
            let Some((old_seq, old_bytes, old_count)) = self.segments.pop_front() else {
                break;
            };
            let _ = std::fs::remove_file(self.segment_path(old_seq));
            self.disk_bytes = self.disk_bytes.saturating_sub(old_bytes);
            self.dropped = self.dropped.saturating_add(old_count as u64);
        }
        true
    }

    /// Loads the oldest on-disk segment into `front_spill` if `front_spill` is
    /// empty and segments exist.
    fn load_front_segment(&mut self) {
        while self.front_spill.is_empty() {
            let Some((seq, bytes, count)) = self.segments.pop_front() else {
                return;
            };
            let path = self.segment_path(seq);
            self.disk_bytes = self.disk_bytes.saturating_sub(bytes);
            let data = match std::fs::read(&path) {
                Ok(d) => d,
                Err(_) => {
                    self.dropped = self.dropped.saturating_add(count as u64);
                    continue;
                }
            };
            let _ = std::fs::remove_file(&path);
            let mut at = 0usize;
            while at + 4 <= data.len() {
                let len = u32::from_be_bytes(data[at..at + 4].try_into().unwrap()) as usize;
                at += 4;
                if at + len > data.len() {
                    break;
                }
                let rec = data[at..at + len].to_vec();
                self.front_spill_bytes += rec.len();
                self.front_spill.push_back(rec);
                at += len;
            }
        }
    }

    /// Peeks up to `max_lines` oldest records without removing them (so a
    /// failed delivery attempt does not drop the batch).
    pub(crate) fn peek_batch(&mut self, max_lines: usize) -> Vec<LogRecord> {
        let cap = max_lines.max(1);
        self.load_front_segment();
        let mut out = Vec::with_capacity(cap.min(64));
        // Chronological order is: front_spill -> segments (on disk) -> mem.
        // Never jump from front_spill into mem while older segments remain on disk.
        let mem_slice = if self.segments.is_empty() {
            Some(self.mem.iter())
        } else {
            None
        };
        for raw in self
            .front_spill
            .iter()
            .chain(mem_slice.into_iter().flatten())
        {
            if out.len() >= cap {
                break;
            }
            if let Ok(rec) = serde_json::from_slice::<LogRecord>(raw) {
                out.push(rec);
            }
        }
        out
    }

    /// Removes `count` oldest records after successful delivery and updates
    /// delivery counters.
    pub(crate) fn commit_batch(&mut self, count: usize, now_ms: i64) {
        let mut rem = count;
        while rem > 0 {
            if let Some(raw) = self.front_spill.pop_front() {
                self.front_spill_bytes = self.front_spill_bytes.saturating_sub(raw.len());
                rem -= 1;
            } else if let Some(raw) = self.mem.pop_front() {
                self.mem_bytes = self.mem_bytes.saturating_sub(raw.len());
                rem -= 1;
            } else {
                break;
            }
        }
        let committed = (count - rem) as u64;
        self.sent = self.sent.saturating_add(committed);
        self.last_sent_ms = Some(now_ms);
        self.last_error.clear();
        self.last_error_ms = None;
    }

    pub(crate) fn record_error(&mut self, err: String, now_ms: i64) {
        self.errors = self.errors.saturating_add(1);
        self.last_error = err;
        self.last_error_ms = Some(now_ms);
    }

    pub(crate) fn cleanup_disk(&self) {
        let _ = std::fs::remove_dir_all(&self.spill_dir);
    }
}

/// Active sink handle shared between container tailers (producers) and the
/// per-sink shipper task (consumer).
struct ActiveSink {
    sink: ResolvedLogSink,
    buffer: Arc<Mutex<BoundedBuffer>>,
    notify: Arc<Notify>,
    task: JoinHandle<()>,
}

/// Entry read by container tailers on each line without holding locks across
/// awaits.
#[derive(Clone)]
struct SinkTarget {
    sink: ResolvedLogSink,
    buffer: Arc<Mutex<BoundedBuffer>>,
    notify: Arc<Notify>,
}

/// Runs the agent's log shipping coordinator until `sinks` or `assignments`
/// close. Supervised by the agent main loop.
pub(crate) async fn run<R: Runtime>(
    runtime: Arc<R>,
    node: String,
    buffer_root: PathBuf,
    mut sinks_rx: watch::Receiver<LogSinks>,
    mut assignments_rx: watch::Receiver<Assignments>,
    stats: Arc<LogSinkStats>,
) {
    let active_targets: Arc<RwLock<Vec<SinkTarget>>> = Arc::new(RwLock::new(Vec::new()));
    let mut active_sinks: BTreeMap<(String, String), ActiveSink> = BTreeMap::new();
    let mut tailers: HashMap<String, JoinHandle<()>> = HashMap::new();
    let mut seen_without_sink: HashSet<String> = HashSet::new();

    let mut poll = tokio::time::interval(CONTAINER_POLL);
    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            r = sinks_rx.changed() => {
                if r.is_err() {
                    break;
                }
                let desired = sinks_rx.borrow_and_update().clone();
                reconcile_sinks(
                    &node,
                    &buffer_root,
                    &desired,
                    &mut active_sinks,
                    &active_targets,
                    &stats,
                );
            }
            r = assignments_rx.changed() => {
                if r.is_err() {
                    break;
                }
                let _ = assignments_rx.borrow_and_update();
            }
            _ = poll.tick() => {}
        }

        let current_sinks = sinks_rx.borrow().clone();
        let current_assignments = assignments_rx.borrow().clone();

        // Clean up finished tailers.
        tailers.retain(|_, h| !h.is_finished());

        let containers = match runtime.list(&[(LABEL_NODE, &node)]).await {
            Ok(c) => c,
            Err(e) => {
                tracing::debug!("logsinks: listing containers: {e}");
                continue;
            }
        };

        let live_ids: HashSet<String> = containers.iter().map(|c| c.id.clone()).collect();
        seen_without_sink.retain(|id| live_ids.contains(id));

        if current_sinks.is_empty() {
            // Remember currently running containers so if a sink is added later
            // we tail only new lines from them (`tail: Some(0)`).
            for c in &containers {
                if c.labels.get(LABEL_ROLE).map(String::as_str) != Some(Role::Infra.as_str()) {
                    seen_without_sink.insert(c.id.clone());
                }
            }
            for (_, h) in tailers.drain() {
                h.abort();
            }
            continue;
        }

        for c in containers {
            if c.labels.get(LABEL_ROLE).map(String::as_str) == Some(Role::Infra.as_str()) {
                continue;
            }
            let Some(task_uid) = c.labels.get(LABEL_TASK) else {
                continue;
            };
            let Some(container_name) = c.labels.get(LABEL_CONTAINER) else {
                continue;
            };
            let Some(assignment) = current_assignments.get(task_uid) else {
                continue;
            };
            let matches_any = current_sinks.iter().any(|s| {
                s.destination.is_some()
                    && s.matches(
                        &assignment.key.namespace,
                        &assignment.spec.service,
                        &assignment.labels,
                    )
            });
            if !matches_any {
                seen_without_sink.insert(c.id.clone());
                continue;
            }
            if tailers.contains_key(&c.id) {
                continue;
            }
            let tail = if seen_without_sink.remove(&c.id) {
                Some(0)
            } else {
                None
            };
            let rt = runtime.clone();
            let cid = c.id.clone();
            let meta = ContainerMeta {
                namespace: assignment.key.namespace.clone(),
                service: assignment.spec.service.clone(),
                task: assignment.key.name.clone(),
                container: container_name.clone(),
                node: node.clone(),
                labels: assignment.labels.clone(),
            };
            let targets = active_targets.clone();
            let handle = tokio::spawn(async move {
                tail_container(rt, cid, meta, tail, targets).await;
            });
            tailers.insert(c.id, handle);
        }
    }

    for (_, h) in tailers.drain() {
        h.abort();
    }
    for (_, s) in active_sinks {
        s.task.abort();
    }
}

struct ContainerMeta {
    namespace: String,
    service: String,
    task: String,
    container: String,
    node: String,
    labels: BTreeMap<String, String>,
}

fn reconcile_sinks(
    node: &str,
    buffer_root: &Path,
    desired: &[ResolvedLogSink],
    active: &mut BTreeMap<(String, String), ActiveSink>,
    targets: &Arc<RwLock<Vec<SinkTarget>>>,
    stats: &Arc<LogSinkStats>,
) {
    let desired_keys: HashSet<(String, String)> = desired
        .iter()
        .map(|s| (s.namespace.clone(), s.name.clone()))
        .collect();

    // Remove deleted sinks and clean up their disk spill dirs.
    let removed: Vec<(String, String)> = active
        .keys()
        .filter(|k| !desired_keys.contains(*k))
        .cloned()
        .collect();
    for key in removed {
        if let Some(old) = active.remove(&key) {
            old.task.abort();
            old.buffer
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .cleanup_disk();
        }
        stats.remove(&key.0, &key.1);
    }

    // Add or update changed sinks.
    for sink in desired {
        let key = (sink.namespace.clone(), sink.name.clone());
        let needs_restart = match active.get(&key) {
            Some(existing) => existing.sink.revision != sink.revision,
            None => true,
        };
        if !needs_restart {
            continue;
        }
        if let Some(old) = active.remove(&key) {
            old.task.abort();
        }
        let spill_dir = buffer_root.join(format!("{}--{}", sink.namespace, sink.name));
        let buffer = Arc::new(Mutex::new(BoundedBuffer::new(
            sink.buffer.max_memory_bytes.0 as usize,
            sink.buffer.max_disk_bytes.0 as usize,
            spill_dir,
        )));
        let notify = Arc::new(Notify::new());

        if let Some(err) = &sink.config_error {
            let now_ms = now_unix_ms();
            let st = NodeLogSinkStatus {
                errors: 1,
                last_error: err.clone(),
                last_error_ms: Some(now_ms),
                ..Default::default()
            };
            stats.update(&sink.namespace, &sink.name, st);
        }

        let task = tokio::spawn(shipper_loop(
            node.to_owned(),
            sink.clone(),
            buffer.clone(),
            notify.clone(),
            stats.clone(),
        ));
        active.insert(
            key,
            ActiveSink {
                sink: sink.clone(),
                buffer,
                notify,
                task,
            },
        );
    }

    let next_targets: Vec<SinkTarget> = active
        .values()
        .filter(|a| a.sink.destination.is_some())
        .map(|a| SinkTarget {
            sink: a.sink.clone(),
            buffer: a.buffer.clone(),
            notify: a.notify.clone(),
        })
        .collect();
    *targets.write().unwrap_or_else(|e| e.into_inner()) = next_targets;
}

/// Tails one container's log stream asynchronously and fans each completed line
/// out into every matching sink's non-blocking [`BoundedBuffer`].
async fn tail_container<R: Runtime>(
    runtime: Arc<R>,
    container_id: String,
    meta: ContainerMeta,
    tail: Option<usize>,
    targets: Arc<RwLock<Vec<SinkTarget>>>,
) {
    let mut stream = match runtime.logs(&container_id, true, tail).await {
        Ok(s) => s,
        Err(e) => {
            tracing::debug!(
                container = %meta.container,
                task = %meta.task,
                "logsinks: opening log stream: {e}"
            );
            return;
        }
    };

    let mut stdout_buf: Vec<u8> = Vec::new();
    let mut stderr_buf: Vec<u8> = Vec::new();

    while let Some(item) = stream.next().await {
        let Ok(chunk) = item else {
            break;
        };
        let is_stderr = matches!(chunk.stream, Output::Stderr);
        let buf = if is_stderr {
            &mut stderr_buf
        } else {
            &mut stdout_buf
        };
        let ts_ns = chunk
            .at
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or_else(now_unix_nanos, |d| d.as_nanos() as u64);

        for &b in &chunk.data {
            if b == b'\n' {
                // Trim trailing '\r' if present.
                if buf.last() == Some(&b'\r') {
                    buf.pop();
                }
                let line = String::from_utf8_lossy(buf).into_owned();
                buf.clear();
                dispatch_line(&meta, is_stderr, ts_ns, line, &targets);
            } else {
                // Cap single line length at 64 KiB to prevent memory abuse.
                if buf.len() < 65_536 {
                    buf.push(b);
                }
            }
        }
    }

    // Flush trailing partial lines on EOF.
    let now_ns = now_unix_nanos();
    for (is_stderr, buf) in [(false, &mut stdout_buf), (true, &mut stderr_buf)] {
        if !buf.is_empty() {
            let line = String::from_utf8_lossy(buf).into_owned();
            buf.clear();
            dispatch_line(&meta, is_stderr, now_ns, line, &targets);
        }
    }
}

fn dispatch_line(
    meta: &ContainerMeta,
    is_stderr: bool,
    ts_ns: u64,
    line: String,
    targets: &Arc<RwLock<Vec<SinkTarget>>>,
) {
    let snapshot: Vec<SinkTarget> = targets
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter(|t| {
            let stream_ok = if is_stderr {
                t.sink.include_stderr
            } else {
                t.sink.include_stdout
            };
            stream_ok && t.sink.matches(&meta.namespace, &meta.service, &meta.labels)
        })
        .cloned()
        .collect();

    if snapshot.is_empty() {
        return;
    }

    let record = LogRecord {
        ts: legion_api::clock::format_nanos(u128::from(ts_ns)),
        ts_ns,
        namespace: meta.namespace.clone(),
        service: meta.service.clone(),
        task: meta.task.clone(),
        container: meta.container.clone(),
        node: meta.node.clone(),
        stream: if is_stderr { "stderr" } else { "stdout" }.to_owned(),
        line,
    };

    for t in snapshot {
        {
            let mut buf = t.buffer.lock().unwrap_or_else(|e| e.into_inner());
            buf.push(&record);
        }
        t.notify.notify_one();
    }
}

/// Per-sink async delivery loop: batches up to `batchLines` or `flushInterval`,
/// delivers to the configured destination, and retries failures with capped
/// exponential backoff while never blocking producers.
async fn shipper_loop(
    node: String,
    sink: ResolvedLogSink,
    buffer: Arc<Mutex<BoundedBuffer>>,
    notify: Arc<Notify>,
    stats: Arc<LogSinkStats>,
) {
    let Some(destination) = sink.destination.clone() else {
        // Config error already reported; nothing to deliver.
        return;
    };

    let http = match build_http_client(&destination) {
        Ok(c) => c,
        Err(e) => {
            let mut st = buffer.lock().unwrap_or_else(|e| e.into_inner()).status();
            st.errors = st.errors.saturating_add(1);
            st.last_error = format!("HTTP client: {e}");
            st.last_error_ms = Some(now_unix_ms());
            stats.update(&sink.namespace, &sink.name, st);
            return;
        }
    };

    let batch_lines = (sink.buffer.batch_lines as usize).max(1);
    let flush_interval = Duration::from_millis(sink.buffer.flush_interval.millis().max(200));
    let mut backoff = BACKOFF_INITIAL;
    let mut s3_seq: u64 = 0;

    loop {
        // Wait until at least one record is queued.
        let empty = buffer.lock().unwrap_or_else(|e| e.into_inner()).is_empty();
        if empty {
            // Keep stats fresh (e.g. buffered_bytes == 0).
            let st = buffer.lock().unwrap_or_else(|e| e.into_inner()).status();
            stats.update(&sink.namespace, &sink.name, st);
            notify.notified().await;
        }

        // Wait up to `flush_interval` or until `batch_lines` are accumulated.
        let deadline = tokio::time::Instant::now() + flush_interval;
        loop {
            let ready = {
                let b = buffer.lock().unwrap_or_else(|e| e.into_inner());
                b.mem.len() + b.front_spill.len() >= batch_lines || !b.segments.is_empty()
            };
            if ready || tokio::time::Instant::now() >= deadline {
                break;
            }
            let wait = deadline.saturating_duration_since(tokio::time::Instant::now());
            tokio::select! {
                _ = notify.notified() => {}
                _ = tokio::time::sleep(wait) => break,
            }
        }

        let batch = {
            let mut b = buffer.lock().unwrap_or_else(|e| e.into_inner());
            b.peek_batch(batch_lines)
        };
        if batch.is_empty() {
            continue;
        }

        s3_seq = s3_seq.wrapping_add(1);
        let result = deliver_batch(&http, &node, &destination, &batch, s3_seq).await;
        let now_ms = now_unix_ms();

        match result {
            Ok(()) => {
                backoff = BACKOFF_INITIAL;
                let st = {
                    let mut b = buffer.lock().unwrap_or_else(|e| e.into_inner());
                    b.commit_batch(batch.len(), now_ms);
                    b.status()
                };
                stats.update(&sink.namespace, &sink.name, st);
            }
            Err(err) => {
                tracing::debug!(
                    sink = %sink.id(),
                    "logsink delivery failed (retrying in {:?}): {err}",
                    backoff
                );
                let st = {
                    let mut b = buffer.lock().unwrap_or_else(|e| e.into_inner());
                    b.record_error(err, now_ms);
                    b.status()
                };
                stats.update(&sink.namespace, &sink.name, st);
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(BACKOFF_MAX);
            }
        }
    }
}

fn build_http_client(dest: &ResolvedDestination) -> Result<reqwest::Client, String> {
    let _ = tokio_rustls::rustls::crypto::ring::default_provider().install_default();
    let ca_pem = match dest {
        ResolvedDestination::Loki { ca_pem, .. }
        | ResolvedDestination::Otlp { ca_pem, .. }
        | ResolvedDestination::S3 { ca_pem, .. }
        | ResolvedDestination::Syslog { ca_pem, .. } => ca_pem.as_deref(),
    };
    let mut builder = reqwest::Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(REQUEST_TIMEOUT);
    if let Some(pem) = ca_pem {
        for cert in parse_reqwest_certs(pem)? {
            builder = builder.add_root_certificate(cert);
        }
    }
    builder.build().map_err(|e| e.to_string())
}

fn parse_reqwest_certs(pem: &str) -> Result<Vec<reqwest::Certificate>, String> {
    let mut out = Vec::new();
    let mut rest = pem;
    while let Some(start) = rest.find("-----BEGIN CERTIFICATE-----") {
        let slice = &rest[start..];
        let Some(end_rel) = slice.find("-----END CERTIFICATE-----") else {
            return Err("unterminated PEM certificate block".into());
        };
        let block = &slice[..end_rel + "-----END CERTIFICATE-----".len()];
        let cert = reqwest::Certificate::from_pem(block.as_bytes())
            .map_err(|e| format!("invalid CA certificate PEM: {e}"))?;
        out.push(cert);
        rest = &slice[end_rel + "-----END CERTIFICATE-----".len()..];
    }
    if out.is_empty() {
        return Err("CA secret contains no PEM certificate".into());
    }
    Ok(out)
}

async fn deliver_batch(
    http: &reqwest::Client,
    node: &str,
    dest: &ResolvedDestination,
    batch: &[LogRecord],
    s3_seq: u64,
) -> Result<(), String> {
    match dest {
        ResolvedDestination::Loki {
            url,
            auth,
            tenant_id,
            labels,
            ..
        } => {
            deliver_loki(
                http,
                url,
                auth.as_deref(),
                tenant_id.as_deref(),
                labels,
                batch,
            )
            .await
        }
        ResolvedDestination::Otlp {
            endpoint, headers, ..
        } => deliver_otlp(http, endpoint, headers, batch).await,
        ResolvedDestination::S3 {
            target,
            secret_key,
            compress,
            ..
        } => deliver_s3(http, node, target, secret_key, *compress, batch, s3_seq).await,
        ResolvedDestination::Syslog {
            address,
            protocol,
            ca_pem,
            facility,
            app_name,
        } => {
            deliver_syslog(
                address,
                *protocol,
                ca_pem.as_deref(),
                *facility,
                app_name.as_deref(),
                batch,
            )
            .await
        }
    }
}

/// Ships a batch to Grafana Loki `/loki/api/v1/push`.
async fn deliver_loki(
    http: &reqwest::Client,
    url: &str,
    auth: Option<&str>,
    tenant_id: Option<&str>,
    static_labels: &BTreeMap<String, String>,
    batch: &[LogRecord],
) -> Result<(), String> {
    #[derive(PartialEq, Eq, PartialOrd, Ord)]
    struct StreamKey<'a> {
        namespace: &'a str,
        service: &'a str,
        task: &'a str,
        container: &'a str,
        node: &'a str,
        stream: &'a str,
    }
    let mut grouped: BTreeMap<StreamKey<'_>, Vec<[String; 2]>> = BTreeMap::new();
    for rec in batch {
        let key = StreamKey {
            namespace: &rec.namespace,
            service: &rec.service,
            task: &rec.task,
            container: &rec.container,
            node: &rec.node,
            stream: &rec.stream,
        };
        let line_json = serde_json::to_string(rec).unwrap_or_else(|_| rec.line.clone());
        grouped
            .entry(key)
            .or_default()
            .push([rec.ts_ns.to_string(), line_json]);
    }

    let streams: Vec<serde_json::Value> = grouped
        .into_iter()
        .map(|(k, values)| {
            let mut labels = serde_json::Map::new();
            for (lk, lv) in static_labels {
                labels.insert(lk.clone(), serde_json::Value::String(lv.clone()));
            }
            labels.insert("namespace".into(), k.namespace.into());
            labels.insert("service".into(), k.service.into());
            labels.insert("task".into(), k.task.into());
            labels.insert("container".into(), k.container.into());
            labels.insert("node".into(), k.node.into());
            labels.insert("stream".into(), k.stream.into());
            serde_json::json!({
                "stream": labels,
                "values": values,
            })
        })
        .collect();

    let payload = serde_json::to_vec(&serde_json::json!({ "streams": streams }))
        .map_err(|e| format!("encoding Loki payload: {e}"))?;

    let mut req = http
        .post(url)
        .header("content-type", "application/json")
        .body(payload);
    if let Some(tenant) = tenant_id {
        req = req.header("x-scope-orgid", tenant);
    }
    if let Some(a) = auth {
        let header = format_auth_header(a);
        req = req.header("authorization", header);
    }
    let resp = req.send().await.map_err(|e| format!("loki POST: {e}"))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        let snippet: String = body.chars().take(200).collect();
        return Err(format!("loki returned {status}: {snippet}"));
    }
    Ok(())
}

fn format_auth_header(raw: &str) -> String {
    let t = raw.trim();
    if t.starts_with("Bearer ") || t.starts_with("Basic ") {
        t.to_owned()
    } else if t.contains(':') {
        let enc = base64::engine::general_purpose::STANDARD.encode(t.as_bytes());
        format!("Basic {enc}")
    } else {
        format!("Bearer {t}")
    }
}

/// Ships a batch to OpenTelemetry OTLP/HTTP JSON `/v1/logs`.
async fn deliver_otlp(
    http: &reqwest::Client,
    endpoint: &str,
    headers: &BTreeMap<String, String>,
    batch: &[LogRecord],
) -> Result<(), String> {
    #[derive(PartialEq, Eq, PartialOrd, Ord)]
    struct ResourceKey<'a> {
        namespace: &'a str,
        service: &'a str,
        task: &'a str,
        container: &'a str,
        node: &'a str,
    }
    let mut grouped: BTreeMap<ResourceKey<'_>, Vec<serde_json::Value>> = BTreeMap::new();
    for rec in batch {
        let key = ResourceKey {
            namespace: &rec.namespace,
            service: &rec.service,
            task: &rec.task,
            container: &rec.container,
            node: &rec.node,
        };
        let (sev_num, sev_text) = if rec.stream == "stderr" {
            (17, "ERROR")
        } else {
            (9, "INFO")
        };
        let body_json = serde_json::to_string(rec).unwrap_or_else(|_| rec.line.clone());
        grouped.entry(key).or_default().push(serde_json::json!({
            "timeUnixNano": rec.ts_ns.to_string(),
            "severityNumber": sev_num,
            "severityText": sev_text,
            "body": { "stringValue": body_json },
            "attributes": [
                { "key": "log.iostream", "value": { "stringValue": rec.stream } },
                { "key": "legion.task", "value": { "stringValue": rec.task } },
                { "key": "legion.container", "value": { "stringValue": rec.container } },
            ],
        }));
    }

    let resource_logs: Vec<serde_json::Value> = grouped
        .into_iter()
        .map(|(k, records)| {
            serde_json::json!({
                "resource": {
                    "attributes": [
                        { "key": "service.name", "value": { "stringValue": k.service } },
                        { "key": "service.namespace", "value": { "stringValue": k.namespace } },
                        { "key": "host.name", "value": { "stringValue": k.node } },
                        { "key": "legion.task", "value": { "stringValue": k.task } },
                        { "key": "legion.container", "value": { "stringValue": k.container } },
                    ]
                },
                "scopeLogs": [{
                    "scope": { "name": "legion.agent" },
                    "logRecords": records,
                }]
            })
        })
        .collect();

    let payload = serde_json::to_vec(&serde_json::json!({ "resourceLogs": resource_logs }))
        .map_err(|e| format!("encoding OTLP payload: {e}"))?;

    let mut req = http
        .post(endpoint)
        .header("content-type", "application/json")
        .body(payload);
    for (k, v) in headers {
        req = req.header(k.as_str(), v.as_str());
    }
    let resp = req.send().await.map_err(|e| format!("otlp POST: {e}"))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        let snippet: String = body.chars().take(200).collect();
        return Err(format!("otlp returned {status}: {snippet}"));
    }
    Ok(())
}

/// Ships a batch as NDJSON (or gzipped NDJSON) via AWS SigV4 `PUT` to S3.
async fn deliver_s3(
    http: &reqwest::Client,
    node: &str,
    target: &legion_api::backup::S3Target,
    secret_key: &str,
    compress: bool,
    batch: &[LogRecord],
    seq: u64,
) -> Result<(), String> {
    let mut ndjson = Vec::with_capacity(batch.len() * 160);
    for rec in batch {
        serde_json::to_writer(&mut ndjson, rec).map_err(|e| format!("encoding NDJSON: {e}"))?;
        ndjson.push(b'\n');
    }

    let (body, ext, content_type, content_encoding) = if compress {
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        gz.write_all(&ndjson)
            .map_err(|e| format!("gzipping log batch: {e}"))?;
        let compressed = gz.finish().map_err(|e| format!("finishing gzip: {e}"))?;
        (
            compressed,
            "ndjson.gz",
            "application/x-ndjson",
            Some("gzip"),
        )
    } else {
        (ndjson, "ndjson", "application/x-ndjson", None)
    };

    let first = &batch[0];
    let now_ms = now_unix_ms();
    let days = (now_ms / 1000).div_euclid(86_400);
    let (y, m, d) = legion_api::clock::civil_from_days(days);
    let leaf = format!(
        "{}/{}/{y:04}/{m:02}/{d:02}/{node}-{now_ms}-{seq}.{ext}",
        first.namespace, first.service
    );
    let key = if target.prefix.is_empty() {
        leaf
    } else {
        format!("{}/{leaf}", target.prefix.trim_matches('/'))
    };

    crate::s3::put_object_with_client(
        http,
        target,
        secret_key,
        &key,
        content_type,
        content_encoding,
        body,
    )
    .await
}

/// Formats one structured JSON record as an RFC 5424 syslog line.
pub(crate) fn format_rfc5424(
    facility: SyslogFacility,
    app_name_override: Option<&str>,
    rec: &LogRecord,
) -> String {
    let severity: u8 = if rec.stream == "stderr" { 3 } else { 6 };
    let pri = u16::from(facility.code()) * 8 + u16::from(severity);
    let app = app_name_override
        .map(str::to_owned)
        .unwrap_or_else(|| format!("{}/{}", rec.service, rec.container));
    let app: String = app
        .chars()
        .filter(|c| c.is_ascii_graphic() && !c.is_ascii_whitespace())
        .take(48)
        .collect();
    let app = if app.is_empty() { "-".to_owned() } else { app };
    let host = if rec.node.is_empty() {
        "-"
    } else {
        rec.node.as_str()
    };
    let json = serde_json::to_string(rec).unwrap_or_else(|_| rec.line.clone());
    format!("<{pri}>1 {} {host} {app} - - - {json}\n", rec.ts)
}

async fn deliver_syslog(
    address: &str,
    protocol: SyslogProtocol,
    ca_pem: Option<&str>,
    facility: SyslogFacility,
    app_name: Option<&str>,
    batch: &[LogRecord],
) -> Result<(), String> {
    let lines: Vec<String> = batch
        .iter()
        .map(|rec| format_rfc5424(facility, app_name, rec))
        .collect();

    match protocol {
        SyslogProtocol::Udp => {
            let bind_addr = if address.starts_with('[') {
                "[::]:0"
            } else {
                "0.0.0.0:0"
            };
            let sock = tokio::net::UdpSocket::bind(bind_addr)
                .await
                .map_err(|e| format!("syslog UDP bind: {e}"))?;
            tokio::time::timeout(CONNECT_TIMEOUT, sock.connect(address))
                .await
                .map_err(|_| format!("syslog UDP connect {address} timed out"))?
                .map_err(|e| format!("syslog UDP connect {address}: {e}"))?;
            for line in &lines {
                let bytes = line.as_bytes();
                let payload = if bytes.len() > MAX_UDP_SYSLOG_BYTES {
                    &bytes[..MAX_UDP_SYSLOG_BYTES]
                } else {
                    bytes
                };
                tokio::time::timeout(REQUEST_TIMEOUT, sock.send(payload))
                    .await
                    .map_err(|_| "syslog UDP send timed out".to_owned())?
                    .map_err(|e| format!("syslog UDP send: {e}"))?;
            }
            Ok(())
        }
        SyslogProtocol::Tcp => {
            let mut stream =
                tokio::time::timeout(CONNECT_TIMEOUT, tokio::net::TcpStream::connect(address))
                    .await
                    .map_err(|_| format!("syslog TCP connect {address} timed out"))?
                    .map_err(|e| format!("syslog TCP connect {address}: {e}"))?;
            for line in &lines {
                tokio::time::timeout(REQUEST_TIMEOUT, stream.write_all(line.as_bytes()))
                    .await
                    .map_err(|_| "syslog TCP write timed out".to_owned())?
                    .map_err(|e| format!("syslog TCP write: {e}"))?;
            }
            tokio::time::timeout(REQUEST_TIMEOUT, stream.flush())
                .await
                .map_err(|_| "syslog TCP flush timed out".to_owned())?
                .map_err(|e| format!("syslog TCP flush: {e}"))?;
            Ok(())
        }
        SyslogProtocol::Tls => {
            let _ = tokio_rustls::rustls::crypto::ring::default_provider().install_default();
            let host = address
                .rsplit_once(':')
                .map(|(h, _)| h)
                .unwrap_or(address)
                .trim_start_matches('[')
                .trim_end_matches(']');
            let server_name = ServerName::try_from(host.to_owned())
                .map_err(|e| format!("syslog TLS host {host:?}: {e}"))?;

            let cfg = if let Some(pem) = ca_pem {
                use tokio_rustls::rustls::pki_types::CertificateDer;
                use tokio_rustls::rustls::pki_types::pem::PemObject;
                let mut roots = tokio_rustls::rustls::RootCertStore::empty();
                let mut loaded = 0usize;
                for cert in CertificateDer::pem_slice_iter(pem.as_bytes()) {
                    let der = cert.map_err(|e| format!("syslog CA PEM: {e}"))?;
                    roots.add(der).map_err(|e| format!("syslog CA cert: {e}"))?;
                    loaded += 1;
                }
                if loaded == 0 {
                    return Err("syslog caSecret contains no PEM certificates".into());
                }
                tokio_rustls::rustls::ClientConfig::builder()
                    .with_root_certificates(roots)
                    .with_no_client_auth()
            } else {
                use rustls_platform_verifier::ConfigVerifierExt;
                tokio_rustls::rustls::ClientConfig::with_platform_verifier()
                    .map_err(|e| format!("syslog TLS platform verifier: {e}"))?
            };
            let connector = tokio_rustls::TlsConnector::from(Arc::new(cfg));
            let tcp =
                tokio::time::timeout(CONNECT_TIMEOUT, tokio::net::TcpStream::connect(address))
                    .await
                    .map_err(|_| format!("syslog TLS connect {address} timed out"))?
                    .map_err(|e| format!("syslog TLS connect {address}: {e}"))?;
            let mut tls =
                tokio::time::timeout(CONNECT_TIMEOUT, connector.connect(server_name, tcp))
                    .await
                    .map_err(|_| format!("syslog TLS handshake {address} timed out"))?
                    .map_err(|e| format!("syslog TLS handshake {address}: {e}"))?;
            for line in &lines {
                tokio::time::timeout(REQUEST_TIMEOUT, tls.write_all(line.as_bytes()))
                    .await
                    .map_err(|_| "syslog TLS write timed out".to_owned())?
                    .map_err(|e| format!("syslog TLS write: {e}"))?;
            }
            tokio::time::timeout(REQUEST_TIMEOUT, tls.flush())
                .await
                .map_err(|_| "syslog TLS flush timed out".to_owned())?
                .map_err(|e| format!("syslog TLS flush: {e}"))?;
            Ok(())
        }
    }
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

fn now_unix_nanos() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read as _;
    use tokio::io::AsyncReadExt;

    fn sample_record(i: usize) -> LogRecord {
        LogRecord {
            ts: "2026-12-06T12:00:00.000000000Z".into(),
            ts_ns: 1_796_558_400_000_000_000 + i as u64,
            namespace: "shop".into(),
            service: "web".into(),
            task: "web-1-abc".into(),
            container: "app".into(),
            node: "n1".into(),
            stream: if i.is_multiple_of(2) {
                "stdout"
            } else {
                "stderr"
            }
            .into(),
            line: format!("log-line-{i:04}-payload-padding-0123456789"),
        }
    }

    #[test]
    fn bounded_buffer_enforces_memory_and_disk_caps_and_drains_fifo() {
        let dir = tempfile::tempdir().unwrap();
        // Memory cap 2 KiB, disk cap 8 KiB.
        let mut buf = BoundedBuffer::new(2048, 8192, dir.path().join("s1"));
        for i in 0..120 {
            buf.push(&sample_record(i));
            assert!(
                buf.mem_bytes <= 2048,
                "mem_bytes exceeded cap: {}",
                buf.mem_bytes
            );
            assert!(
                buf.disk_bytes <= 8192,
                "disk_bytes exceeded cap: {}",
                buf.disk_bytes
            );
        }
        assert!(
            buf.dropped > 0,
            "expected oldest records to be dropped once memory+disk filled"
        );

        // Drain everything and verify strictly increasing order (oldest kept first).
        let mut seen = Vec::new();
        while !buf.is_empty() {
            let batch = buf.peek_batch(10);
            assert!(!batch.is_empty());
            for r in &batch {
                seen.push(r.ts_ns);
            }
            buf.commit_batch(batch.len(), 1234);
        }
        assert!(seen.windows(2).all(|w| w[0] < w[1]), "FIFO order broken");
        assert_eq!(buf.buffered_bytes(), 0);
        assert_eq!(buf.sent as usize, seen.len());
        assert_eq!(buf.sent + buf.dropped, 120);
        buf.cleanup_disk();
    }

    #[test]
    fn bounded_buffer_memory_only_drops_oldest_without_touching_disk() {
        let dir = tempfile::tempdir().unwrap();
        let spill = dir.path().join("no-disk");
        let mut buf = BoundedBuffer::new(1024, 0, spill.clone());
        for i in 0..50 {
            buf.push(&sample_record(i));
            assert!(buf.mem_bytes <= 1024);
        }
        assert!(
            !spill.exists(),
            "must not create spill dir when maxDiskBytes == 0"
        );
        assert!(buf.dropped > 0);
        let batch = buf.peek_batch(100);
        assert!(!batch.is_empty());
        // Most recent line (49) must be preserved.
        assert_eq!(batch.last().unwrap().line, sample_record(49).line);
    }

    /// Minimal HTTP test server capturing raw POST/PUT requests.
    async fn spawn_http_sink(
        status_code: u16,
    ) -> (
        String,
        Arc<Mutex<Vec<(String, Vec<(String, String)>, Vec<u8>)>>>,
        JoinHandle<()>,
    ) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let captured = Arc::new(Mutex::new(Vec::new()));
        let store = captured.clone();
        let handle = tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let store = store.clone();
                tokio::spawn(async move {
                    let mut raw = Vec::new();
                    let mut tmp = [0u8; 4096];
                    let mut header_end = None;
                    let mut content_len = 0usize;
                    while let Ok(n) = sock.read(&mut tmp).await {
                        if n == 0 {
                            break;
                        }
                        raw.extend_from_slice(&tmp[..n]);
                        if header_end.is_none()
                            && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n")
                        {
                            header_end = Some(pos + 4);
                            let head = String::from_utf8_lossy(&raw[..pos]);
                            for line in head.lines().skip(1) {
                                if let Some((k, v)) = line.split_once(':')
                                    && k.eq_ignore_ascii_case("content-length")
                                {
                                    content_len = v.trim().parse().unwrap_or(0);
                                }
                            }
                        }
                        if let Some(he) = header_end
                            && raw.len() >= he + content_len
                        {
                            break;
                        }
                    }
                    if let Some(he) = header_end {
                        let head = String::from_utf8_lossy(&raw[..he - 4]).into_owned();
                        let mut lines = head.lines();
                        let req_line = lines.next().unwrap_or("").to_owned();
                        let headers: Vec<(String, String)> = lines
                            .filter_map(|l| {
                                let (k, v) = l.split_once(':')?;
                                Some((k.trim().to_ascii_lowercase(), v.trim().to_owned()))
                            })
                            .collect();
                        let body = raw[he..(he + content_len).min(raw.len())].to_vec();
                        store.lock().unwrap().push((req_line, headers, body));
                    }
                    let resp = format!(
                        "HTTP/1.1 {status_code} OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });
        (format!("http://{addr}"), captured, handle)
    }

    #[tokio::test]
    async fn delivers_to_loki_otlp_s3_and_syslog_receivers() {
        let _ = tokio_rustls::rustls::crypto::ring::default_provider().install_default();
        let batch = vec![sample_record(0), sample_record(1)];
        let http = reqwest::Client::new();

        // 1. Loki
        let (loki_base, loki_got, loki_srv) = spawn_http_sink(204).await;
        deliver_loki(
            &http,
            &format!("{loki_base}/loki/api/v1/push"),
            Some("user:secret"),
            Some("tenant-a"),
            &BTreeMap::from([("env".into(), "test".into())]),
            &batch,
        )
        .await
        .unwrap();
        {
            let got = loki_got.lock().unwrap();
            assert_eq!(got.len(), 1);
            assert!(got[0].0.starts_with("POST /loki/api/v1/push"));
            assert!(
                got[0]
                    .1
                    .iter()
                    .any(|(k, v)| k == "x-scope-orgid" && v == "tenant-a")
            );
            assert!(
                got[0]
                    .1
                    .iter()
                    .any(|(k, v)| k == "authorization" && v.starts_with("Basic "))
            );
            let json: serde_json::Value = serde_json::from_slice(&got[0].2).unwrap();
            assert_eq!(json["streams"].as_array().unwrap().len(), 2); // stdout + stderr
        }
        loki_srv.abort();

        // 2. OTLP/HTTP
        let (otlp_base, otlp_got, otlp_srv) = spawn_http_sink(200).await;
        deliver_otlp(
            &http,
            &format!("{otlp_base}/v1/logs"),
            &BTreeMap::from([("x-api-key".into(), "tok123".into())]),
            &batch,
        )
        .await
        .unwrap();
        {
            let got = otlp_got.lock().unwrap();
            assert_eq!(got.len(), 1);
            assert!(
                got[0]
                    .1
                    .iter()
                    .any(|(k, v)| k == "x-api-key" && v == "tok123")
            );
            let json: serde_json::Value = serde_json::from_slice(&got[0].2).unwrap();
            assert_eq!(
                json["resourceLogs"][0]["scopeLogs"][0]["logRecords"]
                    .as_array()
                    .unwrap()
                    .len(),
                2
            );
        }
        otlp_srv.abort();

        // 3. S3 (gzipped NDJSON + SigV4)
        let (s3_base, s3_got, s3_srv) = spawn_http_sink(200).await;
        let target = legion_api::backup::S3Target {
            endpoint: s3_base,
            region: "us-east-1".into(),
            bucket: "logs-bucket".into(),
            prefix: "cluster".into(),
            access_key_id: "AKIA".into(),
            secret_key_secret: legion_api::backup::SecretRef {
                namespace: "default".into(),
                name: "s3".into(),
            },
            virtual_hosted: false,
        };
        deliver_s3(&http, "n1", &target, "supersecret", true, &batch, 7)
            .await
            .unwrap();
        {
            let got = s3_got.lock().unwrap();
            assert_eq!(got.len(), 1);
            assert!(got[0].0.starts_with("PUT /logs-bucket/cluster/shop/web/"));
            assert!(got[0].0.contains(".ndjson.gz "));
            assert!(
                got[0]
                    .1
                    .iter()
                    .any(|(k, v)| k == "authorization" && v.starts_with("AWS4-HMAC-SHA256"))
            );
            let mut dec = flate2::read::GzDecoder::new(&got[0].2[..]);
            let mut plain = String::new();
            dec.read_to_string(&mut plain).unwrap();
            let lines: Vec<&str> = plain.lines().collect();
            assert_eq!(lines.len(), 2);
            let r0: LogRecord = serde_json::from_str(lines[0]).unwrap();
            assert_eq!(r0.line, batch[0].line);
        }
        s3_srv.abort();

        // 4. Syslog TCP
        let tcp_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let tcp_addr = tcp_listener.local_addr().unwrap();
        let tcp_reader = tokio::spawn(async move {
            let (mut s, _) = tcp_listener.accept().await.unwrap();
            let mut buf = String::new();
            s.read_to_string(&mut buf).await.unwrap();
            buf
        });
        deliver_syslog(
            &tcp_addr.to_string(),
            SyslogProtocol::Tcp,
            None,
            SyslogFacility::Local0,
            Some("legion-test"),
            &batch,
        )
        .await
        .unwrap();
        let received = tcp_reader.await.unwrap();
        let lines: Vec<&str> = received.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(
            lines[0].starts_with("<134>1 "),
            "expected local0.info PRI 134: {}",
            lines[0]
        );
        assert!(
            lines[1].starts_with("<131>1 "),
            "expected local0.err PRI 131: {}",
            lines[1]
        );
        assert!(lines[0].contains("legion-test"));
        assert!(lines[0].contains(&batch[0].line));
    }
}
