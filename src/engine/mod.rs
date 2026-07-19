//! The fixed core: clock, sizer, portfolio, execution.
//!
//! Depends on `core` only. Never imports `venues` — it holds `Box<dyn Broker>`,
//! which is the whole basis of backtest/live parity.

pub mod broker;
pub mod clock;
pub mod portfolio;
pub mod sizer;

pub use broker::{Broker, FillConfig, Order, SimulatedBroker};
pub use clock::{Clock, LiveClock, TestClock};
pub use portfolio::Portfolio;
pub use sizer::{Sizer, SizerConfig};
