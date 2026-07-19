//! quant — an event-driven algorithmic trading system.
//!
//! See `docs/` for the design. Module layout and the dependency rule are in
//! docs/architecture.md#layout.

pub mod backtest;
pub mod core;
pub mod data;
pub mod engine;
pub mod script;
pub mod server;
pub mod store;
pub mod strategy;
pub mod venues;
