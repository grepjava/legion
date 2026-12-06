//! What tasks use, as agents report it with their heartbeats. Only the
//! leader's table is read, by the autoscaler and `Cluster.Usage`, and its
//! history, a sample every [`STEP`] for the last [`HISTORY`], by
//! `Cluster.UsageHistory`; none of it is stored, and a new leader starts
//! empty.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::Mutex;
use std::time::Duration;

use legion_api::dispatch::{
    LATENCY_BUCKET_COUNT, NodeTelemetry, ServiceIngressMetrics, TaskUsage, p95_from_buckets,
};
use legion_api::logsink::{LogSinkReport, NodeLogSinkStatus};
use legion_api::replication::MemberReport;
use tokio::time::Instant;

/// Reports older than this are left out: the task stopped, or its node
/// stopped reporting.
pub const FRESH: Duration = Duration::from_secs(60);

/// The most tasks one heartbeat reports on that are believed.
const MAX_REPORTED: usize = 4096;

/// How far back the history goes.
pub const HISTORY: Duration = Duration::from_secs(3600);
/// How often the history takes a sample of each task.
pub const STEP: Duration = Duration::from_secs(15);

#[derive(Default)]
pub struct Usage {
    /// By `namespace/task`: what the node reported, and when.
    tasks: Mutex<HashMap<String, Report>>,
    /// By `namespace/task`: its node and samples, oldest first.
    history: Mutex<HashMap<String, Series>>,
    /// By node name: latest ZFS/network/volume telemetry and when reported.
    nodes: Mutex<HashMap<String, (Instant, NodeTelemetry)>>,
    /// By node name: 1-hour history of ZFS & network samples.
    node_history: Mutex<HashMap<String, VecDeque<(Instant, NodeSample)>>>,
    /// Counts the reports taken, so those who follow usage (WatchUsage)
    /// look again when one comes rather than asking on a timer.
    reported: tokio::sync::watch::Sender<u64>,
    /// On a follower, the nodes' telemetry as the leader last sent it
    /// (`mirror::run`), the agents reporting to the leader alone: kept as
    /// sent, the leader sending it again when it changes, and dropped when
    /// the follower stops following.
    mirrored: Mutex<BTreeMap<String, NodeTelemetry>>,
    /// By `namespace/task`: what the node last said of each member of a
    /// replicated database, and when (DESIGN.md §6.9).
    members: Mutex<HashMap<String, (String, Instant, MemberReport)>>,
    /// By node name: latest per-Service HTTP ingress metrics from that node's
    /// Route proxy and when reported (DESIGN.md §6.13).
    ingress: Mutex<HashMap<String, (Instant, Vec<ServiceIngressMetrics>)>>,
    /// By `(namespace, service)`: latest `Dispatcher.WakeService` timestamp for
    /// scale-to-zero Services (DESIGN.md §6.13).
    wakes: Mutex<HashMap<(String, String), Instant>>,
    /// Bumped whenever a scale-to-zero wake or active ingress report arrives so
    /// the controller loop runs promptly instead of waiting for its 5s period.
    wake_seq: tokio::sync::watch::Sender<u64>,
    /// By node name: latest per-LogSink delivery stats reported by protocol-10
    /// agents and when reported (DESIGN.md §6.15).
    logsinks: Mutex<HashMap<String, (Instant, Vec<LogSinkReport>)>>,
}

/// Cluster-wide HTTP ingress metrics aggregated across all reporting nodes for
/// a single Service (DESIGN.md §6.13).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AggregatedIngress {
    pub rps: f64,
    pub in_flight: u32,
    pub p95_latency_ms: Option<u32>,
}

/// Host ZFS & network sample at a moment, in milliseconds since the epoch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NodeSample {
    pub at_ms: i64,
    pub zfs_used_bytes: u64,
    pub zfs_avail_bytes: u64,
    pub net_rx_bps: u64,
    pub net_tx_bps: u64,
    /// The pool's bytes read and written and its read and write operations,
    /// per second.
    pub zfs_read_bps: u64,
    pub zfs_write_bps: u64,
    pub zfs_read_iops: u64,
    pub zfs_write_iops: u64,
}

/// What a task used at a moment, in milliseconds since the epoch.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sample {
    pub at_ms: i64,
    pub cpu: f32,
    pub memory: u64,
}

struct Series {
    node: String,
    samples: VecDeque<(Instant, Sample)>,
}

#[derive(Clone)]
struct Report {
    node: String,
    usage: TaskUsage,
    at: Instant,
}

impl Usage {
    /// What `node` says of its members of replicated databases: only of
    /// tasks `runs_on` says are on it.
    pub fn record_members(
        &self,
        node: &str,
        reports: Vec<MemberReport>,
        runs_on: impl Fn(&str) -> bool,
    ) {
        let now = Instant::now();
        let mut members = self.members.lock().unwrap();
        members.retain(|_, (_, at, _)| now.duration_since(*at) < FRESH);
        for r in reports {
            if runs_on(&r.task) {
                members.insert(r.task.clone(), (node.to_owned(), now, r));
            }
        }
    }

    /// The members' reports, by `namespace/task`, with their node and age.
    pub fn members(&self) -> BTreeMap<String, (String, Duration, MemberReport)> {
        let now = Instant::now();
        self.members
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, (_, at, _))| now.duration_since(*at) < FRESH)
            .map(|(k, (node, at, r))| {
                (
                    k.clone(),
                    (node.clone(), now.duration_since(*at), r.clone()),
                )
            })
            .collect()
    }

    /// Subscribes to immediate wake signals (scale-to-zero `WakeService` RPCs
    /// and active ingress traffic reports) for the leader's controller loop.
    pub fn wake_events(&self) -> tokio::sync::watch::Receiver<u64> {
        self.wake_seq.subscribe()
    }

    fn signal_wake(&self) {
        self.wake_seq.send_modify(|n| *n = n.wrapping_add(1));
    }

    /// Records per-Service HTTP ingress metrics reported by `node`'s Route proxy.
    pub fn record_ingress(&self, node: &str, reported: Vec<ServiceIngressMetrics>) {
        let now = Instant::now();
        let mut active = false;
        let sanitized: Vec<ServiceIngressMetrics> = reported
            .into_iter()
            .take(MAX_REPORTED)
            .filter_map(|mut m| {
                if !m.rps.is_finite()
                    || m.rps < 0.0
                    || m.namespace.is_empty()
                    || m.service.is_empty()
                {
                    return None;
                }
                if m.rps > 0.0 || m.in_flight > 0 {
                    active = true;
                }
                m.rps = m.rps.max(0.0);
                Some(m)
            })
            .collect();
        let mut ingress = self.ingress.lock().unwrap();
        ingress.retain(|_, (at, _)| now.duration_since(*at) < FRESH);
        if sanitized.is_empty() {
            ingress.remove(node);
        } else {
            ingress.insert(node.to_owned(), (now, sanitized));
        }
        drop(ingress);
        if active {
            self.signal_wake();
        }
    }

    /// Aggregates fresh per-Service HTTP ingress metrics across all nodes:
    /// summing RPS, summing in-flight counts, and summing latency histograms to
    /// derive a cluster-wide approximate p95 latency.
    pub fn ingress(&self) -> BTreeMap<(String, String), AggregatedIngress> {
        let now = Instant::now();
        let guard = self.ingress.lock().unwrap();
        let mut accum: BTreeMap<(String, String), (f64, u32, [u64; LATENCY_BUCKET_COUNT])> =
            BTreeMap::new();
        for (at, list) in guard.values() {
            if now.duration_since(*at) >= FRESH {
                continue;
            }
            for m in list {
                let entry = accum
                    .entry((m.namespace.clone(), m.service.clone()))
                    .or_insert((0.0, 0, [0; LATENCY_BUCKET_COUNT]));
                entry.0 += m.rps;
                entry.1 = entry.1.saturating_add(m.in_flight);
                for (dst, src) in entry.2.iter_mut().zip(m.latency_buckets.iter()) {
                    *dst = dst.saturating_add(*src);
                }
            }
        }
        accum
            .into_iter()
            .map(|(k, (rps, in_flight, buckets))| {
                (
                    k,
                    AggregatedIngress {
                        rps,
                        in_flight,
                        p95_latency_ms: p95_from_buckets(&buckets),
                    },
                )
            })
            .collect()
    }

    /// Records an immediate wake-up request from an ingress proxy for a
    /// scale-to-zero Service and notifies the controller loop.
    pub fn record_wake(&self, namespace: &str, service: &str) {
        let now = Instant::now();
        let mut wakes = self.wakes.lock().unwrap();
        wakes.retain(|_, at| now.duration_since(*at) < Duration::from_secs(300));
        wakes.insert((namespace.to_owned(), service.to_owned()), now);
        drop(wakes);
        self.signal_wake();
    }

    /// Records per-LogSink delivery stats reported by `node` (DESIGN.md §6.15).
    pub fn record_logsinks(&self, node: &str, reported: Vec<LogSinkReport>) {
        let now = Instant::now();
        let sanitized: Vec<LogSinkReport> = reported
            .into_iter()
            .take(MAX_REPORTED)
            .filter(|r| !r.namespace.is_empty() && !r.name.is_empty())
            .collect();
        let mut map = self.logsinks.lock().unwrap();
        map.retain(|_, (at, _)| now.duration_since(*at) < FRESH);
        if sanitized.is_empty() {
            map.remove(node);
        } else {
            map.insert(node.to_owned(), (now, sanitized));
        }
    }

    /// Fresh per-LogSink delivery stats by `(namespace, sink, node)`.
    pub fn logsinks(&self) -> BTreeMap<(String, String, String), NodeLogSinkStatus> {
        let now = Instant::now();
        let guard = self.logsinks.lock().unwrap();
        let mut out = BTreeMap::new();
        for (node, (at, list)) in guard.iter() {
            if now.duration_since(*at) >= FRESH {
                continue;
            }
            for r in list {
                out.insert(
                    (r.namespace.clone(), r.name.clone(), node.clone()),
                    r.status.clone(),
                );
            }
        }
        out
    }

    /// Recent wake-up timestamps by `(namespace, service)`.
    pub fn wakes(&self) -> BTreeMap<(String, String), Instant> {
        let now = Instant::now();
        self.wakes
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, at)| now.duration_since(**at) < Duration::from_secs(300))
            .map(|(k, at)| (k.clone(), *at))
            .collect()
    }

    /// Changes each time a node's report is taken: each heartbeat, its
    /// CARP states and certificate's CA taken before (`Dispatcher::heartbeat`).
    pub fn reports(&self) -> tokio::sync::watch::Receiver<u64> {
        self.reported.subscribe()
    }

    fn taken(&self) {
        self.reported.send_modify(|n| *n = n.wrapping_add(1));
    }

    /// What `node` reports of its tasks, by `namespace/task`: only those
    /// `runs_on` says are on `node`, and only usage that is a number of
    /// both kinds, so no node speaks for another's tasks or feeds the
    /// autoscaler nonsense.
    pub fn record(
        &self,
        node: &str,
        reported: impl IntoIterator<Item = (String, TaskUsage)>,
        runs_on: impl Fn(&str) -> bool,
    ) {
        let at_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as i64);
        self.record_at(node, reported, runs_on, Instant::now(), at_ms);
    }

    pub(crate) fn record_at(
        &self,
        node: &str,
        reported: impl IntoIterator<Item = (String, TaskUsage)>,
        runs_on: impl Fn(&str) -> bool,
        now: Instant,
        at_ms: i64,
    ) {
        let mut tasks = self.tasks.lock().unwrap();
        let mut history = self.history.lock().unwrap();
        tasks.retain(|_, r| now.duration_since(r.at) < FRESH);
        history.retain(|_, s| {
            while s
                .samples
                .front()
                .is_some_and(|(t, _)| now.duration_since(*t) > HISTORY)
            {
                s.samples.pop_front();
            }
            !s.samples.is_empty()
        });
        for (task, usage) in reported.into_iter().take(MAX_REPORTED) {
            if !usage.cpu.is_finite() || usage.cpu < 0.0 || !runs_on(&task) {
                continue;
            }
            let series = history.entry(task.clone()).or_insert_with(|| Series {
                node: node.to_owned(),
                samples: VecDeque::new(),
            });
            if series
                .samples
                .back()
                .is_none_or(|(t, _)| now.duration_since(*t) >= STEP)
            {
                series.node = node.to_owned();
                series.samples.push_back((
                    now,
                    Sample {
                        at_ms,
                        cpu: usage.cpu as f32,
                        memory: usage.memory,
                    },
                ));
            }
            let report = Report {
                node: node.to_owned(),
                usage,
                at: now,
            };
            tasks.insert(task, report);
        }
        drop((tasks, history));
        self.taken();
    }

    /// Each task's samples within [`HISTORY`], oldest first, by
    /// `namespace/task`, with the node that took the last.
    pub fn history(&self) -> BTreeMap<String, (String, Vec<Sample>)> {
        self.history_at(Instant::now())
    }

    fn history_at(&self, now: Instant) -> BTreeMap<String, (String, Vec<Sample>)> {
        self.history
            .lock()
            .unwrap()
            .iter()
            .map(|(task, s)| {
                let samples = s
                    .samples
                    .iter()
                    .filter(|(t, _)| now.duration_since(*t) <= HISTORY)
                    .map(|(_, sample)| *sample)
                    .collect::<Vec<_>>();
                (task.clone(), (s.node.clone(), samples))
            })
            .filter(|(_, (_, samples))| !samples.is_empty())
            .collect()
    }

    /// The fresh reports, by `namespace/task`, with the node that made
    /// each: only a task's own node is believed.
    pub fn fresh(&self) -> BTreeMap<String, (String, TaskUsage)> {
        let now = Instant::now();
        self.tasks
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, r)| now.duration_since(r.at) < FRESH)
            .map(|(task, r)| (task.clone(), (r.node.clone(), r.usage)))
            .collect()
    }

    /// Records `node`'s host ZFS, volume ZFS and network telemetry. Only
    /// volumes `holds_volume` says belong to `node` are kept.
    pub fn record_node(
        &self,
        node: &str,
        mut telemetry: NodeTelemetry,
        holds_volume: impl Fn(&str, &str) -> bool,
    ) {
        let now = Instant::now();
        let at_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as i64);
        telemetry.volumes.truncate(MAX_REPORTED);
        telemetry
            .volumes
            .retain(|v| holds_volume(&v.namespace, &v.volume));
        let mut nodes = self.nodes.lock().unwrap();
        let mut hist = self.node_history.lock().unwrap();
        nodes.retain(|_, (at, _)| now.duration_since(*at) < FRESH);
        hist.retain(|_, q| {
            while q
                .front()
                .is_some_and(|(t, _)| now.duration_since(*t) > HISTORY)
            {
                q.pop_front();
            }
            !q.is_empty()
        });
        let q = hist.entry(node.to_owned()).or_default();
        if q.back().is_none_or(|(t, _)| now.duration_since(*t) >= STEP) {
            q.push_back((
                now,
                NodeSample {
                    at_ms,
                    zfs_used_bytes: telemetry.zfs_used_bytes,
                    zfs_avail_bytes: telemetry.zfs_avail_bytes,
                    net_rx_bps: telemetry.net_rx_bps,
                    net_tx_bps: telemetry.net_tx_bps,
                    zfs_read_bps: telemetry.zfs_read_bps,
                    zfs_write_bps: telemetry.zfs_write_bps,
                    zfs_read_iops: telemetry.zfs_read_iops,
                    zfs_write_iops: telemetry.zfs_write_iops,
                },
            ));
        }
        nodes.insert(node.to_owned(), (now, telemetry));
        drop((nodes, hist));
        self.taken();
    }

    /// Fresh host & volume telemetry by node name: what the agents
    /// reported here, over what was mirrored from the leader.
    pub fn fresh_nodes(&self) -> BTreeMap<String, NodeTelemetry> {
        let now = Instant::now();
        let mut out = self.mirrored.lock().unwrap().clone();
        out.extend(
            self.nodes
                .lock()
                .unwrap()
                .iter()
                .filter(|(_, (at, _))| now.duration_since(*at) < FRESH)
                .map(|(n, (_, t))| (n.clone(), t.clone())),
        );
        out
    }

    /// Takes the leader's node telemetry as it sent it, all of it, in
    /// place of what it sent before; none once the follower stops
    /// following.
    pub fn mirror(&self, nodes: BTreeMap<String, NodeTelemetry>) {
        *self.mirrored.lock().unwrap() = nodes;
    }

    /// Fresh `(used_bytes, avail_bytes)` by `namespace/volume`.
    pub fn volume_space(&self) -> HashMap<String, (u64, u64)> {
        let mut out = HashMap::new();
        for t in self.fresh_nodes().values() {
            for v in &t.volumes {
                out.insert(
                    format!("{}/{}", v.namespace, v.volume),
                    (v.used_bytes, v.avail_bytes),
                );
            }
        }
        out
    }

    /// Each node's ZFS & network samples within [`HISTORY`], oldest first.
    pub fn node_history(&self) -> BTreeMap<String, Vec<NodeSample>> {
        let now = Instant::now();
        self.node_history
            .lock()
            .unwrap()
            .iter()
            .map(|(node, q)| {
                let samples = q
                    .iter()
                    .filter(|(t, _)| now.duration_since(*t) <= HISTORY)
                    .map(|(_, s)| *s)
                    .collect::<Vec<_>>();
                (node.clone(), samples)
            })
            .filter(|(_, s)| !s.is_empty())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tasks_node_is_not_spoken_for_by_another() {
        let u = Usage::default();
        let used = |cpu| TaskUsage { cpu, memory: 1 };
        // a/web-1 runs on w1.
        let on = |node: &'static str| move |task: &str| task != "a/web-1" || node == "w1";
        u.record("w2", [("a/web-1".to_owned(), used(99.0))], on("w2"));
        u.record("w1", [("a/web-1".to_owned(), used(10.0))], on("w1"));
        u.record("w2", [("a/web-1".to_owned(), used(99.0))], on("w2"));
        let fresh = u.fresh();
        assert_eq!(fresh["a/web-1"].0, "w1");
        assert_eq!(fresh["a/web-1"].1.cpu, 10.0);
        // Usage that is no number of percent is not believed.
        for cpu in [f64::NAN, f64::INFINITY, -1.0] {
            u.record("w1", [("a/web-1".to_owned(), used(cpu))], on("w1"));
        }
        assert_eq!(u.fresh()["a/web-1"].1.cpu, 10.0);
        // And a heartbeat reports on so many tasks at most.
        u.record(
            "w3",
            (0..2 * MAX_REPORTED).map(|n| (format!("b/t-{n}"), used(1.0))),
            on("w3"),
        );
        assert_eq!(u.fresh().len(), 1 + MAX_REPORTED);
    }

    #[test]
    fn the_history_keeps_a_sample_a_step_for_an_hour() {
        let u = Usage::default();
        let used = |cpu| TaskUsage { cpu, memory: 7 };
        let any = |_: &str| true;
        let start = Instant::now();
        let mut now = start;
        // Heartbeats every 2 s: one sample each step.
        for i in 0..(STEP.as_secs() as u32 * 3 / 2) {
            u.record_at(
                "w1",
                [("a/web-1".to_owned(), used(f64::from(i)))],
                any,
                now,
                0,
            );
            now += Duration::from_secs(2);
        }
        let h = u.history_at(now);
        let (node, samples) = &h["a/web-1"];
        assert_eq!(node, "w1");
        assert_eq!(samples.len(), 3, "{samples:?}");
        assert_eq!(samples[0].cpu, 0.0);
        assert_eq!(samples[1].cpu, 8.0);
        assert_eq!(samples[0].memory, 7);
        // An hour later, a task no longer reported has none left.
        now += HISTORY + STEP;
        u.record_at("w1", [("a/web-2".to_owned(), used(1.0))], any, now, 0);
        assert!(!u.history_at(now).contains_key("a/web-1"));
        assert_eq!(u.history_at(now)["a/web-2"].1.len(), 1);
    }
}
