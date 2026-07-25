//! Kalshi — US-regulated event-contract exchange (prediction markets).
//!
//! **Book-first.** Kalshi is a central limit order book of binary contracts
//! priced in cents (1..99 ¢ = probability 0.01..0.99). The valuable shape is the
//! order book, not OHLC candles — so this adapter advertises L1/L2
//! (`supported_levels`) and the book maintenance / normalization lives in
//! [`super::kalshi_ws`]. `candles` is deliberately unimplemented; a Kalshi market
//! has price *history* but that is a derived view, added later.
//!
//! See docs/planning/prediction-markets.md.

use async_trait::async_trait;

use crate::core::{Bar, Error, MarketDataLevel, Result, Symbol, TimeRange, Timeframe, Venue};
use crate::plugins::ingress::data_source::source::DataSource;

/// The Kalshi adapter. Holds no HTTP state yet — the live path is the websocket
/// book feed in [`super::kalshi_ws`].
#[derive(Default)]
pub struct Kalshi;

impl Kalshi {
    pub fn new() -> Self {
        Kalshi
    }
}

#[async_trait]
/// Deliberately NOT wrapped in [`Managed`](crate::plugins::sdk::managed::Managed),
/// unlike every other adapter.
///
/// The wrapper's value is in what it does *around* a candle fetch — retry, the
/// bar contract, malformed-row reporting — and Kalshi has no candle fetch to
/// wrap. Worse, the wrapper's `ensure_supported` would reject first against an
/// empty timeframe menu, replacing the explanatory error below ("use the L1/L2
/// book feed") with a generic "venue does not offer timeframe". Wrapping it
/// would cost information and buy nothing.
impl DataSource for Kalshi {
    fn venue(&self) -> Venue {
        Venue::Kalshi
    }

    /// None: Kalshi is book-first and serves no OHLC candles here (a candle view
    /// derived from price history is a later addition).
    fn supported_timeframes(&self) -> &'static [Timeframe] {
        &[]
    }

    /// L1 (top of book) and L2 (aggregated depth) via the websocket book feed.
    fn supported_levels(&self) -> &'static [MarketDataLevel] {
        &[MarketDataLevel::L1, MarketDataLevel::L2]
    }

    async fn candles(
        &self,
        _symbol: &Symbol,
        _tf: Timeframe,
        _range: TimeRange,
    ) -> Result<Vec<Bar>> {
        Err(Error::VenueUnavailable(
            "kalshi is a book-first venue; OHLC candles are not implemented — \
             use the L1/L2 book feed (kalshi_ws)"
                .into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn advertises_book_levels_not_candles() {
        let k = Kalshi::new();
        assert_eq!(k.venue(), Venue::Kalshi);
        assert!(k.supported_timeframes().is_empty());
        assert!(k.supported_levels().contains(&MarketDataLevel::L1));
        assert!(k.supported_levels().contains(&MarketDataLevel::L2));
    }

    #[tokio::test]
    async fn candles_are_refused_as_book_first() {
        let k = Kalshi::new();
        let sym = Symbol::new("INXD-23DEC29-B5000").unwrap();
        let range = TimeRange::new(
            chrono::Utc::now() - chrono::Duration::hours(1),
            chrono::Utc::now(),
        )
        .unwrap();
        let err = match k.candles(&sym, Timeframe::H1, range).await {
            Err(e) => e,
            Ok(_) => panic!("candles must be refused"),
        };
        assert_eq!(err.code(), "VENUE.UNAVAILABLE");
    }
}
