//! Venue adapters. These implement ports from `core` and know nothing about
//! the engine — see docs/architecture/layout.md#the-dependency-rule.
pub mod coinbase;
pub mod coinbase_broker;
pub mod coinbase_ws;
pub mod kraken;
pub mod source;
pub use coinbase::Coinbase;
pub use kraken::Kraken;
pub use source::{for_venue, DataSource};
