//! Whether this manager may stand for election.
//!
//! openraft 0.9 has no pre-vote: a follower whose leader's lease runs out
//! stands at once, a term higher each time, whether or not it can reach
//! anyone. Cut off for hours, a manager stood every few seconds, and back,
//! its term (thousands higher) made the healthy leader step down: seen
//! 2026-11-28, weft off its Wi-Fi five hours, the term from 37 to 3094.
//! So a manager that cannot reach a majority of the voters (itself
//! counted) does not stand; it does again as soon as it can. Reaching is
//! opening a TCP connection to the peer's Raft address, every
//! [`PERIOD`]: what a vote needs at the least.
//!
//! Elections are also off for a witness, always, and on the leader handing
//! leadership on, while it does (`lead.rs`): [`Elections`] keeps the three
//! together, so one never turns them back on under another.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use legion_store::{NodeId, Raft};

/// How often the voters are tried.
const PERIOD: Duration = Duration::from_secs(2);
/// How long a voter may take to accept a connection.
const REACH: Duration = Duration::from_secs(2);

/// What keeps this manager from standing.
pub(crate) struct Elections {
    raft: Raft,
    /// A witness never stands.
    witness: bool,
    /// Handing leadership on (`lead.rs`).
    handing_over: AtomicBool,
    /// Unable to reach a majority of the voters.
    cut_off: AtomicBool,
}

impl Elections {
    pub(crate) fn new(raft: Raft, witness: bool) -> Arc<Elections> {
        let e = Arc::new(Elections {
            raft,
            witness,
            handing_over: AtomicBool::new(false),
            cut_off: AtomicBool::new(false),
        });
        e.apply();
        e
    }

    fn apply(&self) {
        let stand = !self.witness
            && !self.handing_over.load(Ordering::SeqCst)
            && !self.cut_off.load(Ordering::SeqCst);
        self.raft.runtime_config().elect(stand);
    }

    /// While this leader hands leadership on.
    pub(crate) fn handing_over(&self, on: bool) {
        self.handing_over.store(on, Ordering::SeqCst);
        self.apply();
    }

    fn cut_off(&self, on: bool) {
        if self.cut_off.swap(on, Ordering::SeqCst) != on {
            if on {
                tracing::warn!(
                    "a majority of the managers is out of reach: not standing for election until it is back"
                );
            } else {
                tracing::info!(
                    "a majority of the managers is in reach again: may stand for election"
                );
            }
            self.apply();
        }
    }
}

/// Whether a manager reaching `others` of the other voters may stand, of
/// `voters` in all (itself among them): with a majority, itself counted.
fn may_stand(voters: usize, others: usize) -> bool {
    voters > 0 && 2 * (others + 1) > voters
}

pub(crate) async fn run(
    elections: Arc<Elections>,
    me: NodeId,
    mut closing: tokio::sync::watch::Receiver<bool>,
) {
    loop {
        tokio::select! {
            _ = tokio::time::sleep(PERIOD) => {}
            _ = closing.wait_for(|c| *c) => return,
        }
        let (leading, voters): (bool, Vec<(NodeId, String)>) = {
            let m = elections.raft.metrics().borrow().clone();
            let membership = m.membership_config.membership();
            let voters = membership
                .voter_ids()
                .filter_map(|id| membership.get_node(&id).map(|n| (id, n.addr.clone())))
                .collect();
            (m.current_leader == Some(me), voters)
        };
        if leading || !voters.iter().any(|(id, _)| *id == me) {
            // A leader stands for nothing, and a learner never stands.
            elections.cut_off(false);
            continue;
        }
        let tries = voters.iter().filter(|(id, _)| *id != me).map(|(_, addr)| {
            let addr = addr.clone();
            async move {
                matches!(
                    tokio::time::timeout(REACH, tokio::net::TcpStream::connect(addr)).await,
                    Ok(Ok(_))
                )
            }
        });
        let others = futures::future::join_all(tries)
            .await
            .into_iter()
            .filter(|r| *r)
            .count();
        elections.cut_off(!may_stand(voters.len(), others));
    }
}

#[cfg(test)]
mod tests {
    use super::may_stand;

    #[test]
    fn a_manager_stands_only_with_a_majority_in_reach() {
        // Alone of one: it is the majority.
        assert!(may_stand(1, 0));
        // Three voters: one other reached makes two of three.
        assert!(may_stand(3, 1));
        assert!(!may_stand(3, 0));
        // Four: three of four, not two.
        assert!(may_stand(4, 2));
        assert!(!may_stand(4, 1));
        assert!(may_stand(5, 2));
        assert!(!may_stand(5, 1));
    }
}
