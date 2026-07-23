//! Broker adapters. The [`Broker`](crate::engine::broker::Broker) *port* lives
//! in `engine` so the engine can hold `dyn Broker` without depending on any
//! venue — see docs/architecture/layout.md#the-dependency-rule. Only the
//! concrete impls live here.
pub mod coinbase;
pub mod eip712;
pub mod polymarket;

pub use coinbase::CoinbaseBroker;
pub use polymarket::PolymarketBroker;
