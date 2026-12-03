//! Handing leadership to another manager (`legion node lead NODE`,
//! docs/HA.md), with nothing brought down.
//!
//! Raft has the followers refuse to vote while they still trust the
//! leader's lease (`election_timeout_max`), so another manager can't be
//! elected while this one leads, and openraft 0.9 has no call that hands
//! leadership over. So this leader goes quiet: it stops its heartbeats,
//! writes nothing and confirms nothing (`Store::hush`), until every lease
//! on it has run out; then it asks the manager it hands over to to stand
//! (`Cluster.Campaign`), which, its log as long as any, wins. Meanwhile
//! nothing is placed or changed, for about a lease; no node is marked
//! down, as a new leader counts nodes' silence only from when it took
//! over, and running tasks carry on. Whatever happens, this manager is
//! itself again at the end: heartbeats and elections back on.

use std::time::{Duration, Instant};

use legion_store::NodeId;
use tonic::Status;

use crate::api::ApiService;
use crate::raft_net::connect_lazy;

/// Heartbeats and elections back on when dropped, as this manager was
/// (elections as [`crate::elections::Elections`] allows: never for a
/// witness, nor while a majority is out of reach).
struct Restore {
    raft: legion_store::Raft,
    elections: std::sync::Arc<crate::elections::Elections>,
}

impl Drop for Restore {
    fn drop(&mut self) {
        self.raft.runtime_config().heartbeat(true);
        self.elections.handing_over(false);
    }
}

/// Hands leadership from this manager, the leader, to the manager `to`
/// reached at `addr`. Returns how long it took.
pub(crate) async fn hand_over(
    api: &ApiService,
    to: NodeId,
    addr: &str,
) -> Result<Duration, Status> {
    // One at a time: a second, ending first, would wake this leader in the
    // middle of the first's quiet (found by an audit).
    let Ok(_one) = api.handing_over.try_lock() else {
        return Err(Status::aborted(
            "leadership is being handed over already; retry once it is done",
        ));
    };
    let raft = api.store.raft.clone();
    let lease = Duration::from_millis(raft.config().election_timeout_max);
    let began = Instant::now();

    // It must be able to win: caught up with this leader's log.
    let caught_up = |m: &openraft::RaftMetrics<NodeId, openraft::BasicNode>| {
        let last = m.last_log_index;
        m.replication
            .as_ref()
            .and_then(|r| r.get(&to))
            .is_some_and(|matched| matched.map(|l| l.index) >= last)
    };
    if !caught_up(&raft.metrics().borrow()) {
        raft.wait(Some(Duration::from_secs(5)))
            .metrics(|m| caught_up(m), "the new leader to catch up")
            .await
            .map_err(|_| {
                Status::failed_precondition(
                    "the manager to hand over to is not caught up with the leader's log; is it reachable?",
                )
            })?;
    }

    let hush = api.store.hush();
    raft.runtime_config().heartbeat(false);
    api.elections.handing_over(true);
    let restore = Restore {
        raft: raft.clone(),
        elections: api.elections.clone(),
    };
    tracing::info!(
        to,
        "handing leadership on: quiet until the followers' leases run out"
    );

    // What was being sent when it went quiet arrives; then every lease on
    // this leader runs out.
    tokio::time::sleep(lease + Duration::from_millis(500)).await;

    let mut c = legion_proto::v1::cluster_client::ClusterClient::new(connect_lazy(
        addr,
        api.peer_tls.as_ref(),
    ));
    tokio::time::timeout(
        Duration::from_secs(5),
        c.campaign(legion_proto::v1::CampaignRequest {}),
    )
    .await
    .map_err(|_| Status::unavailable("asking it to stand timed out"))??;

    let elected = raft
        .wait(Some(lease * 2))
        .metrics(|m| m.current_leader == Some(to), "the new leader")
        .await;
    drop(restore);
    drop(hush);
    match elected {
        Ok(_) => {
            tracing::info!(to, took = ?began.elapsed(), "leadership handed on");
            Ok(began.elapsed())
        }
        Err(_) => {
            let now = raft.metrics().borrow().current_leader;
            Err(Status::aborted(format!(
                "it was not elected (the leader is {now:?}); this manager leads on if it still can"
            )))
        }
    }
}

/// The file `service legion restart` leaves in the data directory before it
/// stops the daemon (the rc script's `restart_precmd`).
pub const RESTARTING: &str = "restarting";

/// How old that file may be to count: a restart starts again at once.
const RESTARTING_FOR: Duration = Duration::from_secs(60);

/// Whether this stop is a restart's, back within the followers' lease: a
/// leader then keeps leadership, no election held, as before a stop
/// handed it on. The file is taken either way, so a later stop is not
/// taken for one.
pub fn restarting(data_dir: &std::path::Path) -> bool {
    let file = data_dir.join(RESTARTING);
    let fresh = std::fs::metadata(&file)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age < RESTARTING_FOR);
    let _ = std::fs::remove_file(&file);
    fresh
}

/// The longest a manager stopping hands leadership on before it goes all
/// the same: two leases and the campaign, with room to spare.
const ON_STOP: Duration = Duration::from_secs(60);

/// A leader stopping (`service legion stop`, a reboot, an upgrade) hands
/// leadership to another voter first, caught up with its log, the one
/// furthest along. Gone without it, the others waited out its lease, then
/// stood, often more than once: no leader for 20 to 40 s, the time an
/// agent cut off for stops its pods that must not run twice, so agents
/// reaching the cluster through no other manager did (seen 2026-12-03: a
/// database's replica stopped on a node that never lost the cluster, 36 s
/// after its leader's machine shut down, 4 s before a leader was there).
/// Handing on, the agents are answered again after about a lease. Nothing
/// for a manager not leading, nor one alone.
pub(crate) async fn on_stop(api: &ApiService, data_dir: &std::path::Path) {
    let restarting = restarting(data_dir);
    let raft = api.store.raft.clone();
    let m = raft.metrics().borrow().clone();
    if m.current_leader != Some(api.id) {
        return;
    }
    if restarting {
        tracing::info!("restarting while leading: leadership kept, back within its lease");
        return;
    }
    let witnesses = crate::managers::witnesses(&api.store).unwrap_or_default();
    let membership = m.membership_config.membership();
    let matched = |id: NodeId| {
        m.replication
            .as_ref()
            .and_then(|r| r.get(&id).copied())
            .flatten()
            .map(|l| l.index)
    };
    let Some((to, addr)) = membership
        .voter_ids()
        .filter(|v| *v != api.id && !witnesses.contains(v))
        .filter(|v| matched(*v) >= m.last_log_index)
        .max_by_key(|v| (matched(*v), std::cmp::Reverse(*v)))
        .and_then(|v| {
            let addr = membership.nodes().find(|(n, _)| **n == v)?.1.addr.clone();
            Some((v, addr))
        })
    else {
        tracing::info!("stopping while leading: no other manager caught up to hand leadership to");
        return;
    };
    tracing::info!(to, "stopping while leading: handing leadership on first");
    match tokio::time::timeout(ON_STOP, hand_over(api, to, &addr)).await {
        Ok(Ok(took)) => tracing::info!(to, ?took, "handed leadership on; stopping"),
        Ok(Err(e)) => tracing::warn!(
            to,
            "handing leadership on: {}; stopping all the same",
            e.message()
        ),
        Err(_) => tracing::warn!(
            to,
            "handing leadership on took over {ON_STOP:?}; stopping all the same"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A restart's file, fresh, makes the stop a restart's, once; none, or
    /// an old one, does not.
    #[test]
    fn a_stop_is_a_restart_only_with_a_fresh_file_and_only_once() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!restarting(dir.path()));
        std::fs::write(dir.path().join(RESTARTING), "").unwrap();
        assert!(restarting(dir.path()));
        assert!(!restarting(dir.path()), "taken by the first stop");
        let old = std::fs::File::create(dir.path().join(RESTARTING)).unwrap();
        old.set_modified(std::time::SystemTime::now() - Duration::from_secs(120))
            .unwrap();
        drop(old);
        assert!(
            !restarting(dir.path()),
            "an old file is a restart that never came back"
        );
        assert!(!dir.path().join(RESTARTING).exists());
    }
}
