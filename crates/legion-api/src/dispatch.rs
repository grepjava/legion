//! What managers and agents exchange over the dispatcher (DESIGN.md §3.4):
//! the tasks assigned to a node, every service's endpoints, the nodes of
//! the WireGuard mesh, network policy, and the outcome of claiming a
//! volume. These travel as JSON inside the dispatcher's messages.

use std::collections::BTreeMap;
use std::net::Ipv4Addr;

use serde::{Deserialize, Serialize};

use crate::ObjectKey;
use crate::policy::{Isolation, NetworkPolicySpec};
use crate::service::Protocol;
use crate::task::{TaskSpec, TaskStatus};
use crate::volume::VolumeSpec;

/// A task assigned to a node.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Assignment {
    pub key: ObjectKey,
    /// Identifies this run; a task recreated under the same name gets a new
    /// uid.
    pub uid: String,
    pub spec: TaskSpec,
    pub status: TaskStatus,
    /// Merged labels from the owning Service/Job and the Task itself, used by
    /// protocol-10 agents to match `LogSink.spec.selector` (DESIGN.md §6.15).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub labels: BTreeMap<String, String>,
}

/// Every resolved `LogSink` active for a node (DESIGN.md §6.15).
pub type LogSinks = Vec<crate::logsink::ResolvedLogSink>;

/// Every task assigned to a node, by uid.
pub type Assignments = BTreeMap<String, Assignment>;

/// A service's addresses, for DNS and load balancing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceEndpoints {
    pub namespace: String,
    pub name: String,
    pub uid: String,
    /// The Service's labels, which network policies select by.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub labels: BTreeMap<String, String>,
    pub vip: Option<Ipv4Addr>,
    pub ports: Vec<EndpointPort>,
    /// Addresses of the service's ready tasks, in order.
    pub ready: Vec<Ipv4Addr>,
    /// Addresses of its running tasks, ready or not, and of those still
    /// starting whose pod has its address (their init containers run), in
    /// order: network policy's sources.
    pub alive: Vec<Ipv4Addr>,
    /// A stateful service's ready tasks, by ordinal.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub ordinals: BTreeMap<u32, Ipv4Addr>,
    /// A Job's running tasks (`alive`), not a Service: there only for
    /// network policy, which counts them in their namespace.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub job: bool,
    /// Its load balancer address, and the nodes that hold it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load_balancer: Option<LoadBalancerHolders>,
    /// Present when this Service has `autoscale.min == 0` (and is neither
    /// stopped nor paused): instructs protocol-9 ingress proxies to hold
    /// incoming HTTP requests and wake a replica when `ready` is empty
    /// (DESIGN.md §6.13).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale_to_zero: Option<ScaleToZeroEndpoint>,
}

/// Scale-to-zero wake parameters pushed to ingress proxies via `ServiceEndpoints`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScaleToZeroEndpoint {
    /// Maximum milliseconds the proxy holds an incoming request while waking.
    pub wake_timeout_ms: u64,
    /// Maximum concurrent requests queued per node while waking this service.
    pub max_wake_queue: u32,
}

/// A service's load balancer address and its CARP virtual host, with the
/// nodes that may hold it: each its CARP skew, the lowest the master.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoadBalancerHolders {
    pub address: Ipv4Addr,
    pub vhid: u8,
    pub password: String,
    pub skews: BTreeMap<String, u8>,
}

/// A service port, resolved against the pod.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EndpointPort {
    pub protocol: Protocol,
    pub port: u16,
    /// The tasks' port.
    pub target: u16,
    /// Where it is published, if it is.
    pub published: Option<u16>,
}

/// Every service in the cluster, by namespace and name.
pub type Endpoints = Vec<ServiceEndpoints>;

/// What may reach which tasks, cluster-wide (DESIGN.md §5.6).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Policies {
    /// Namespaces whose isolation is not the default.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub isolation: BTreeMap<String, Isolation>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub policies: Vec<NamespacedPolicy>,
}

impl Policies {
    pub fn isolation(&self, namespace: &str) -> Isolation {
        self.isolation.get(namespace).copied().unwrap_or_default()
    }
}

/// A `NetworkPolicy`, with where it applies.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NamespacedPolicy {
    pub namespace: String,
    pub name: String,
    pub spec: NetworkPolicySpec,
}

/// A `Route`, with its namespace (DESIGN.md §5.8).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NamespacedRoute {
    pub namespace: String,
    pub name: String,
    /// Without `tls.acme`, which the proxies have no use for.
    pub spec: crate::route::RouteSpec,
    /// The HTTP-01 challenges the proxies answer for the route's host,
    /// token to key authorization, while the leader orders its
    /// certificate.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub challenges: std::collections::BTreeMap<String, String>,
}

/// Every route in the cluster.
pub type Routes = Vec<NamespacedRoute>;

/// A node of the WireGuard mesh (DESIGN.md §5.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Peer {
    pub node: String,
    pub public_key: String,
    /// `host:port`, if the node gave one.
    pub endpoint: Option<String>,
    /// The node's pod subnet, e.g. `10.200.3.0/24`.
    pub pod_cidr: String,
    /// Behind a NAT no other node gets through ([`crate::node::WireGuard`]).
    #[serde(default)]
    pub nat: bool,
    /// Relays between nodes behind NAT.
    #[serde(default)]
    pub relay: bool,
}

/// Every node with a pod subnet and a WireGuard key, by name.
pub type Peers = Vec<Peer>;

/// The outcome of claiming a volume for a node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum VolumeClaim {
    /// The volume is the node's now, or was already.
    Claimed(Box<VolumeSpec>),
    Missing,
    /// Another node holds the volume's data.
    Elsewhere(String),
}

/// What a running task's containers use together, as its node last read
/// it from rctl.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct TaskUsage {
    /// In percent of one CPU.
    pub cpu: f64,
    pub memory: u64,
}

/// ZFS space of one claimed volume dataset (`<zfs root>/volumes/<ns>/<name>`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VolumeTelemetry {
    pub namespace: String,
    pub volume: String,
    pub used_bytes: u64,
    pub avail_bytes: u64,
}

/// Host-level ZFS pool space and I/O, per-volume space, and network
/// throughput reported by an agent with its heartbeats.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeTelemetry {
    pub zfs_used_bytes: u64,
    pub zfs_avail_bytes: u64,
    pub net_rx_bps: u64,
    pub net_tx_bps: u64,
    /// The ZFS root's pool's reads and writes, in bytes and operations per
    /// second; 0 where the pool's counters cannot be read.
    #[serde(default)]
    pub zfs_read_bps: u64,
    #[serde(default)]
    pub zfs_write_bps: u64,
    #[serde(default)]
    pub zfs_read_iops: u64,
    #[serde(default)]
    pub zfs_write_iops: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub volumes: Vec<VolumeTelemetry>,
    /// Of `zfs_used_bytes`: the image store's and the tasks' roots'.
    #[serde(default)]
    pub images_bytes: u64,
    #[serde(default)]
    pub jails_bytes: u64,
    /// `legion local`'s store, outside Legion's ZFS root; 0 without one.
    #[serde(default)]
    pub build_bytes: u64,
    /// The host's load averages over 1, 5 and 15 minutes, in hundredths.
    #[serde(default)]
    pub load: [u32; 3],
}

/// `vm.loadavg` (`{ 0.14 0.10 0.08 }`) in hundredths.
pub fn parse_loadavg(raw: &str) -> Option<[u32; 3]> {
    let mut n = raw
        .split(|c: char| c.is_whitespace() || c == '{' || c == '}')
        .filter(|w| !w.is_empty())
        .map(|w| w.parse::<f64>().ok().map(|f| (f * 100.0).round() as u32));
    Some([n.next()??, n.next()??, n.next()??])
}

/// Upper bounds (in milliseconds) for the 16 finite ingress latency histogram
/// buckets; index 16 counts requests slower than 30 000 ms (+Inf).
pub const LATENCY_BUCKETS_MS: [u32; 16] = [
    1, 2, 5, 10, 25, 50, 100, 200, 350, 500, 750, 1000, 2000, 5000, 10000, 30000,
];

/// Total number of latency histogram buckets (16 finite + 1 overflow).
pub const LATENCY_BUCKET_COUNT: usize = 17;

/// Maps an observed latency in milliseconds to its histogram bucket index.
pub fn latency_bucket(ms: u64) -> usize {
    for (i, &bound) in LATENCY_BUCKETS_MS.iter().enumerate() {
        if ms <= u64::from(bound) {
            return i;
        }
    }
    LATENCY_BUCKETS_MS.len()
}

/// Computes an approximate 95th-percentile latency (in milliseconds) from a
/// histogram summed across one or more ingress proxies. Returns `None` when no
/// samples were recorded.
pub fn p95_from_buckets(buckets: &[u64; LATENCY_BUCKET_COUNT]) -> Option<u32> {
    let total: u64 = buckets.iter().sum();
    if total == 0 {
        return None;
    }
    let threshold = ((total as f64) * 0.95).ceil() as u64;
    let mut seen = 0u64;
    for (i, &count) in buckets.iter().enumerate() {
        seen = seen.saturating_add(count);
        if seen >= threshold {
            return Some(LATENCY_BUCKETS_MS.get(i).copied().unwrap_or(30_000));
        }
    }
    Some(30_000)
}

/// Per-Service HTTP ingress metrics reported by a node's `Route` proxy on each
/// heartbeat (DESIGN.md §6.13).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceIngressMetrics {
    pub namespace: String,
    pub service: String,
    /// Requests per second routed to this service on this node over the
    /// sliding window.
    pub rps: f64,
    /// Concurrent in-flight HTTP requests (including wake-queued requests)
    /// currently held by this node's ingress proxy.
    pub in_flight: u32,
    /// Millisecond latency histogram counts over the sliding window.
    #[serde(default)]
    pub latency_buckets: [u64; LATENCY_BUCKET_COUNT],
}

#[cfg(test)]
mod load_tests {
    #[test]
    fn the_load_average_is_read_in_hundredths() {
        assert_eq!(
            super::parse_loadavg("{ 0.14 0.10 2.08 }"),
            Some([14, 10, 208])
        );
        assert_eq!(super::parse_loadavg("{ 0.14 }"), None);
        assert_eq!(super::parse_loadavg(""), None);
    }

    #[test]
    fn latency_histogram_and_p95() {
        assert_eq!(
            super::p95_from_buckets(&[0; super::LATENCY_BUCKET_COUNT]),
            None
        );
        let mut b = [0u64; super::LATENCY_BUCKET_COUNT];
        // 90 requests at 10ms, 10 requests at 200ms -> p95 is in 200ms bucket.
        b[super::latency_bucket(10)] += 90;
        b[super::latency_bucket(180)] += 10;
        assert_eq!(super::p95_from_buckets(&b), Some(200));
        // Overflow bucket clamps to 30_000 ms.
        let mut slow = [0u64; super::LATENCY_BUCKET_COUNT];
        slow[super::latency_bucket(45_000)] = 1;
        assert_eq!(super::p95_from_buckets(&slow), Some(30_000));
    }
}
