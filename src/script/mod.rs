//! Rhai bot runtime.
//!
//! A bot is a sandboxed script that declares its indicators and emits a
//! *target position*. It cannot place an order, size a position, name a
//! venue, or reach the network, disk, or environment — so a bad script is a
//! bad trade, never a blown account.

mod host;

pub use host::{parse_duration, BotConfig, IndicatorSpec, RhaiBot};
