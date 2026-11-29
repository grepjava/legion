//! Leadership back to the manager the cluster prefers: the one whose Node
//! has the label `legion.lead: "true"` (`legion node label NODE
//! legion.lead=true`). Leadership otherwise stays wherever an election left
//! it, so after a restart of the machine meant to lead (a deploy, a
//! reboot) another manager led for good. The leader, not preferred itself,
//! hands leadership on (`lead.rs`, as `legion node lead` does) once a
//! preferred manager has been ready, voting and caught up with the log for
//! [`SETTLE`]: one back from a restart settles first, and one that comes
//! and goes never takes over. A failed handover is tried again after
//! [`RETRY`]. Of several preferred managers, the first by name that is
//! ready. A label, which managers before ignore, so setting it never breaks
//! a rolling upgrade.

use std::time::Duration;

use legion_api::Kind;
use legion_api::node::{LABEL_LEAD, NodeState, NodeStatus};
use legion_store::NodeId;
use tokio::time::Instant;
use tonic::Status;

use crate::api::ApiService;

/// How often the leader looks.
const PERIOD: Duration = Duration::from_secs(15);
/// How long a preferred manager must have been ready and caught up.
pub(crate) const SETTLE: Duration = Duration::from_secs(60);
/// How long after a failed handover the leader tries again.
const RETRY: Duration = Duration::from_secs(300);

/// The preferred managers, by name, each with whether its node is ready:
/// Nodes labelled [`LABEL_LEAD`] `true`.
fn preferred(nodes: &[legion_api::Object]) -> Vec<(String, bool)> {
    let mut v: Vec<(String, bool)> = nodes
        .iter()
        .filter(|n| {
            n.metadata
                .labels
                .get(LABEL_LEAD)
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"))
        })
        .map(|n| {
            let ready = serde_json::from_value::<NodeStatus>(n.status.clone())
                .is_ok_and(|s| s.state == NodeState::Ready);
            (n.metadata.name.clone(), ready)
        })
        .collect();
    v.sort();
    v
}

/// The manager to hand leadership to, if any: none while this one (`me`)
/// is preferred itself, else the first preferred manager by name that is
/// ready and `fit` (a voter, no witness, caught up).
fn choose(preferred: &[(String, bool)], me: &str, fit: impl Fn(&str) -> bool) -> Option<String> {
    if preferred.iter().any(|(n, _)| n == me) {
        return None;
    }
    preferred
        .iter()
        .find(|(n, ready)| *ready && fit(n))
        .map(|(n, _)| n.clone())
}

pub(crate) async fn run(api: ApiService, closing: tokio::sync::watch::Receiver<bool>) {
    let store = api.store.clone();
    crate::controller::while_leading(&store, api.id, closing, "preferred leader", || {
        let api = api.clone();
        async move {
            let mut ready_since: Option<(String, Instant)> = None;
            let mut not_before = Instant::now();
            loop {
                tokio::time::sleep(PERIOD).await;
                if let Err(e) = pass(&api, &mut ready_since, &mut not_before).await {
                    tracing::debug!("preferred leader: {e}");
                }
            }
        }
    })
    .await
}

async fn pass(
    api: &ApiService,
    ready_since: &mut Option<(String, Instant)>,
    not_before: &mut Instant,
) -> Result<(), Status> {
    let nodes = api
        .store
        .list(Kind::Node, None)
        .map_err(|e| Status::internal(e.to_string()))?
        .objects;
    let witnesses = crate::managers::witnesses(&api.store)?;
    let m = api.store.raft.metrics().borrow().clone();
    let membership = m.membership_config.membership();
    let target = |name: &str| -> Option<(NodeId, String)> {
        let id = crate::managers::id_of(&api.store, name).ok()??;
        if witnesses.contains(&id) || !membership.voter_ids().any(|v| v == id) {
            return None;
        }
        let caught_up = m
            .replication
            .as_ref()
            .and_then(|r| r.get(&id))
            .is_some_and(|matched| matched.map(|l| l.index) >= m.last_log_index);
        let addr = membership
            .nodes()
            .find(|(n, _)| **n == id)
            .map(|(_, n)| n.addr.clone())?;
        caught_up.then_some((id, addr))
    };
    let Some(name) = choose(&preferred(&nodes), &api.name, |n| target(n).is_some()) else {
        *ready_since = None;
        return Ok(());
    };
    let now = Instant::now();
    let since = match ready_since {
        Some((n, at)) if *n == name => *at,
        _ => {
            *ready_since = Some((name.clone(), now));
            now
        }
    };
    if now < since + SETTLE || now < *not_before {
        return Ok(());
    }
    let Some((id, addr)) = target(&name) else {
        return Ok(());
    };
    tracing::info!(to = %name, "handing leadership to the preferred manager ({LABEL_LEAD})");
    match crate::lead::hand_over(api, id, &addr).await {
        Ok(took) => {
            tracing::info!(to = %name, ?took, "the preferred manager leads");
            *ready_since = None;
        }
        Err(e) => {
            tracing::warn!(to = %name, "handing leadership to the preferred manager: {}", e.message());
            *not_before = now + RETRY;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::choose;

    #[test]
    fn leadership_goes_to_the_first_ready_preferred_manager_unless_this_one_is() {
        let p = |v: &[(&str, bool)]| {
            v.iter()
                .map(|(n, r)| (n.to_string(), *r))
                .collect::<Vec<_>>()
        };
        let all = |_: &str| true;
        // None preferred: stays.
        assert_eq!(choose(&[], "n2", all), None);
        // This leader is preferred: stays, whatever else is.
        assert_eq!(choose(&p(&[("n1", true), ("n2", true)]), "n2", all), None);
        // Another, ready and fit: to it.
        assert_eq!(choose(&p(&[("n1", true)]), "n2", all), Some("n1".into()));
        // Not ready, or not fit (behind, not voting): stays.
        assert_eq!(choose(&p(&[("n1", false)]), "n2", all), None);
        assert_eq!(choose(&p(&[("n1", true)]), "n2", |_| false), None);
        // Of several, the first ready and fit.
        assert_eq!(
            choose(&p(&[("n1", false), ("n3", true)]), "n2", all),
            Some("n3".into())
        );
        assert_eq!(
            choose(&p(&[("n1", true), ("n3", true)]), "n2", |n| n != "n1"),
            Some("n3".into())
        );
    }
}
