//! What the kernel reports about **itself**.
//!
//! A seam, not a dependency. The kernel says what happened; how that reaches a
//! metrics backend, a log file or a dashboard is the application's business.
//!
//! Two reasons it is shaped this way. A kernel that reached for a metrics
//! exporter would carry an opinion it has no business having — and it would be
//! one more edge a domain type could travel along, which is exactly what this
//! crate boundary exists to prevent.
//!
//! The default implementation emits `tracing` events, which any subscriber can
//! consume and which cost nothing when none is installed.

/// A node handled `out` events for one input of `event_type`.
///
/// Counting only — no clocks — so the EventLog stays replay-deterministic. A
/// timing measurement here would make a replay's telemetry differ from the
/// original run's for reasons that have nothing to do with the data.
pub fn node_events(node: &str, event_type: &str, out: u64) {
    tracing::debug!(node, event_type, out, "node.events");
}

/// A node panicked handling an event. Reported at ERROR because a compiled
/// plugin that panics is a defect, never a workload condition.
pub fn node_panic(node: &str) {
    tracing::error!(node, "node.panic");
}

/// A plugin panicked handling an Event. `handled` is how many it had processed
/// successfully, which distinguishes "broken from the first Event" (a wiring or
/// config fault) from "broke after a million" (a data-dependent one).
pub fn plugin_panic(node: &str, event_type: &str, handled: u64, failures: u64) {
    tracing::error!(
        node,
        event_type,
        handled,
        failures,
        "plugin.panic: event skipped, state kept"
    );
}

/// A plugin's state was reset after repeated failures.
///
/// Reported at WARN rather than ERROR: the kernel recovered. It is still worth
/// seeing, because a plugin that resets repeatedly is not healthy — it is being
/// held up by the supervisor.
pub fn plugin_reset(node: &str, failures: u64, resets: u64) {
    tracing::warn!(node, failures, resets, "plugin.reset: state discarded");
}

/// A plugin exhausted its budget and was detached. Terminal.
pub fn plugin_removed(node: &str, failures: u64, reason: &str) {
    tracing::error!(
        node,
        failures,
        reason,
        "plugin.removed: detached, will not run again"
    );
}
