//! The vocabulary every other module speaks.
//!
//! `core` depends on nothing inside this crate. Dependencies point inward —
//! see docs/architecture/layout.md#the-dependency-rule.

pub mod error;
pub mod event;
pub mod fx;
pub mod instrument;
pub mod marketdata;
pub mod order_update;
pub mod signal;
pub mod status;
pub mod types;

pub use error::{Error, Result};
pub use fx::FxRates;
pub use instrument::{Currency, Instrument};
pub use marketdata::{
    BookAction, BookDelta, BookSide, BookSnapshot, Level, MarketData, MarketDataLevel, Quote,
};
pub use signal::{SignalDatum, SignalKind, SignalName, SignalSpec, SignalValue};
pub use status::{severity_of, Severity};
pub use types::{AssetClass, Bar, Price, Quantity, Symbol, TimeRange, Timeframe, Venue};
