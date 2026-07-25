//! **Supervision** — what the kernel does when a plugin misbehaves.
//!
//! The contract is one sentence: *a broken plugin must never break the kernel.*
//! Everything here follows from that.
//!
//! A node's `handle` is compiled code the kernel does not control. It can panic,
//! loop, or corrupt its own state, and the kernel still has to keep every other
//! pipeline running. So a failure is **detected**, **counted**, **acted on** by a
//! declared policy, and **reported** — in that order, always, with no path that
//! ends in the kernel stopping.
//!
//! ## Remove is the default, on purpose
//!
//! Restarting a node means rebuilding it from its config, which means **it
//! starts again with empty state**. For a stateless transform that is a
//! non-event. For anything that accumulates, it silently changes behaviour: a
//! moving average re-warms, and a position-tracking gate would come back
//! believing it holds nothing — and then approve orders that double a position
//! it has forgotten about.
//!
//! So [`Recovery::Remove`] is the default and a node must *opt in* to being
//! restarted by asserting it holds no state whose loss matters. A plugin author
//! who thinks about none of this gets the safe behaviour; claiming
//! restartability is an explicit, reviewable statement in the node's own code.
//!
//! ## Why failures are counted, not timed
//!
//! Restart intensity is a **failure count**, not the usual failures-per-window.
//! The EventLog is replay-deterministic — the same inputs must produce the same
//! log — and a wall-clock window would make "was this node removed?" depend on
//! how fast the machine ran. A count is a property of the data, so a replay
//! reaches the identical verdict.

/// How the kernel should react when a node fails.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Recovery {
    /// Rebuild the node from its config record and reattach it, up to
    /// `max_failures` times; past that it is removed.
    ///
    /// **Only valid for a node that holds no state whose loss would change its
    /// behaviour** — see the module docs. Declaring this on a stateful node is
    /// a correctness bug, not a tuning choice.
    Restart { max_failures: u64 },
    /// Detach permanently on the first failure. The default: a node that has
    /// not said otherwise is assumed to hold state worth protecting.
    #[default]
    Remove,
}

impl Recovery {
    /// The conventional policy for a pure function of its input — no buffers,
    /// no counters, no accumulated position. Named rather than spelled out at
    /// each call site so "why is this restartable?" has one answer to audit.
    pub const STATELESS: Recovery = Recovery::Restart { max_failures: 3 };
}

/// A node's condition, as the kernel sees it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Health {
    /// Running and behaving.
    #[default]
    Ok,
    /// Has failed at least once and is still attached — its state may be
    /// inconsistent. A restartable node sits here until it is rebuilt or gives
    /// up.
    Degraded { failures: u64 },
    /// Detached. It receives no further Events and emits none; the rest of the
    /// graph runs on. Terminal — the kernel never silently re-attaches a node
    /// it gave up on, because "it started working again" is not evidence the
    /// state is sound.
    Removed { failures: u64, reason: RemovedFor },
}

/// Why a node was detached — carried so the report says something useful
/// instead of "it failed".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemovedFor {
    /// It declared [`Recovery::Remove`] and failed.
    Stateful,
    /// It was restartable but exceeded its failure budget.
    TooManyFailures,
}

impl RemovedFor {
    pub fn as_str(self) -> &'static str {
        match self {
            RemovedFor::Stateful => "stateful",
            RemovedFor::TooManyFailures => "too_many_failures",
        }
    }
}

impl Health {
    /// Whether the node still takes part in the graph.
    pub fn attached(&self) -> bool {
        !matches!(self, Health::Removed { .. })
    }

    /// How many times it has failed.
    pub fn failures(&self) -> u64 {
        match self {
            Health::Ok => 0,
            Health::Degraded { failures } | Health::Removed { failures, .. } => *failures,
        }
    }

    /// A short, stable label for logs, metrics and `node_health` Events.
    pub fn as_str(&self) -> &'static str {
        match self {
            Health::Ok => "ok",
            Health::Degraded { .. } => "degraded",
            Health::Removed { .. } => "removed",
        }
    }

    /// Record one failure under `policy` and return the new health.
    ///
    /// Total by construction: every path returns a health, and none of them is
    /// "stop". That is the kernel-never-fails property expressed as a type —
    /// there is no way to write a failure handler here that has nowhere to go.
    pub fn after_failure(&self, policy: Recovery) -> Health {
        let failures = self.failures() + 1;
        // Removal is TERMINAL. A node the kernel has given up on does not come
        // back because a later policy would have been kinder, and the reason it
        // was detached for is not rewritten by whatever happened afterwards —
        // the report has to stay true to why the decision was made.
        if let Health::Removed { reason, .. } = self {
            return Health::Removed {
                failures,
                reason: *reason,
            };
        }
        match policy {
            Recovery::Remove => Health::Removed {
                failures,
                reason: RemovedFor::Stateful,
            },
            Recovery::Restart { max_failures } if failures > max_failures => Health::Removed {
                failures,
                reason: RemovedFor::TooManyFailures,
            },
            Recovery::Restart { .. } => Health::Degraded { failures },
        }
    }
}

/// One supervision report Event, for a node or a service.
///
/// Both kinds go through this so the report has a single shape: one
/// measurement, a `kind` tag distinguishing them, and the same fields. A
/// consumer that learns to read one has learned to read both.
pub fn health_event(
    id: &str,
    health: &Health,
    kind: &str,
    ts: i64,
) -> crate::dataflow::event::Event {
    use crate::dataflow::event::{Event, Value};
    let ev = Event::new("node_health", ts)
        .tag("node", id)
        .tag("kind", kind)
        .tag("state", health.as_str())
        .field("failures", Value::Int(health.failures() as i64));
    match health {
        Health::Removed { reason, .. } => ev.tag("reason", reason.as_str()),
        _ => ev,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The safe default: a node that declares nothing is treated as holding
    /// state, so one failure detaches it rather than silently resetting it.
    #[test]
    fn the_default_policy_removes_rather_than_restarts() {
        assert_eq!(Recovery::default(), Recovery::Remove);
        let h = Health::Ok.after_failure(Recovery::default());
        assert_eq!(
            h,
            Health::Removed {
                failures: 1,
                reason: RemovedFor::Stateful
            }
        );
        assert!(!h.attached(), "it takes no further part in the graph");
    }

    /// A restartable node degrades while it still has budget, and is removed
    /// the moment it exceeds it — never sooner, never later.
    #[test]
    fn a_restartable_node_degrades_until_it_exhausts_its_budget() {
        let policy = Recovery::Restart { max_failures: 2 };
        let mut h = Health::Ok;
        for expected in 1..=2 {
            h = h.after_failure(policy);
            assert_eq!(h, Health::Degraded { failures: expected });
            assert!(h.attached(), "still running while it has budget");
        }
        h = h.after_failure(policy);
        assert_eq!(
            h,
            Health::Removed {
                failures: 3,
                reason: RemovedFor::TooManyFailures
            }
        );
        assert!(!h.attached());
    }

    /// Removal is terminal. Further failures cannot resurrect a node, and the
    /// reason it was removed for is not rewritten by later events.
    #[test]
    fn removal_is_terminal() {
        let mut h = Health::Ok.after_failure(Recovery::Remove);
        let first = h.clone();
        h = h.after_failure(Recovery::STATELESS);
        assert!(!h.attached(), "still removed");
        assert!(h.failures() > first.failures(), "failures keep accruing");
    }

    /// `STATELESS` is a named policy so every restartable node points at one
    /// auditable definition instead of inventing a budget.
    #[test]
    fn the_stateless_policy_is_a_bounded_restart() {
        match Recovery::STATELESS {
            Recovery::Restart { max_failures } => assert!(max_failures > 0),
            Recovery::Remove => panic!("STATELESS must permit restarts"),
        }
    }
}
