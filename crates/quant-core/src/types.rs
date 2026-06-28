//! Domain data types: identifiers, market data, orders, positions, and the
//! signals/proposals that flow between strategies, the agent, and the engine.
//!
//! TEACHES (Rust): `struct` vs `enum`, `#[derive(...)]` to auto-implement common
//! traits (`Debug`, `Clone`, `Serialize`), newtypes, and how `serde` turns these
//! into JSON/DB rows. None of these types perform I/O — they are plain data.

use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

/// A tradable instrument identifier, e.g. `"BTC-USD"` or a Kalshi ticker.
///
/// This is a **newtype**: a `String` in a one-field tuple struct. It costs
/// nothing at runtime but means a function asking for a `Symbol` cannot be
/// handed an arbitrary string by mistake.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Symbol(pub String);

impl Symbol {
    pub fn new(s: impl Into<String>) -> Self {
        Symbol(s.into())
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for Symbol {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// The venues we can connect to. `#[serde(rename_all = "snake_case")]` makes
/// these serialize as `"coinbase"`, `"kalshi"`, etc.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Venue {
    Coinbase,
    Kalshi,
    Polymarket,
    /// Data/news source only — never an execution venue.
    Massive,
}

/// Money / prices / quantities use a fixed-point [`Decimal`], never `f64`:
/// floating point silently loses cents, which is unacceptable for accounting.
///
/// For now this is a type alias; a later milestone may promote it to a true
/// newtype with currency awareness.
pub type Money = Decimal;

/// Buy or sell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Buy,
    Sell,
}

/// How an order should be priced.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderType {
    Market,
    Limit,
}

/// Candle/bar resolution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Timeframe {
    M1,
    M5,
    M15,
    H1,
    H4,
    D1,
}

/// A half-open time window `[start, end)` used for historical queries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeRange {
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
}

/// An OHLCV candle — the bread and butter of backtesting.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Candle {
    pub venue: Venue,
    pub symbol: Symbol,
    pub timeframe: Timeframe,
    pub ts: DateTime<Utc>,
    pub open: Decimal,
    pub high: Decimal,
    pub low: Decimal,
    pub close: Decimal,
    pub volume: Decimal,
}

/// A single trade print.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Tick {
    pub venue: Venue,
    pub symbol: Symbol,
    pub ts: DateTime<Utc>,
    pub price: Decimal,
    pub size: Decimal,
}

/// A simple order book snapshot: bid/ask `(price, size)` levels, best first.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OrderBook {
    pub venue: Venue,
    pub symbol: Symbol,
    pub ts: DateTime<Utc>,
    pub bids: Vec<(Decimal, Decimal)>,
    pub asks: Vec<(Decimal, Decimal)>,
}

/// A news/event item the agent can reason over (primarily from Massive.com).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NewsItem {
    pub source: String,
    pub headline: String,
    pub body: String,
    pub ts: DateTime<Utc>,
    /// Symbols this item plausibly relates to.
    pub symbols: Vec<Symbol>,
}

/// The unified stream item. An `enum` with data per variant is Rust's tagged
/// union: a `MarketEvent` is exactly one of these at a time.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MarketEvent {
    Candle(Candle),
    Tick(Tick),
    Book(OrderBook),
    News(NewsItem),
}

/// Opaque venue order identifier.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct OrderId(pub String);

/// How an order's quantity is expressed. Making this explicit prevents a costly
/// class of bug: confusing *base units* (0.5 BTC) with *quote notional* ($100).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "unit", content = "amount")]
pub enum OrderSize {
    /// Units of the base asset, e.g. `0.5` BTC.
    Base(Decimal),
    /// Notional in the quote currency, e.g. `100` USD of BTC.
    Quote(Decimal),
}

impl OrderSize {
    /// Resolve to base units given `price` (quote per base).
    pub fn base_units(&self, price: Decimal) -> Decimal {
        match self {
            OrderSize::Base(units) => *units,
            OrderSize::Quote(notional) => {
                if price.is_zero() {
                    Decimal::ZERO
                } else {
                    notional / price
                }
            }
        }
    }

    /// The raw amount, whichever unit it's in.
    pub fn amount(&self) -> Decimal {
        match self {
            OrderSize::Base(a) | OrderSize::Quote(a) => *a,
        }
    }
}

/// What a strategy/agent wants the engine to *attempt*. The engine, not the
/// caller, decides whether and how to actually place it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OrderRequest {
    pub symbol: Symbol,
    pub side: Side,
    /// Order quantity, with its unit (base vs quote) made explicit.
    pub size: OrderSize,
    pub order_type: OrderType,
    /// Required for `OrderType::Limit`, ignored for `Market`.
    pub limit_price: Option<Decimal>,
}

/// Lifecycle state of a placed order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderStatus {
    New,
    PartiallyFilled,
    Filled,
    Cancelled,
    Rejected,
}

/// A fill (execution) against an order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Fill {
    pub order_id: OrderId,
    pub symbol: Symbol,
    pub side: Side,
    pub qty: Decimal,
    pub price: Decimal,
    pub fee: Decimal,
    pub ts: DateTime<Utc>,
}

/// A net position in one symbol. `qty` is signed: positive = long, negative = short.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Position {
    pub symbol: Symbol,
    pub qty: Decimal,
    pub avg_price: Decimal,
}

/// Account snapshot: free cash plus open positions.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Portfolio {
    pub cash: Money,
    pub positions: Vec<Position>,
}

impl Portfolio {
    /// A fresh account funded with `cash` and no positions.
    pub fn new(cash: Money) -> Self {
        Portfolio {
            cash,
            positions: Vec::new(),
        }
    }
}

/// A directional hint emitted by a [`crate::Strategy`]. Strength is in `[-1, 1]`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Signal {
    pub symbol: Symbol,
    pub side: Side,
    pub strength: f64,
    pub ts: DateTime<Utc>,
}

/// The structured output of the LLM agent. The engine treats it as a *request*,
/// then applies risk limits and sizing before anything reaches a broker.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TradeProposal {
    pub symbol: Symbol,
    pub side: Side,
    /// Desired target **notional in the quote currency** (e.g. USD). The engine
    /// converts this to base units at order time using the current price.
    pub target_size: Decimal,
    /// Model's self-reported confidence in `[0, 1]`.
    pub confidence: f64,
    /// Human-readable reasoning, stored for audit.
    pub rationale: String,
}
