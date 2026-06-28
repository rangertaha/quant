//! The mode-parity trait set — the heart of the architecture.
//!
//! TEACHES (Rust): **traits** are Rust's interfaces. By writing the engine and
//! backtester against these traits (not concrete types), the *same* strategy
//! code runs in three modes just by swapping the implementation behind the
//! trait:
//!
//! | Mode     | `MarketStream`        | `Broker`                       |
//! |----------|-----------------------|--------------------------------|
//! | Backtest | replay from the store | simulated matcher (fees/slip)  |
//! | Paper    | live via MCP          | simulated fills at live prices |
//! | Live     | live via MCP          | real orders via broker MCP     |
//!
//! `#[async_trait]` lets trait methods be `async` (stable Rust can't yet put
//! `async fn` in a trait object directly). `Send + Sync` supertraits mean these
//! can be shared across `tokio` tasks/threads.

use async_trait::async_trait;
use futures::stream::BoxStream;

use crate::error::Result;
use crate::types::*;

/// Read historical bars. Implemented by the store (backtest) and by venue
/// adapters (live backfill).
#[async_trait]
pub trait MarketData: Send + Sync {
    async fn candles(
        &self,
        symbol: &Symbol,
        timeframe: Timeframe,
        range: TimeRange,
    ) -> Result<Vec<Candle>>;
}

/// Subscribe to a realtime push stream of [`MarketEvent`]s.
///
/// Returns a `BoxStream` — a heap-allocated, dynamically-typed async stream —
/// so different implementations (replay vs websocket) share one return type.
#[async_trait]
pub trait MarketStream: Send + Sync {
    async fn subscribe(&self, symbol: &Symbol) -> Result<BoxStream<'static, MarketEvent>>;
}

/// Place and manage orders at an execution venue.
#[async_trait]
pub trait Broker: Send + Sync {
    async fn place(&self, order: OrderRequest) -> Result<OrderId>;
    async fn cancel(&self, id: &OrderId) -> Result<()>;
    async fn positions(&self) -> Result<Vec<Position>>;
}

/// Context handed to a strategy on each event: its current view of the account.
/// Kept deliberately small for now; grows as strategies need more state.
#[derive(Debug, Clone)]
pub struct Ctx {
    pub portfolio: Portfolio,
}

/// A trading strategy. Crucially **venue-agnostic**: it reacts to events and
/// emits [`Signal`]s; it never talks to a broker directly. That separation is
/// what gives us backtest/paper/live parity.
pub trait Strategy: Send {
    /// Stable identifier, e.g. `"sma-cross"`.
    fn name(&self) -> &str;

    /// React to one market event, optionally emitting signals.
    fn on_event(&mut self, ctx: &mut Ctx, event: &MarketEvent) -> Vec<Signal>;
}
