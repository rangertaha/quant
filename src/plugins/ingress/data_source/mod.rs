//! Venue adapters. These implement ports from `core` and know nothing about
//! the engine — see docs/architecture/layout.md#the-dependency-rule.
pub mod binance;
pub mod binance_ws;
pub mod coinbase;
pub mod coinbase_ws;
pub mod kalshi;
pub mod kalshi_auth;
pub mod kalshi_ws;
pub mod kraken;
pub mod massive;
pub mod massive_ws;
pub mod polymarket;
pub mod polymarket_ws;
pub mod source;
pub use binance::Binance;
pub use coinbase::Coinbase;
pub use kalshi::Kalshi;
pub use kraken::Kraken;
pub use massive::Massive;
pub use polymarket::Polymarket;
pub use source::{for_venue, DataSource};

use crate::core::event::Tick;
use crate::core::{Error, MarketData, Quote, Result, Symbol, Venue};
use tokio::sync::mpsc;

/// Stream a venue's live trades into `tx` — the one place a `Venue` maps to its
/// websocket feed, so paper and live pick a feed the same way `for_venue` picks
/// a backfill source. Kraken has no live adapter yet and is a plain refusal
/// rather than a silent no-feed.
pub async fn stream_trades(venue: Venue, symbol: &Symbol, tx: mpsc::Sender<Tick>) -> Result<()> {
    match venue {
        Venue::Coinbase => coinbase_ws::stream_trades(symbol, tx).await,
        Venue::Binance => binance_ws::stream_trades(symbol, tx).await,
        Venue::Massive => massive_ws::stream_trades(symbol, tx).await,
        Venue::Kraken => Err(Error::VenueUnavailable(
            "kraken has no live trade feed — use --venue coinbase, binance, or massive".into(),
        )),
        other => Err(Error::VenueUnavailable(format!(
            "{other} has no live trade feed"
        ))),
    }
}

/// Stream a venue's live **L1 quotes** (best bid/ask) into `tx`. The quote
/// analogue of [`stream_trades`]; a venue must advertise `L1` in
/// `DataSource::supported_levels`. Only Coinbase is wired today — others refuse
/// rather than silently produce nothing.
pub async fn stream_quotes(venue: Venue, symbol: &Symbol, tx: mpsc::Sender<Quote>) -> Result<()> {
    match venue {
        Venue::Coinbase => coinbase_ws::stream_quotes(symbol, tx).await,
        other => Err(Error::VenueUnavailable(format!(
            "{other} has no live L1 quote feed yet — only coinbase"
        ))),
    }
}

/// Stream a venue's live **order book** (L2) as [`MarketData::Book`] snapshots.
/// Kalshi is wired (authenticated — credentials come from the environment, see
/// [`kalshi_auth::KalshiCreds::from_env`]); Polymarket and Binance are wired
/// keyless (public depth websockets); other venues refuse.
pub async fn stream_book(venue: Venue, symbol: &Symbol, tx: mpsc::Sender<MarketData>) -> Result<()> {
    match venue {
        Venue::Kalshi => {
            let creds = kalshi_auth::KalshiCreds::from_env()?;
            kalshi_ws::stream_book(symbol, &creds, tx).await
        }
        Venue::PolymarketUs | Venue::PolymarketIntl => {
            polymarket_ws::stream_book(symbol, tx).await
        }
        Venue::Binance => binance_ws::stream_book(symbol, tx).await,
        other => Err(Error::VenueUnavailable(format!(
            "{other} has no live order-book feed"
        ))),
    }
}

#[cfg(test)]
mod tests {
    //! These cover the venue→feed dispatch in this module: every *refusal* branch
    //! is exercised without a socket. The wired branches (Coinbase/Binance/Massive
    //! trades, Coinbase quotes, Kalshi book) open a real connection and are proven
    //! by their own adapters' tests, not here.
    use super::*;

    fn sym() -> Symbol {
        Symbol::new("BTC-USD").unwrap()
    }

    // -- stream_trades: only Coinbase/Binance/Massive are wired ----------------

    /// Kraken is a *named* refusal, not a silent no-feed, and it points the
    /// operator at the venues that do have a live trade feed.
    #[tokio::test]
    async fn stream_trades_refuses_kraken_by_name() {
        let (tx, _rx) = mpsc::channel(1);
        let err = stream_trades(Venue::Kraken, &sym(), tx).await.unwrap_err();
        match err {
            Error::VenueUnavailable(msg) => {
                assert!(msg.contains("kraken"), "message names the venue: {msg}");
                assert!(
                    msg.contains("coinbase") && msg.contains("binance") && msg.contains("massive"),
                    "message points at the wired alternatives: {msg}"
                );
            }
            other => panic!("expected VenueUnavailable, got {other:?}"),
        }
    }

    /// Any other unwired venue (a prediction market here) is refused generically.
    #[tokio::test]
    async fn stream_trades_refuses_other_venues_generically() {
        for v in [Venue::Kalshi, Venue::PolymarketUs, Venue::PolymarketIntl] {
            let (tx, _rx) = mpsc::channel(1);
            let err = stream_trades(v, &sym(), tx).await.unwrap_err();
            match err {
                Error::VenueUnavailable(msg) => assert!(
                    msg.contains(v.as_str()) && msg.contains("no live trade feed"),
                    "message names {v} and the reason: {msg}"
                ),
                other => panic!("expected VenueUnavailable for {v}, got {other:?}"),
            }
        }
    }

    // -- stream_quotes: only Coinbase is wired --------------------------------

    /// Every venue except Coinbase refuses L1 quotes, naming itself and pointing
    /// at the one wired feed.
    #[tokio::test]
    async fn stream_quotes_refuses_every_venue_but_coinbase() {
        for v in [
            Venue::Kraken,
            Venue::Binance,
            Venue::Massive,
            Venue::Kalshi,
            Venue::PolymarketUs,
            Venue::PolymarketIntl,
        ] {
            let (tx, _rx) = mpsc::channel(1);
            let err = stream_quotes(v, &sym(), tx).await.unwrap_err();
            match err {
                Error::VenueUnavailable(msg) => assert!(
                    msg.contains(v.as_str()) && msg.contains("coinbase"),
                    "message names {v} and the wired alternative: {msg}"
                ),
                other => panic!("expected VenueUnavailable for {v}, got {other:?}"),
            }
        }
    }

    // -- stream_book: Kalshi and Polymarket are wired -------------------------

    /// Every venue except the wired book feeds (Kalshi, Polymarket, Binance)
    /// refuses the order-book feed, naming itself. Polymarket and Binance are
    /// excluded here because their keyless book feeds are now wired — proven by
    /// those adapters' own tests.
    #[tokio::test]
    async fn stream_book_refuses_every_unwired_venue() {
        for v in [
            Venue::Coinbase,
            Venue::Kraken,
            Venue::Massive,
        ] {
            let (tx, _rx) = mpsc::channel(1);
            let err = stream_book(v, &sym(), tx).await.unwrap_err();
            match err {
                Error::VenueUnavailable(msg) => assert!(
                    msg.contains(v.as_str()) && msg.contains("no live order-book feed"),
                    "message names {v} and the reason: {msg}"
                ),
                other => panic!("expected VenueUnavailable for {v}, got {other:?}"),
            }
        }
    }
}
