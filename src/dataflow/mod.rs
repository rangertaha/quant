//! The dataflow engine — a typed live-DAG microkernel that orchestrates plugins.
//!
//! **Status: stage-A kernel, built beside the running system (strangler-fig).**
//! This is the fixed core from `docs/planning/dataflow-engine/plan.md`: one
//! [`Event`] on the bus, one [`Node`] interface, and a [`Graph`] that type-checks
//! the wiring, rejects cycles, and streams Events through in deterministic order.
//! It holds no trading concepts — those arrive later as plugins. Nothing here
//! touches the existing money path, and no money can move through it.
//!
//! **Stage B adds the no-money slice**: the [`Service`] archetype + [`Supervisor`]
//! (long-lived sources with start/stop/health), the [`Runtime`] (fan-in channel →
//! timestamp-ordered batches → the graph → the EventLog), the [`Registry`] of
//! plugin factories — compiled built-ins AND Rhai script nodes loaded from a
//! directory, coexisting — and [`reconcile`]: the entity DB is desired state,
//! every *enabled* config record becomes a plugin instance, `feeds` relationships
//! become the wiring, and the same type-checks apply to database-defined edges.
//!
//! Since then: **live mutation** ([`mutate`] + the runtime's [`Mutator`] —
//! validate against a Ports dry-run, swap at a tier boundary, survivor state
//! intact), the **live-query watcher** ([`watcher`] — a database write reshapes
//! the running DAG, no restart), and the **frontier merge** ([`frontier`] —
//! deterministic multi-source fan-in, one timestamp tier per round).
//!
//! Deliberately NOT here yet (later stages): live *service*-set reconcile with
//! the drain-before-swap discipline, the per-node metrics collar, and anything
//! money-path — strategies/risk/egress arrive in stage C/D, gated.
//!
//! ```
//! use quant::dataflow::{Event, GraphBuilder};
//! # use quant::dataflow::{Node, Ports, Value};
//! # struct S; impl Node for S {
//! #   fn ports(&self) -> Ports { Ports::new(&["pulse"], &["tick"]) }
//! #   fn handle(&mut self, ev: &Event, out: &mut Vec<Event>) {
//! #     out.push(Event::new("tick", ev.ts).field("n", Value::Int(1)));
//! #   }
//! # }
//! let mut g = GraphBuilder::new().node("src", S).build().unwrap();
//! let log = g.run(vec![Event::new("pulse", 0)]);
//! assert_eq!(log.len(), 1);
//! ```

pub mod builtin;
pub mod event;
pub mod feed;
pub mod frontier;
pub mod graph;
pub mod mutate;
pub mod node;
pub mod reconcile;
pub mod registry;
pub mod runtime;
pub mod service;
pub mod signal;
pub mod spec;
pub mod venue;
pub mod watcher;

pub use event::{Event, Value};
pub use feed::LiveFeed;
pub use frontier::FrontierMerge;
pub use graph::{BuildError, Graph, GraphBuilder, NodeStats};
pub use mutate::{apply_changeset, validate_only};
pub use node::{Node, Ports};
pub use reconcile::{
    desired_nodes, desired_state, reconcile, DesiredNodes, DesiredState, ReconcileError, Reconciled,
};
pub use registry::Registry;
pub use runtime::{MutateError, Mutator, Runtime};
pub use service::{Service, Supervisor};
pub use spec::{config_hash, diff_ids, ChangeSet, GraphSpec, NodeSpec};
pub use venue::GatedVenueBroker;
pub use watcher::{spawn_watcher, AppliedState, WatcherHandle};
