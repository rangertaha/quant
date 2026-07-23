//! The dataflow engine — a typed live-DAG microkernel that orchestrates plugins.
//!
//! **Status: stage-A kernel, built beside the running system (strangler-fig).**
//! This is the fixed core from `docs/planning/dataflow-engine/plan.md`: one
//! [`Event`] on the bus, one [`Node`] interface, and a [`Graph`] that type-checks
//! the wiring, rejects cycles, and streams Events through in deterministic order.
//! It holds no trading concepts — those arrive later as plugins. Nothing here
//! touches the existing money path, and no money can move through it.
//!
//! What is deliberately NOT here yet (later stages): the async *service*
//! lifecycle (sources/sinks that own a task), reconciling nodes from the entity
//! DB, live mutation via SurrealDB live queries, fan-in frontiers, and the
//! per-node metrics collar. The synchronous kernel proves the shape first.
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

pub mod event;
pub mod graph;
pub mod node;

pub use event::{Event, Value};
pub use graph::{BuildError, Graph, GraphBuilder};
pub use node::{Node, Ports};
