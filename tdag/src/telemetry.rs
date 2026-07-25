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
