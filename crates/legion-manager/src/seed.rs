//! ZFS-native database replica seeding (`seedFromSnapshot`, DESIGN.md §6.9),
//! run by the leader: when a replicated stateful Service's plugin advertises
//! `capabilities.seedFromSnapshot: true` and a new replica member lacks its
//! ZFS claim Volume(s), the leader snapshots a healthy existing member's
//! Volume (preferring a healthy streaming replica so the primary stays
//! untouched, else the primary), streams it to the target node via resumable
//! `zfs send | recv` (`SeedSend` / `SeedReceive`), cleans up the temporary
//! snapshot on both nodes, and registers the new `Volume` in Raft. The
//! controller then starts the member's task with `seeded: true` so its
//! `prepare` regenerates per-member identity, crash-recovers if needed, and
//! catches up via WAL/binlog streaming.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use legion_api::node::{Availability, NodeSpec, NodeStatus};
use legion_api::replication::{ReplicationStatus, SeedPhase, SeedStatus, seed_snapshot, spi::Role};
use legion_api::service::{
    Constraint, NodeAttribute, ServiceMode, ServiceSpec, TaintEffect, claim_volume,
};
use legion_api::volume::{VolumeDriver, VolumeSpec, VolumeStatus};
use legion_api::{Kind, Object, ObjectKey};
use legion_proto::v1::session_frame::Frame;
use legion_proto::v1::session_open::Action;
use legion_proto::v1::{
    SeedReceive, SeedSend, SessionError, SessionFrame, SessionOffer, SessionOpen,
};
use legion_store::{Command, Outcome, Precondition, Store};
use tokio::task::JoinSet;
use tokio_stream::StreamExt;

use crate::backups::ready_nodes;
use crate::migrate::{backoff, pipe, resume_token};
use crate::session::Hub;

/// How often the leader checks for replica members waiting to be seeded.
const PERIOD: Duration = Duration::from_secs(2);
/// Consecutive failures before falling back to native database cloning.
const MAX_FAILURES: u32 = 3;
/// Timeout for dropping a temporary donor seed snapshot.
const DROP_WAIT: Duration = Duration::from_secs(30);

fn now_ms() -> i64 {
    crate::console::now_ms()
}

/// Key identifying one member's seeding task: `(service_key, member_name)`.
type SeedKey = (ObjectKey, String);

/// Outcome of one seeding attempt.
struct Done {
    service: ObjectKey,
    member: String,
    status: SeedStatus,
    failed: bool,
}

/// Whether `spec` and its observed `replication` status call for ZFS-native
/// snapshot seeding on missing replica slots.
pub(crate) fn wants_snapshot_seed(spec: &ServiceSpec, rep: Option<&ReplicationStatus>) -> bool {
    if spec.mode != ServiceMode::Stateful || spec.stopped {
        return false;
    }
    let Some(r) = spec.replication.as_ref() else {
        return false;
    };
    if r.seed_from_snapshot == Some(false) {
        return false;
    }
    if spec.pod.claims().next().is_none() {
        return false;
    }
    if r.seed_from_snapshot == Some(true) {
        // Explicit opt-in: hold replica slots even before primary boots, unless
        // the plugin already reported that it does not support snapshot seeding.
        return rep
            .and_then(|st| st.describe.as_ref())
            .is_none_or(|d| d.capabilities.seed_from_snapshot);
    }
    // Automatic mode: active once a primary is serving and the plugin reports
    // `capabilities.seedFromSnapshot: true`.
    rep.is_some_and(|st| {
        st.primary_position.is_some()
            && st
                .describe
                .as_ref()
                .is_some_and(|d| d.capabilities.seed_from_snapshot)
    })
}

/// A healthy existing member chosen to snapshot as the seed donor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Donor {
    pub ordinal: u32,
    pub member: String,
    pub node: String,
    /// `(claim_name, donor_volume_name)` for every claim of the Service.
    pub volumes: Vec<(String, String)>,
}

/// Picks the best donor member for `svc` whose claim Volumes all live on one
/// ready node (ZFS, not currently migrating). Prefers healthy streaming
/// replicas (furthest ahead first, ties to lowest ordinal) so the primary stays
/// untouched; falls back to the healthy primary.
pub(crate) fn pick_donor(
    svc: &str,
    ns: &str,
    replicas: u32,
    claims: &[String],
    rep: &ReplicationStatus,
    volumes: &HashMap<(String, String), (VolumeSpec, VolumeStatus)>,
    ready: &HashSet<String>,
) -> Option<Donor> {
    if claims.is_empty() || rep.primary_position.is_none() {
        return None;
    }
    let donor_for = |ord: u32| -> Option<Donor> {
        let member = format!("{svc}-{ord}");
        let mut node: Option<String> = None;
        let mut vols = Vec::with_capacity(claims.len());
        for claim in claims {
            let vname = claim_volume(claim, svc, ord);
            let (vspec, vstatus) = volumes.get(&(ns.to_owned(), vname.clone()))?;
            if vspec.driver != VolumeDriver::Zfs
                || vstatus.node.is_empty()
                || vstatus.migration.is_some()
                || !ready.contains(&vstatus.node)
            {
                return None;
            }
            match &node {
                None => node = Some(vstatus.node.clone()),
                Some(n) if *n != vstatus.node => return None,
                Some(_) => {}
            }
            vols.push((claim.clone(), vname));
        }
        Some(Donor {
            ordinal: ord,
            member,
            node: node?,
            volumes: vols,
        })
    };

    // 1. Prefer a healthy streaming replica (highest position, then lowest ordinal).
    let mut best_replica: Option<(legion_api::replication::spi::Position, u32, Donor)> = None;
    let mut primary_donor: Option<Donor> = None;

    for ord in 0..replicas {
        let member = format!("{svc}-{ord}");
        let Some(m) = rep.members.get(&member) else {
            continue;
        };
        if !m.status.healthy {
            continue;
        }
        if m.status.role == Role::Replica && m.status.streaming {
            if let Some(d) = donor_for(ord) {
                let pos = m.status.position.unwrap_or_default();
                let better = match &best_replica {
                    None => true,
                    Some((bp, bo, _)) => pos > *bp || (pos == *bp && ord < *bo),
                };
                if better {
                    best_replica = Some((pos, ord, d));
                }
            }
        } else if m.status.role == Role::Primary
            && primary_donor.is_none()
            && let Some(d) = donor_for(ord)
        {
            primary_donor = Some(d);
        }
    }

    best_replica.map(|(_, _, d)| d).or(primary_donor)
}

/// Checks whether `node` satisfies `spec.placement` constraints and tolerates
/// its `NoSchedule` / `NoExecute` taints.
fn node_eligible(node: &Object, spec: &ServiceSpec) -> bool {
    let Ok(nspec) = legion_api::parse::<NodeSpec>(&node.spec) else {
        return false;
    };
    if nspec.availability != Availability::Active {
        return false;
    }
    let nstatus: NodeStatus = serde_json::from_value(node.status.clone()).unwrap_or_default();
    for raw in &spec.placement.constraints {
        let Ok(c) = raw.parse::<Constraint>() else {
            return false;
        };
        let actual = match &c.attribute {
            NodeAttribute::Name => Some(node.metadata.name.as_str()),
            NodeAttribute::Hostname => Some(nstatus.hostname.as_str()),
            NodeAttribute::Role => Some(nspec.role.as_str()),
            NodeAttribute::Os => Some(nstatus.platform.os.as_str()),
            NodeAttribute::Arch => Some(nstatus.platform.arch.as_str()),
            NodeAttribute::Linux => Some(if nstatus.platform.linux {
                "true"
            } else {
                "false"
            }),
            NodeAttribute::Label(k) => node.metadata.labels.get(k).map(String::as_str),
        };
        if (actual == Some(c.value.as_str())) != c.equal {
            return false;
        }
    }
    for t in &nspec.taints {
        if matches!(t.effect, TaintEffect::NoSchedule | TaintEffect::NoExecute)
            && !t.tolerated_by(&spec.placement.tolerations)
        {
            return false;
        }
    }
    true
}

/// Picks an eligible ready active node for a new replica of `svc`, strongly
/// preferring nodes that do not already host another member of `svc` (spread
/// across nodes for HA), then fewest members, tie-broken by node name.
#[allow(clippy::too_many_arguments)]
pub(crate) fn pick_target_node(
    svc: &str,
    ns: &str,
    replicas: u32,
    claims: &[String],
    spec: &ServiceSpec,
    nodes: &[Object],
    ready: &HashSet<String>,
    volumes: &HashMap<(String, String), (VolumeSpec, VolumeStatus)>,
    seeding: &BTreeMap<String, SeedStatus>,
) -> Option<String> {
    let mut member_counts: HashMap<String, usize> = HashMap::new();
    if let Some(first_claim) = claims.first() {
        for ord in 0..replicas {
            let vname = claim_volume(first_claim, svc, ord);
            if let Some((_, vstatus)) = volumes.get(&(ns.to_owned(), vname))
                && !vstatus.node.is_empty()
            {
                *member_counts.entry(vstatus.node.clone()).or_default() += 1;
            }
        }
    }
    for ss in seeding.values() {
        if ss.phase == SeedPhase::Seeding && !ss.node.is_empty() {
            *member_counts.entry(ss.node.clone()).or_default() += 1;
        }
    }

    let mut candidates: Vec<(usize, String)> = nodes
        .iter()
        .filter(|n| ready.contains(&n.metadata.name) && node_eligible(n, spec))
        .map(|n| {
            let count = member_counts.get(&n.metadata.name).copied().unwrap_or(0);
            (count, n.metadata.name.clone())
        })
        .collect();
    candidates.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    candidates.into_iter().next().map(|(_, name)| name)
}

/// Runs while this manager leads: discovers missing replica Volumes on
/// `seedFromSnapshot`-capable Services and seeds them via ZFS send/recv.
pub(crate) async fn lead(store: &Store, hub: &Arc<Hub>, activity: &Arc<crate::activity::State>) {
    let mut runs: JoinSet<Done> = JoinSet::new();
    let mut running: HashSet<SeedKey> = HashSet::new();
    let mut failed: HashMap<SeedKey, i64> = HashMap::new();

    loop {
        while let Some(joined) = runs.try_join_next() {
            let Ok(done) = joined else { continue };
            let sk = (done.service.clone(), done.member.clone());
            running.remove(&sk);
            if done.failed {
                failed.insert(sk, now_ms());
            } else {
                failed.remove(&sk);
            }
            if let Err(e) = record_seed(store, &done.service, &done.member, done.status).await {
                tracing::debug!(service = %done.service, member = %done.member, "recording seed status: {e}");
            }
        }

        let services = match store.list(Kind::Service, None) {
            Ok(l) => l.objects,
            Err(e) => {
                tracing::warn!("seed: reading services: {e}");
                tokio::time::sleep(PERIOD).await;
                continue;
            }
        };
        let nodes = match store.list(Kind::Node, None) {
            Ok(l) => l.objects,
            Err(e) => {
                tracing::warn!("seed: reading nodes: {e}");
                tokio::time::sleep(PERIOD).await;
                continue;
            }
        };
        let ready = ready_nodes(store).unwrap_or_default();
        let volumes = read_volumes(store);
        let now = now_ms();

        for s in services {
            let Ok(spec) = legion_api::parse::<ServiceSpec>(&s.spec) else {
                continue;
            };
            let Some(rep_spec) = spec.replication.as_ref() else {
                continue;
            };
            if spec.mode != ServiceMode::Stateful || spec.stopped {
                continue;
            }
            let claims: Vec<String> = spec.pod.claims().map(|(n, _)| n.to_owned()).collect();
            if claims.is_empty() {
                continue;
            }
            let rep: Option<ReplicationStatus> = s
                .status
                .get("replication")
                .and_then(|v| serde_json::from_value(v.clone()).ok());
            let seeding: BTreeMap<String, SeedStatus> = s
                .status
                .get("seeding")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();

            let ns = s.metadata.namespace.clone();
            let svc = s.metadata.name.clone();
            let replicas = spec.replicas.unwrap_or(1);

            // If user explicitly opted in (`seedFromSnapshot: true`) but the
            // plugin advertised `seedFromSnapshot: false`, mark held slots as
            // Fallback so the controller releases them immediately.
            if rep_spec.seed_from_snapshot == Some(true)
                && rep
                    .as_ref()
                    .and_then(|st| st.describe.as_ref())
                    .is_some_and(|d| !d.capabilities.seed_from_snapshot)
            {
                let primary_name = rep
                    .as_ref()
                    .and_then(|st| st.primary.as_deref())
                    .unwrap_or("");
                for ord in 0..replicas {
                    let member = format!("{svc}-{ord}");
                    if member == primary_name || (primary_name.is_empty() && ord == 0) {
                        continue;
                    }
                    let primary_claim = claim_volume(&claims[0], &svc, ord);
                    if volumes.contains_key(&(ns.clone(), primary_claim)) {
                        continue;
                    }
                    if seeding
                        .get(&member)
                        .is_some_and(|st| st.phase == SeedPhase::Fallback)
                    {
                        continue;
                    }
                    let st = SeedStatus {
                        phase: SeedPhase::Fallback,
                        message: "plugin does not advertise seedFromSnapshot".into(),
                        at: now,
                        ..Default::default()
                    };
                    let _ = record_seed(store, &s.key(), &member, st).await;
                }
                continue;
            }

            if !wants_snapshot_seed(&spec, rep.as_ref()) {
                continue;
            }
            let Some(rep_status) = rep.as_ref() else {
                continue;
            };
            if rep_status.primary_position.is_none() {
                continue;
            }

            let primary_name = rep_status.primary.as_deref().unwrap_or("");
            // Seed missing replica slots one at a time or concurrently, respecting
            // node spread across already-running seeds.
            let mut planned_seeding = seeding.clone();

            for ord in 0..replicas {
                let member = format!("{svc}-{ord}");
                if member == primary_name || (primary_name.is_empty() && ord == 0) {
                    continue;
                }
                // Check if all claim Volumes for this ordinal already exist.
                let all_exist = claims
                    .iter()
                    .all(|c| volumes.contains_key(&(ns.clone(), claim_volume(c, &svc, ord))));
                if all_exist {
                    continue;
                }
                let prev = seeding.get(&member).cloned();
                if prev
                    .as_ref()
                    .is_some_and(|p| matches!(p.phase, SeedPhase::Fallback | SeedPhase::Seeded))
                {
                    continue;
                }
                let sk = (s.key(), member.clone());
                if running.contains(&sk) {
                    continue;
                }
                if let Some(last_fail) = failed.get(&sk) {
                    let tries = prev.as_ref().map_or(1, |p| p.failures.max(1));
                    if *last_fail + backoff(tries).as_millis() as i64 > now {
                        continue;
                    }
                }
                let Some(donor) =
                    pick_donor(&svc, &ns, replicas, &claims, rep_status, &volumes, &ready)
                else {
                    break;
                };
                let Some(target_node) = pick_target_node(
                    &svc,
                    &ns,
                    replicas,
                    &claims,
                    &spec,
                    &nodes,
                    &ready,
                    &volumes,
                    &planned_seeding,
                ) else {
                    break;
                };

                let first_target_vol = claim_volume(&claims[0], &svc, ord);
                let in_progress = SeedStatus {
                    from: donor.member.clone(),
                    from_node: donor.node.clone(),
                    node: target_node.clone(),
                    volume: first_target_vol.clone(),
                    phase: SeedPhase::Seeding,
                    bytes: 0,
                    failures: prev.as_ref().map_or(0, |p| p.failures),
                    message: String::new(),
                    at: now,
                };
                planned_seeding.insert(member.clone(), in_progress.clone());
                let _ = record_seed(store, &s.key(), &member, in_progress.clone()).await;

                running.insert(sk);
                let store = store.clone();
                let hub = hub.clone();
                let activity = activity.clone();
                let service_key = s.key();
                let spec_clone = spec.clone();
                let ns_clone = ns.clone();
                let svc_clone = svc.clone();
                let member_clone = member.clone();
                let existing_vols: HashSet<String> = claims
                    .iter()
                    .map(|c| claim_volume(c, &svc, ord))
                    .filter(|v| volumes.contains_key(&(ns.clone(), v.clone())))
                    .collect();

                runs.spawn(async move {
                    run_seed(
                        &store,
                        &hub,
                        &activity,
                        service_key,
                        &ns_clone,
                        &svc_clone,
                        &spec_clone,
                        ord,
                        member_clone,
                        donor,
                        target_node,
                        in_progress,
                        existing_vols,
                    )
                    .await
                });
            }
        }

        tokio::time::sleep(PERIOD).await;
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_seed(
    store: &Store,
    hub: &Arc<Hub>,
    activity: &Arc<crate::activity::State>,
    service: ObjectKey,
    ns: &str,
    svc: &str,
    spec: &ServiceSpec,
    ord: u32,
    member: String,
    donor: Donor,
    target_node: String,
    mut status: SeedStatus,
    existing_vols: HashSet<String>,
) -> Done {
    let op = activity.begin(
        legion_api::activity::OperationKind::ReplicaCopy,
        crate::audit::target("Service", ns, svc),
        format!(
            "seed replica {ns}/{member} from {} ({} -> {target_node})",
            donor.member, donor.node
        ),
        legion_api::activity::Stage::FullCopy,
        String::new(),
    );
    let counter = op.counter();
    let total = op.total();

    let mut total_bytes = 0u64;
    let mut err: Option<String> = None;

    for (claim_name, donor_vol) in &donor.volumes {
        let target_vol = claim_volume(claim_name, svc, ord);
        if existing_vols.contains(&target_vol) {
            continue;
        }
        let snap = seed_snapshot(&target_vol);
        tracing::info!(
            service = %service,
            member = %member,
            donor = %donor.member,
            from_node = %donor.node,
            to_node = %target_node,
            donor_volume = %donor_vol,
            target_volume = %target_vol,
            "seed: streaming ZFS snapshot"
        );
        match stream_seed(
            hub,
            ns,
            donor_vol,
            &target_vol,
            &snap,
            &donor.node,
            &target_node,
            counter,
            total,
        )
        .await
        {
            Ok(bytes) => {
                total_bytes = total_bytes.saturating_add(bytes);
                // Always remove the temporary seed snapshot from the donor once
                // the receiver has finished and mounted the dataset.
                if let Err(e) = drop_seed_snapshot(hub, ns, donor_vol, &snap, &donor.node).await {
                    tracing::warn!(
                        service = %service,
                        donor_volume = %donor_vol,
                        snapshot = %snap,
                        "seed: cleaning donor snapshot: {e}"
                    );
                }
                if let Err(e) =
                    register_volume(store, ns, svc, spec, claim_name, &target_vol, &target_node)
                        .await
                {
                    err = Some(e);
                    break;
                }
            }
            Err(e) => {
                // If the failure is permanent (older agent or non-ZFS) or we
                // reached the retry limit, drop the donor snapshot now so it
                // never holds back WAL/binlog or ZFS space.
                let permanent = is_permanent_error(&e) || status.failures + 1 >= MAX_FAILURES;
                if permanent {
                    let _ = drop_seed_snapshot(hub, ns, donor_vol, &snap, &donor.node).await;
                }
                err = Some(e);
                break;
            }
        }
    }

    status.at = now_ms();
    match err {
        None => {
            status.phase = SeedPhase::Seeded;
            status.bytes = total_bytes;
            status.failures = 0;
            status.message = String::new();
            op.finish(Ok(format!("seeded on {target_node}")));
            tracing::info!(
                service = %service,
                member = %member,
                donor = %donor.member,
                node = %target_node,
                bytes = total_bytes,
                "seed: replica Volume seeded from ZFS snapshot"
            );
            Done {
                service,
                member,
                status,
                failed: false,
            }
        }
        Some(e) => {
            status.failures += 1;
            let fallback = is_permanent_error(&e) || status.failures >= MAX_FAILURES;
            if fallback {
                status.phase = SeedPhase::Fallback;
                status.message = format!("{e}; falling back to database clone");
                tracing::warn!(
                    service = %service,
                    member = %member,
                    "seed: falling back to database clone after {} failure(s): {e}",
                    status.failures
                );
            } else {
                status.phase = SeedPhase::Seeding;
                status.message = crate::migrate::failed_note(&e, status.failures, status.at);
                tracing::warn!(
                    service = %service,
                    member = %member,
                    attempt = status.failures,
                    "seed: failed: {e}"
                );
            }
            op.finish(Err(e));
            Done {
                service,
                member,
                status,
                failed: !fallback,
            }
        }
    }
}

fn is_permanent_error(err: &str) -> bool {
    err.contains("no action")
        || err.contains("no ZFS pool")
        || err.contains("has data for the volume already")
}

/// Streams a resumable ZFS snapshot from `donor_vol` on `from_node` into
/// `target_vol` on `to_node`.
#[allow(clippy::too_many_arguments)]
async fn stream_seed(
    hub: &Arc<Hub>,
    ns: &str,
    donor_vol: &str,
    target_vol: &str,
    snap: &str,
    from_node: &str,
    to_node: &str,
    counter: &AtomicU64,
    total: &AtomicU64,
) -> Result<u64, String> {
    let token = resume_token(hub, ns, target_vol, to_node)
        .await
        .unwrap_or_default();
    if !token.is_empty() {
        tracing::info!(
            volume = target_vol,
            from = from_node,
            to = to_node,
            "seed: resuming cut-short snapshot transfer"
        );
        match transfer_once(
            hub, ns, donor_vol, target_vol, snap, from_node, to_node, &token, counter, total,
        )
        .await
        {
            Ok(bytes) => return Ok(bytes),
            Err(e) if e.contains(legion_api::volume::NOT_RESUMABLE) => {
                tracing::info!(
                    volume = target_vol,
                    "seed: starting fresh snapshot transfer: {e}"
                );
                counter.store(0, Ordering::Relaxed);
                total.store(0, Ordering::Relaxed);
            }
            Err(e) => return Err(e),
        }
    }
    transfer_once(
        hub, ns, donor_vol, target_vol, snap, from_node, to_node, "", counter, total,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn transfer_once(
    hub: &Arc<Hub>,
    ns: &str,
    donor_vol: &str,
    target_vol: &str,
    snap: &str,
    from_node: &str,
    to_node: &str,
    token: &str,
    counter: &AtomicU64,
    total: &AtomicU64,
) -> Result<u64, String> {
    let open = |action| SessionOffer {
        id: legion_pki::random_secret(),
        open: Some(SessionOpen {
            namespace: ns.to_owned(),
            action: Some(action),
            ..Default::default()
        }),
        ..Default::default()
    };
    let mut receiver = hub
        .offer(
            to_node,
            open(Action::SeedReceive(SeedReceive {
                volume: target_vol.to_owned(),
                snapshot: snap.to_owned(),
                resume: !token.is_empty(),
            })),
        )
        .await
        .map_err(|e| e.message().to_owned())?;
    let mut sender = hub
        .offer(
            from_node,
            open(Action::SeedSend(SeedSend {
                volume: donor_vol.to_owned(),
                snapshot: snap.to_owned(),
                resume_token: token.to_owned(),
                drop: false,
            })),
        )
        .await
        .map_err(|e| e.message().to_owned())?;
    let result = pipe(
        &mut sender.from_agent,
        &mut receiver.from_agent,
        &receiver.to_agent,
        from_node,
        to_node,
        Some(counter),
        Some(total),
    )
    .await;
    if let Err(e) = &result {
        let _ = receiver.to_agent.try_send(Ok(SessionFrame {
            frame: Some(Frame::Error(SessionError {
                code: tonic::Code::Aborted as i32,
                message: e.clone(),
            })),
        }));
    }
    result
}

/// Destroys the temporary seed snapshot `snap` on `donor_vol` at `from_node`.
async fn drop_seed_snapshot(
    hub: &Arc<Hub>,
    ns: &str,
    donor_vol: &str,
    snap: &str,
    from_node: &str,
) -> Result<(), String> {
    let offer = SessionOffer {
        id: legion_pki::random_secret(),
        open: Some(SessionOpen {
            namespace: ns.to_owned(),
            action: Some(Action::SeedSend(SeedSend {
                volume: donor_vol.to_owned(),
                snapshot: snap.to_owned(),
                resume_token: String::new(),
                drop: true,
            })),
            ..Default::default()
        }),
        ..Default::default()
    };
    let drop_op = async {
        let mut a = hub
            .offer(from_node, offer)
            .await
            .map_err(|e| e.message().to_owned())?;
        loop {
            match a.from_agent.next().await {
                Some(Ok(SessionFrame {
                    frame: Some(Frame::ExitCode(0)),
                })) => return Ok(()),
                Some(Ok(SessionFrame {
                    frame: Some(Frame::Error(e)),
                })) => return Err(e.message),
                Some(Ok(_)) => continue,
                Some(Err(e)) => return Err(e.message().to_owned()),
                None => return Err("session ended early".into()),
            }
        }
    };
    tokio::time::timeout(DROP_WAIT, drop_op)
        .await
        .map_err(|_| format!("node {from_node}: timed out dropping seed snapshot {snap}"))?
}

/// Creates the seeded `Volume` object in Raft with `status.node = target_node`.
async fn register_volume(
    store: &Store,
    ns: &str,
    svc: &str,
    spec: &ServiceSpec,
    claim_name: &str,
    vol_name: &str,
    target_node: &str,
) -> Result<(), String> {
    let c = spec
        .pod
        .claims()
        .find(|(n, _)| *n == claim_name)
        .map(|(_, c)| c.clone())
        .unwrap_or_default();
    let vspec = VolumeSpec {
        size: c.size,
        snapshots: c.snapshots.clone(),
        backup: c.backup.clone(),
        ..Default::default()
    };
    let mut o = Object::new(
        Kind::Volume,
        ns,
        vol_name,
        serde_json::to_value(&vspec).map_err(|e| e.to_string())?,
    );
    o.metadata.labels.insert(
        crate::controller::plan::LABEL_SERVICE.to_owned(),
        svc.to_owned(),
    );
    o.status = serde_json::to_value(VolumeStatus {
        node: target_node.to_owned(),
        ..Default::default()
    })
    .map_err(|e| e.to_string())?;
    let cmd = Command::Put {
        object: o,
        precondition: Precondition::MustNotExist,
    };
    let out = tokio::time::timeout(crate::COMMIT_TIMEOUT, store.client_write(cmd))
        .await
        .map_err(|_| "store write timed out".to_owned())?
        .map_err(|e| e.to_string())?;
    match out.data {
        Outcome::Written(_) | Outcome::Conflict { .. } => Ok(()),
        other => Err(format!("unexpected store outcome: {other:?}")),
    }
}

/// Updates `Service.status.seeding[member]` via optimistic concurrency.
async fn record_seed(
    store: &Store,
    key: &ObjectKey,
    member: &str,
    st: SeedStatus,
) -> Result<(), String> {
    for _ in 0..5 {
        let Some(mut o) = store.get(key).map_err(|e| e.to_string())? else {
            return Ok(());
        };
        let version = o.metadata.version;
        let mut map: BTreeMap<String, SeedStatus> = o
            .status
            .get("seeding")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        if map.get(member) == Some(&st) {
            return Ok(());
        }
        map.insert(member.to_owned(), st.clone());
        if let Some(obj) = o.status.as_object_mut() {
            obj.insert(
                "seeding".to_owned(),
                serde_json::to_value(&map).map_err(|e| e.to_string())?,
            );
        }
        let cmd = Command::Put {
            object: o,
            precondition: Precondition::Version(version),
        };
        let out = tokio::time::timeout(crate::COMMIT_TIMEOUT, store.client_write(cmd))
            .await
            .map_err(|_| "store write timed out".to_owned())?
            .map_err(|e| e.to_string())?;
        match out.data {
            Outcome::Written(_) => return Ok(()),
            Outcome::Conflict { .. } => continue,
            other => return Err(format!("unexpected store outcome: {other:?}")),
        }
    }
    Err("conflict recording seeding status".into())
}

fn read_volumes(store: &Store) -> HashMap<(String, String), (VolumeSpec, VolumeStatus)> {
    let Ok(list) = store.list(Kind::Volume, None) else {
        return HashMap::new();
    };
    list.objects
        .into_iter()
        .filter_map(|o| {
            let spec: VolumeSpec = legion_api::parse(&o.spec).ok()?;
            let status: VolumeStatus = serde_json::from_value(o.status).unwrap_or_default();
            Some(((o.metadata.namespace, o.metadata.name), (spec, status)))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use legion_api::node::Taint;
    use legion_api::replication::{MemberStatus, spi};

    fn db_spec(seed: Option<bool>) -> ServiceSpec {
        let seed_line = match seed {
            Some(true) => "seedFromSnapshot: true,",
            Some(false) => "seedFromSnapshot: false,",
            None => "",
        };
        let yaml = format!(
            "mode: stateful
replicas: 3
replication: {{ plugin: postgres, {seed_line} failoverAfter: 10s }}
pod:
  onPartition: stop
  containers: [{{ name: pg, image: \"pg:17\" }}]
  volumes: [{{ name: data, claim: {{ size: 1Gi }} }}]"
        );
        legion_api::parse(&serde_yaml_ng::from_str(&yaml).unwrap()).unwrap()
    }

    fn describe_seed(on: bool) -> spi::Describe {
        spi::Describe {
            spi_versions: vec!["1".into()],
            database: "postgresql".into(),
            capabilities: spi::Capabilities {
                seed_from_snapshot: on,
                ..Default::default()
            },
        }
    }

    fn make_node(name: &str, taints: Vec<Taint>) -> Object {
        let nspec = NodeSpec {
            availability: Availability::Active,
            taints,
            ..Default::default()
        };
        Object::new(Kind::Node, "", name, serde_json::to_value(nspec).unwrap())
    }

    fn zfs_vol(node: &str) -> (VolumeSpec, VolumeStatus) {
        (
            VolumeSpec::default(),
            VolumeStatus {
                node: node.into(),
                ..Default::default()
            },
        )
    }

    #[test]
    fn wants_snapshot_seed_respects_auto_and_explicit_modes() {
        let auto = db_spec(None);
        assert!(!wants_snapshot_seed(&auto, None));

        let mut rep = ReplicationStatus {
            primary: Some("pg-0".into()),
            primary_position: Some(spi::Position {
                term: 1,
                offset: 100,
            }),
            describe: Some(describe_seed(true)),
            ..Default::default()
        };
        assert!(wants_snapshot_seed(&auto, Some(&rep)));

        // Disabled explicitly in spec.
        assert!(!wants_snapshot_seed(&db_spec(Some(false)), Some(&rep)));

        // Plugin says false -> auto and explicit both become false.
        rep.describe = Some(describe_seed(false));
        assert!(!wants_snapshot_seed(&auto, Some(&rep)));
        assert!(!wants_snapshot_seed(&db_spec(Some(true)), Some(&rep)));

        // Explicit opt-in before primary has described -> true (holds replicas).
        assert!(wants_snapshot_seed(&db_spec(Some(true)), None));
    }

    #[test]
    fn pick_donor_prefers_healthy_streaming_replica_over_primary() {
        let mut rep = ReplicationStatus {
            primary: Some("pg-0".into()),
            primary_position: Some(spi::Position {
                term: 1,
                offset: 500,
            }),
            ..Default::default()
        };
        rep.members.insert(
            "pg-0".into(),
            MemberStatus {
                status: spi::Status {
                    role: Role::Primary,
                    healthy: true,
                    position: Some(spi::Position {
                        term: 1,
                        offset: 500,
                    }),
                    ..Default::default()
                },
                ..Default::default()
            },
        );
        rep.members.insert(
            "pg-1".into(),
            MemberStatus {
                status: spi::Status {
                    role: Role::Replica,
                    healthy: true,
                    streaming: true,
                    position: Some(spi::Position {
                        term: 1,
                        offset: 480,
                    }),
                    ..Default::default()
                },
                ..Default::default()
            },
        );
        rep.members.insert(
            "pg-2".into(),
            MemberStatus {
                status: spi::Status {
                    role: Role::Replica,
                    healthy: true,
                    streaming: true,
                    position: Some(spi::Position {
                        term: 1,
                        offset: 495,
                    }),
                    ..Default::default()
                },
                ..Default::default()
            },
        );

        let mut vols = HashMap::new();
        vols.insert(("ns".into(), "data-pg-0".into()), zfs_vol("n1"));
        vols.insert(("ns".into(), "data-pg-1".into()), zfs_vol("n2"));
        vols.insert(("ns".into(), "data-pg-2".into()), zfs_vol("n3"));
        let ready: HashSet<String> = ["n1", "n2", "n3"].into_iter().map(String::from).collect();
        let claims = vec!["data".into()];

        // Prefers pg-2 (streaming replica furthest ahead).
        let d = pick_donor("pg", "ns", 3, &claims, &rep, &vols, &ready).unwrap();
        assert_eq!(d.member, "pg-2");
        assert_eq!(d.node, "n3");

        // If replicas are not streaming, falls back to healthy primary pg-0.
        rep.members.get_mut("pg-1").unwrap().status.streaming = false;
        rep.members.get_mut("pg-2").unwrap().status.healthy = false;
        let d = pick_donor("pg", "ns", 3, &claims, &rep, &vols, &ready).unwrap();
        assert_eq!(d.member, "pg-0");
        assert_eq!(d.node, "n1");
    }

    #[test]
    fn pick_target_node_spreads_across_nodes_and_works_on_single_node() {
        let spec = db_spec(None);
        let nodes = vec![
            make_node("n1", vec![]),
            make_node("n2", vec![]),
            make_node(
                "n3",
                vec![Taint {
                    key: "dedicated".into(),
                    value: "gpu".into(),
                    effect: TaintEffect::NoSchedule,
                }],
            ),
        ];
        let ready: HashSet<String> = ["n1", "n2", "n3"].into_iter().map(String::from).collect();
        let mut vols = HashMap::new();
        vols.insert(("ns".into(), "data-pg-0".into()), zfs_vol("n1"));
        let claims = vec!["data".into()];
        let seeding = BTreeMap::new();

        // Spreads away from n1 onto n2 (n3 is tainted NoSchedule).
        let target = pick_target_node(
            "pg", "ns", 3, &claims, &spec, &nodes, &ready, &vols, &seeding,
        );
        assert_eq!(target.as_deref(), Some("n2"));

        // Single-node cluster: still picks n1.
        let one_node = vec![make_node("n1", vec![])];
        let target = pick_target_node(
            "pg", "ns", 3, &claims, &spec, &one_node, &ready, &vols, &seeding,
        );
        assert_eq!(target.as_deref(), Some("n1"));
    }
}
