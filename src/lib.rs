//! quant — an event-driven algorithmic trading system.
//!
//! See `docs/` for the design. Module layout and the dependency rule are in
//! docs/architecture/layout.md#layout.

pub mod backtest;
pub mod cli;
pub mod config;
pub mod core;
pub mod data;
pub mod dataflow;
pub mod engine;
pub mod net;
pub mod observability;
pub mod paths;
pub mod plugins;
pub mod script;
pub mod server;
pub mod store;
/// Synthetic signal generation — moved into the kernel crate, re-exported
/// here so existing `quant::synth::…` paths keep working.
pub use tdag::synth;
