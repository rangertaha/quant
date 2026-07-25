//! The dataflow kernel — re-exported from the [`tdag`] crate.
//!
//! The kernel moved out of this tree so that "it knows nothing of trading" is
//! enforced by the compiler rather than by review: `tdag` depends on nothing of
//! this crate's, so a domain type cannot reach it. Every leak found in review
//! was possible because the boundary used to be a directory.
//!
//! This module is a re-export so existing `crate::dataflow::…` paths keep
//! working while call sites migrate to `tdag::…` directly.
//!
//! **Gone with the move:** `reconcile` and `watcher`, which made the entity
//! database the desired state and reconciled the running graph against it.
//! [`tdag::blueprint`] replaces them: the topology is declared in code and fixed
//! at startup, so there is nothing to reconcile — and a config record can no
//! longer name a type that does not exist or wire an edge that only fails when
//! it is built.

pub use tdag::{
    blueprint, builtin, event, frontier, graph, mutate, node, pattern, registry, runtime, service,
    signal, spec, supervision, synth,
};
