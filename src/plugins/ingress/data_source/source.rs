//! The `DataSource` port: a venue that serves historical bars.
//!
//! This trait is the whole reason a second venue exists. A port with one
//! implementation is a guess — nothing forces it to describe *venues* rather
//! than *Coinbase*. The Kraken adapter is what makes it honest, and it does so
//! by disagreeing with Coinbase in three concrete ways the port must absorb:
//!
//! - **Symbol vocabulary.** Coinbase trades `BTC-USD`; Kraken calls the same
//!   pair `XBTUSD`. The engine's `Symbol` is neither — each adapter translates.
//! - **Timeframe menu.** Coinbase offers a 6-hour candle; Kraken does not. So
//!   `supported_timeframes` cannot be a constant shared by both.
//! - **Error signalling.** Coinbase reports failure with an HTTP status; Kraken
//!   returns HTTP 200 with an `error` array in the body. A port modelled only
//!   on Coinbase would read a Kraken error as success.
//!
//! Anything that survives all three is a real abstraction.

use async_trait::async_trait;

use crate::core::{Bar, Error, MarketDataLevel, Result, Symbol, TimeRange, Timeframe, Venue};

/// A venue that can serve historical candles for backfill.
///
/// Deliberately *not* a broker. A data source reads the market; a `Broker`
/// changes it. Today Coinbase happens to implement both, which is exactly what
/// lets the two responsibilities blur — keeping the traits separate means a
/// pure data provider (Polygon, say — see PLAN.md) can be added with no broker
/// attached, and the compiler enforces that a backfill never accidentally holds
/// something that can place an order.
#[async_trait]
pub trait DataSource: Send + Sync {
    /// Which venue this serves. Bars it returns carry this in `Bar::venue`.
    fn venue(&self) -> Venue;

    /// The timeframes this venue actually offers.
    ///
    /// Per-venue, not a shared constant: declaring it is what lets a request
    /// for a timeframe the venue does not serve fail at submission rather than
    /// after a fetch returns nothing.
    fn supported_timeframes(&self) -> &'static [Timeframe];

    /// Fetch every bar in `range`, paginating as the venue requires.
    ///
    /// Contract every implementation must honour, so a caller can treat two
    /// venues identically:
    ///
    /// - bars are oldest-first, de-duplicated by `ts_open`, and clamped to
    ///   `range`;
    /// - malformed rows are dropped at the boundary, never returned;
    /// - an unsupported timeframe is `Error::UnsupportedTimeframe`, checked
    ///   before any request goes out.
    async fn candles(&self, symbol: &Symbol, tf: Timeframe, range: TimeRange) -> Result<Vec<Bar>>;

    /// Which live market-data depth levels this venue can stream — L1 quotes, L2
    /// depth, L3 order-by-order (see [`MarketDataLevel`]).
    ///
    /// Default: none. A venue opts in by overriding, and only claims a level it
    /// actually serves, so a caller never subscribes to depth that never arrives.
    /// Historical `candles` are unaffected — this describes the *live* feed.
    fn supported_levels(&self) -> &'static [MarketDataLevel] {
        &[]
    }

    /// Default guard every implementation shares: reject a timeframe this venue
    /// does not offer, naming the venue.
    ///
    /// A provided method rather than copy-pasted into each adapter — the check
    /// is identical, only the menu differs, and the menu comes from
    /// `supported_timeframes`.
    fn ensure_supported(&self, tf: Timeframe) -> Result<()> {
        if self.supported_timeframes().contains(&tf) {
            Ok(())
        } else {
            Err(Error::UnsupportedTimeframe {
                venue: self.venue().to_string(),
                timeframe: tf.to_string(),
            })
        }
    }
}

/// Construct the data source for a venue.
///
/// The one place that maps a `Venue` to its adapter. A new venue is wired in
/// here and nowhere else; every caller takes a `Box<dyn DataSource>` and never
/// learns which one it holds.
///
/// Fallible: every venue now has a data adapter, but the `Result` is kept so
/// adding a *named-but-unbuilt* venue in future is a clear error at the boundary
/// rather than a fake adapter forced into the match.
pub fn for_venue(venue: Venue) -> Result<Box<dyn DataSource>> {
    match venue {
        Venue::Coinbase => Ok(Box::new(crate::plugins::sdk::managed::Managed::new(
            super::Coinbase::new(),
            crate::net::Profile::Venue,
        ))),
        // Wrapped: the SDK supplies retry/backoff, the bar contract, and
        // instrumentation; the adapter only fetches raw rows.
        Venue::Kraken => Ok(Box::new(crate::plugins::sdk::managed::Managed::new(
            super::Kraken::new(),
            crate::net::Profile::Venue,
        ))),
        Venue::Binance => Ok(Box::new(crate::plugins::sdk::managed::Managed::new(
            super::Binance::new(),
            crate::net::Profile::Venue,
        ))),
        Venue::Massive => Ok(Box::new(crate::plugins::sdk::managed::Managed::new(
            super::Massive::new(),
            crate::net::Profile::Venue,
        ))),
        // Book-first: Kalshi serves L1/L2 via the websocket book feed, not
        // candles — `candles` on it returns a clear error.
        Venue::Kalshi => Ok(Box::new(super::Kalshi::new())),
        // Candle-serving: Polymarket's public CLOB exposes a probability price
        // series (`prices-history`); one adapter serves both entities.
        Venue::PolymarketUs | Venue::PolymarketIntl => {
            Ok(Box::new(crate::plugins::sdk::managed::Managed::new(
                super::Polymarket::new(venue),
                crate::net::Profile::Venue,
            )))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_factory_returns_a_source_for_each_venue() {
        assert_eq!(for_venue(Venue::Coinbase).unwrap().venue(), Venue::Coinbase);
        assert_eq!(for_venue(Venue::Kraken).unwrap().venue(), Venue::Kraken);
    }

    /// Both prediction-market venues now have adapters: Kalshi (book-first) and
    /// Polymarket (candle-serving), the latter for each entity, reporting its own
    /// venue back.
    #[test]
    fn kalshi_and_polymarket_both_have_adapters() {
        assert_eq!(for_venue(Venue::Kalshi).unwrap().venue(), Venue::Kalshi);
        for v in [Venue::PolymarketUs, Venue::PolymarketIntl] {
            assert_eq!(
                for_venue(v).unwrap().venue(),
                v,
                "{v} adapter reports its venue"
            );
        }
    }

    /// The two venues genuinely disagree on their menus — the property that
    /// makes `supported_timeframes` a method rather than a shared constant.
    #[test]
    fn the_two_venues_offer_different_timeframes() {
        let coinbase = for_venue(Venue::Coinbase).unwrap();
        let kraken = for_venue(Venue::Kraken).unwrap();

        assert!(
            coinbase.supported_timeframes().contains(&Timeframe::H6),
            "Coinbase offers a 6-hour candle"
        );
        assert!(
            !kraken.supported_timeframes().contains(&Timeframe::H6),
            "Kraken does not — the abstraction must absorb this"
        );
    }

    #[test]
    fn a_venue_only_advertises_market_data_levels_it_serves() {
        // Coinbase streams L1 quotes (ticker); Kraken streams an L1/L2 book;
        // Massive advertises nothing live (backfill only).
        assert!(for_venue(Venue::Coinbase)
            .unwrap()
            .supported_levels()
            .contains(&MarketDataLevel::L1));
        assert!(for_venue(Venue::Kraken)
            .unwrap()
            .supported_levels()
            .contains(&MarketDataLevel::L2));
        assert!(for_venue(Venue::Massive)
            .unwrap()
            .supported_levels()
            .is_empty());
    }

    #[test]
    fn ensure_supported_rejects_a_timeframe_the_venue_lacks() {
        let kraken = for_venue(Venue::Kraken).unwrap();
        let err = kraken
            .ensure_supported(Timeframe::H6)
            .expect_err("unsupported");
        assert_eq!(err.code(), "VALIDATION.UNSUPPORTED_TIMEFRAME");
        assert!(err.to_string().contains("kraken"), "names the venue: {err}");
    }
}
