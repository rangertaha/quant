//! The vocabulary every other module speaks.
//!
//! `core` depends on nothing inside this crate. Dependencies point inward —
//! see docs/architecture.md#the-dependency-rule.

pub mod error;
pub mod event;
pub mod types;

pub use error::{Error, Result};
pub use types::{Bar, Price, Quantity, Symbol, TimeRange, Timeframe, Venue};
