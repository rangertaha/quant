//! Durable state: an append-only event log, and projections folded from it.

pub mod log;
pub mod projection;

pub use log::{EventStore, LoggedEvent};
pub use projection::{Projection, Snapshot};
