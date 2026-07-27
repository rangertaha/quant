//! The fixed core: clock, sizer, portfolio, execution.
//!
//! Depends on `core` only. Never imports `venues` — it holds `Box<dyn Broker>`,
//! which is the whole basis of backtest/live parity.

pub mod allocator;
pub mod broker;
pub mod clock;
pub mod portfolio;
pub mod risk;
pub mod routing;
pub mod sizer;
pub mod strategy;

pub use allocator::Allocator;
pub use broker::{
    Broker, BrokerRouter, FillConfig, Order, PaperBroker, ScaledBroker, SimulatedBroker,
};
pub use clock::{Clock, LiveClock, TestClock};
pub use portfolio::{Portfolio, Position};
pub use risk::{Gate, GateLimits, ProvisionalState, RiskCheck, Verdict};
pub use routing::{
    BestPrice, LowestCost, ReferenceSource, RoundRobin, RoutingPolicy, RoutingSpec, VenueQuote,
    VenueSource, Weighted,
};
pub use sizer::{Sizer, SizerConfig};
