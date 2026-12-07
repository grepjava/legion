//! Which builds work together (PLAN.md, phase 6). A build speaks one
//! protocol, the meaning of what managers and agents say to each other and
//! of the commands in the managers' log, and works with peers back to an
//! oldest one. Two builds mix when each speaks at least the other's oldest:
//! an upgrade goes one protocol at a time, every node through it before the
//! next. A peer that says nothing is from before the handshake, and speaks
//! protocol 1.

use serde::{Deserialize, Serialize};

/// The protocol this build speaks. 2: the managers' log may hold guarded
/// writes (`legion_store::Command::Guarded`). 3: a task's spec may say it
/// is paused (`TaskSpec::paused`), which an agent before would refuse. 4:
/// a task's spec may make it a member of a replicated database
/// (`TaskSpec::replication`), likewise. 5: a VM task's spec may attach
/// persistent ZFS block volumes (`vm.disks`) or cloud-init data
/// (`vm.cloudInit`), which an agent before would refuse or ignore. 6: a
/// Route's spec may use weighted `backends`, canary `matches`, path
/// rewrites (`stripPrefix`/`rewritePath`), `headers`, `cors`, or
/// `rateLimit`, which an agent before would refuse. 7: workloads and builds
/// may use the built-in cluster OCI registry (`local://<ns>/<name>:<tag>`),
/// which an agent before would not know how to reach or trust. 8: a pod may
/// request a short-lived workload identity (`pod.identity`, DESIGN.md §6.11),
/// which an agent before would not mount or rotate. 9: agents report
/// per-Service HTTP ingress metrics (RPS, in-flight, latency histogram) with
/// heartbeats and hold/wake scale-to-zero Services via
/// `Dispatcher.WakeService` (DESIGN.md §6.13). 10: agents stream resolved
/// `LogSink` configurations via `Dispatcher.LogSinks`, ship structured JSON
/// task logs off-node with bounded buffers, and report delivery stats on
/// heartbeats (DESIGN.md §6.15). 11: nodes can be renamed in place
/// (`Cluster.RenameNode`, `Cluster.CompleteRename`, `Dispatcher.RenameWorker`,
/// `HeartbeatResponse.rename_to`), preserving running tasks and volumes.
pub const SPEAKS: u32 = 11;
/// The oldest protocol this build works with.
pub const OLDEST: u32 = 1;

/// What a build speaks, and the oldest it works with.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Protocol {
    #[serde(default)]
    pub speaks: u32,
    #[serde(default)]
    pub oldest: u32,
}

impl Protocol {
    /// This build's.
    pub const fn current() -> Protocol {
        Protocol {
            speaks: SPEAKS,
            oldest: OLDEST,
        }
    }

    /// As said by a peer: nothing said is protocol 1.
    pub fn said(speaks: u32, oldest: u32) -> Protocol {
        Protocol {
            speaks: speaks.max(1),
            oldest: oldest.max(1),
        }
    }

    pub fn is_unset(&self) -> bool {
        self.speaks == 0 && self.oldest == 0
    }

    /// Whether `self` and `peer` work together; if not, why, with `who`
    /// naming the peer.
    pub fn works_with(&self, peer: Protocol, who: &str) -> Result<(), String> {
        let (me, peer) = (
            Protocol::said(self.speaks, self.oldest),
            Protocol::said(peer.speaks, peer.oldest),
        );
        if peer.speaks < me.oldest {
            return Err(format!(
                "{who} speaks protocol {}, older than {}, the oldest this one works with: upgrade it first",
                peer.speaks, me.oldest
            ));
        }
        if me.speaks < peer.oldest {
            return Err(format!(
                "{who} works with protocol {} and newer, and this one speaks {}: upgrade this one first",
                peer.oldest, me.speaks
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(speaks: u32, oldest: u32) -> Protocol {
        Protocol { speaks, oldest }
    }

    #[test]
    fn builds_one_protocol_apart_mix() {
        assert!(p(2, 1).works_with(p(1, 1), "n1").is_ok());
        assert!(p(1, 1).works_with(p(2, 1), "n1").is_ok());
        // Nothing said is protocol 1.
        assert!(p(1, 1).works_with(p(0, 0), "n1").is_ok());
        assert!(p(2, 1).works_with(Protocol::default(), "n1").is_ok());
    }

    #[test]
    fn builds_further_apart_are_refused_saying_which_goes_first() {
        let old = p(3, 2).works_with(p(1, 1), "n1").unwrap_err();
        assert_eq!(
            old,
            "n1 speaks protocol 1, older than 2, the oldest this one works with: upgrade it first"
        );
        let new = p(1, 1).works_with(p(3, 2), "n1").unwrap_err();
        assert_eq!(
            new,
            "n1 works with protocol 2 and newer, and this one speaks 1: upgrade this one first"
        );
        assert!(p(3, 2).works_with(Protocol::default(), "n1").is_err());
    }
}
