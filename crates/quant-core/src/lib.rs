//! # quant-core
//!
//! The shared vocabulary of the whole system. Every other crate depends on this
//! one, and this one depends on no other internal crate. Keeping the domain
//! types here (and free of I/O) means the engine, backtester, and agent can all
//! speak the same language without pulling in databases or network code.
//!
//! ## What this crate teaches (Rust)
//! - **Modules** (`mod` / `pub mod`) and how `lib.rs` re-exports them so callers
//!   write `quant_core::Candle` instead of `quant_core::types::Candle`.
//! - **Newtypes** (e.g. [`Symbol`]) — wrapping a primitive in a one-field struct
//!   so the compiler stops you from mixing up, say, a symbol and a venue name.
//! - **Enums with data** (e.g. [`MarketEvent`]) — Rust enums are tagged unions.
//! - **Traits** ([`MarketData`], [`MarketStream`], [`Broker`], [`Strategy`]) —
//!   the abstraction that lets one strategy run in backtest, paper, and live.

// `pub mod` makes the module reachable as `quant_core::types`, but we also...
pub mod error;
pub mod storage;
pub mod traits;
pub mod types;

// ...re-export the contents at the crate root so the common path is short.
// `pub use` is a re-export: callers see these names as if defined here.
pub use error::{Error, Result};
pub use storage::{DataStore, MemStore};
pub use traits::{Broker, Ctx, MarketData, MarketStream, Strategy};
pub use types::*;
