//! **TDAG** — a typed dataflow kernel.
//!
//! Events flow between nodes along type-checked edges. The kernel schedules,
//! orders, supervises and reports; it has no idea what the events mean.
//!
//! That last sentence is enforced, not asserted: this crate depends on nothing
//! of the application's, so a domain type cannot reach it. A boundary that is
//! only a directory gets crossed — every leak found in review had that shape.

pub mod blueprint;
pub mod builtin;
pub mod collatz;
pub mod event;
pub mod frontier;
pub mod graph;
pub mod mutate;
pub mod nn;
pub mod node;
pub mod pattern;
pub mod plugin;
pub mod registry;
pub mod runtime;
pub mod series;
pub mod service;
pub mod signal;
pub mod spec;
pub mod supervision;
pub mod synth;
pub mod tnn;
pub mod train;

/// Counters and spans the kernel emits about ITSELF.
///
/// Deliberately a seam rather than a dependency: the kernel reports what
/// happened, and how that is exported is the application's business. A kernel
/// that reached for a metrics backend would carry an opinion it has no business
/// having — and would be one more thing a domain could leak through.
pub mod telemetry;
