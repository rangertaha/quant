//! The event stream, and its total order.

use chrono::{DateTime, Utc};

use crate::core::types::{Bar, Price, Quantity, Symbol};

/// A fill returned by a broker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fill {
    pub ts: DateTime<Utc>,
    pub symbol: Symbol,
    pub side: Side,
    pub qty: Quantity,
    pub price: Price,
    /// Fee, in quote currency. Carried explicitly — a fee is not free and a
    /// backtest that omits it flatters every strategy.
    pub fee: Price,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Side {
    Buy,
    Sell,
}

/// Anything that can influence a decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Bar(Bar),
    Fill(Fill),
}

impl Event {
    /// The event timestamp.
    ///
    /// For a bar this is `ts_close`, never `ts_open` — see `Bar`'s docs. Using
    /// the bucket start would expose a whole bar of future data.
    pub fn ts(&self) -> DateTime<Utc> {
        match self {
            Event::Bar(b) => b.ts_close,
            Event::Fill(f) => f.ts,
        }
    }

    /// Tie-break rank for events sharing a timestamp.
    ///
    /// `Fill` sorts before `Bar` so a strategy always observes its resulting
    /// position before deciding on the bar that arrives at the same instant.
    /// Without a defined total order, "deterministic" has no meaning.
    pub fn rank(&self) -> u8 {
        match self {
            Event::Fill(_) => 0,
            Event::Bar(_) => 1,
        }
    }
}

/// Sort a mixed event stream into its canonical total order.
pub fn sort_events(events: &mut [Event]) {
    events.sort_by_key(|e| (e.ts(), e.rank()));
}

/// A single trade print from a venue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tick {
    pub ts: DateTime<Utc>,
    pub symbol: Symbol,
    pub price: Price,
    pub size: Quantity,
}
