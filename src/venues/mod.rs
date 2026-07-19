//! Venue adapters. These implement ports from `core` and know nothing about
//! the engine — see docs/architecture.md#the-dependency-rule.
pub mod coinbase;
pub mod coinbase_broker;
pub mod coinbase_ws;
pub use coinbase::Coinbase;
