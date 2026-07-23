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
pub mod kraken_ws;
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
        // Polymarket is book-only, so its "trades" are synthesized ticks at the
        // top-of-book mid — this is what drives the bar-based loop on a prediction
        // market (see polymarket_ws::stream_trades). Both regions share the feed.
        Venue::PolymarketUs | Venue::PolymarketIntl => {
            polymarket_ws::stream_trades(symbol, tx).await
        }
        Venue::Kraken => Err(Error::VenueUnavailable(
            "kraken has no live trade feed — use --venue coinbase, binance, or massive".into(),
        )),
        other => Err(Error::VenueUnavailable(format!(
            "{other} has no live trade feed"
        ))),
    }
}

/// Whether a venue has a live trade feed (the venues [`stream_trades`] actually
/// serves, as opposed to the ones it refuses). The single source of truth for
/// "is a reconnect worth attempting" — a venue with no feed is a structural
/// error that retrying can never fix.
pub fn supports_trades(venue: Venue) -> bool {
    matches!(
        venue,
        Venue::Coinbase
            | Venue::Binance
            | Venue::Massive
            | Venue::PolymarketUs
            | Venue::PolymarketIntl
    )
}

/// Whether a venue has a live L1 quote feed ([`stream_quotes`] serves it). Only
/// Coinbase is wired today; the reconnect loop uses this to avoid retrying a
/// venue that structurally has no quote feed.
pub fn supports_quotes(venue: Venue) -> bool {
    matches!(venue, Venue::Coinbase)
}

/// Stream trades with **reconnect + capped exponential backoff** — the resilience
/// the live/paper loops need. A routine venue reset makes [`stream_trades`]
/// return `Err`; without a reconnect loop that single error ends the whole
/// session (the sender drops, the driving `rx.recv()` gets `None`, the loop
/// exits). This mirrors [`signal_source::stream_loop`]: retry until the receiver
/// is gone (a clean shutdown), backing off on repeated failures and resetting
/// after a healthy session so a flapping-but-recovering feed doesn't drift to the
/// cap.
///
/// Returns (rather than looping forever) when the venue has no trade feed —
/// reconnecting can't conjure one — or when the consumer has dropped `rx`.
pub async fn stream_trades_resilient(venue: Venue, symbol: &Symbol, tx: mpsc::Sender<Tick>) {
    use std::time::Duration;
    if !supports_trades(venue) {
        tracing::error!("VENUE.UNAVAILABLE: {venue} has no live trade feed — not reconnecting");
        return;
    }
    // A session that streamed at least this long was healthy: its later drop
    // should reconnect promptly rather than inherit an escalated delay.
    const HEALTHY: Duration = Duration::from_secs(30);
    let mut backoff = 1u64;
    while !tx.is_closed() {
        let started = tokio::time::Instant::now();
        match stream_trades(venue, symbol, tx.clone()).await {
            // Clean stream end (server closed) or the receiver is gone. If the
            // receiver still wants data, reconnect; the loop guard sorts it out.
            Ok(()) => {}
            Err(e) => tracing::error!("VENUE.UNAVAILABLE: {e} — reconnecting in {backoff}s"),
        }
        if tx.is_closed() {
            break; // consumer gone → shutting down, stop cleanly
        }
        if started.elapsed() >= HEALTHY {
            backoff = 1;
        }
        tokio::time::sleep(Duration::from_secs(backoff)).await;
        backoff = (backoff * 2).min(60);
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

/// Stream L1 quotes with **reconnect + capped exponential backoff**, the quote
/// analogue of [`stream_trades_resilient`]. A dropped socket must not end the
/// quote cache that `GET /quote` and server-side alert evaluation read. Returns
/// (rather than looping) when the venue has no quote feed — reconnecting cannot
/// conjure one — or when the consumer has dropped `rx`.
pub async fn stream_quotes_resilient(venue: Venue, symbol: &Symbol, tx: mpsc::Sender<Quote>) {
    use std::time::Duration;
    if !supports_quotes(venue) {
        tracing::error!("VENUE.UNAVAILABLE: {venue} has no live L1 quote feed — not reconnecting");
        return;
    }
    const HEALTHY: Duration = Duration::from_secs(30);
    let mut backoff = 1u64;
    while !tx.is_closed() {
        let started = tokio::time::Instant::now();
        match stream_quotes(venue, symbol, tx.clone()).await {
            Ok(()) => {}
            Err(e) => tracing::error!("VENUE.UNAVAILABLE: {e} — reconnecting quotes in {backoff}s"),
        }
        if tx.is_closed() {
            break;
        }
        if started.elapsed() >= HEALTHY {
            backoff = 1;
        }
        tokio::time::sleep(Duration::from_secs(backoff)).await;
        backoff = (backoff * 2).min(60);
    }
}

/// Stream a venue's live **order book** (L2) as [`MarketData::Book`] snapshots.
/// Kalshi is wired (authenticated — credentials come from the environment, see
/// [`kalshi_auth::KalshiCreds::from_env`]); Polymarket, Binance, and Kraken are
/// wired keyless (public depth websockets); other venues refuse.
pub async fn stream_book(
    venue: Venue,
    symbol: &Symbol,
    tx: mpsc::Sender<MarketData>,
) -> Result<()> {
    match venue {
        Venue::Kalshi => {
            let creds = kalshi_auth::KalshiCreds::from_env()?;
            kalshi_ws::stream_book(symbol, &creds, tx).await
        }
        Venue::PolymarketUs | Venue::PolymarketIntl => polymarket_ws::stream_book(symbol, tx).await,
        Venue::Binance => binance_ws::stream_book(symbol, tx).await,
        Venue::Kraken => kraken_ws::stream_book(symbol, tx).await,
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

    /// `supports_trades` must agree exactly with which venues `stream_trades`
    /// actually serves vs refuses — the resilient reconnect loop keys on it to
    /// decide whether a reconnect can ever succeed.
    #[tokio::test]
    async fn supports_trades_matches_the_dispatch() {
        for v in [
            Venue::Coinbase,
            Venue::Binance,
            Venue::Massive,
            // Polymarket is served via synthesized book-mid ticks (both regions).
            Venue::PolymarketUs,
            Venue::PolymarketIntl,
        ] {
            assert!(supports_trades(v), "{v} has a wired trade feed");
        }
        for v in [Venue::Kraken, Venue::Kalshi] {
            assert!(!supports_trades(v), "{v} has no trade feed");
            // ...and the dispatch refuses it, so the two never disagree.
            let (tx, _rx) = mpsc::channel(1);
            assert!(stream_trades(v, &sym(), tx).await.is_err());
        }
    }

    /// The resilient wrapper must NOT spin forever on a venue with no feed —
    /// reconnecting can't conjure one. It returns promptly instead of looping.
    #[tokio::test]
    async fn stream_trades_resilient_returns_at_once_for_an_unsupported_venue() {
        let (tx, _rx) = mpsc::channel(1);
        // If this looped it would hang the test (tokio test has no feed to close).
        stream_trades_resilient(Venue::Kraken, &sym(), tx).await;
    }

    /// `supports_quotes` agrees with which venues `stream_quotes` serves — only
    /// Coinbase today — so the resilient quote loop keys on it correctly.
    #[tokio::test]
    async fn supports_quotes_matches_the_dispatch() {
        assert!(supports_quotes(Venue::Coinbase), "coinbase has an L1 feed");
        for v in [Venue::Binance, Venue::Kraken, Venue::Massive, Venue::Kalshi] {
            assert!(!supports_quotes(v), "{v} has no L1 quote feed");
            let (tx, _rx) = mpsc::channel(1);
            assert!(stream_quotes(v, &sym(), tx).await.is_err());
        }
    }

    /// The resilient quote wrapper returns at once for a venue with no quote
    /// feed rather than spinning (which would hang the test).
    #[tokio::test]
    async fn stream_quotes_resilient_returns_at_once_for_an_unsupported_venue() {
        let (tx, _rx) = mpsc::channel(1);
        stream_quotes_resilient(Venue::Kraken, &sym(), tx).await;
    }

    /// Once the consumer drops the receiver, the resilient loop stops cleanly
    /// rather than reconnecting to feed no one.
    #[tokio::test]
    async fn stream_trades_resilient_stops_when_the_receiver_is_gone() {
        let (tx, rx) = mpsc::channel::<Tick>(1);
        drop(rx); // receiver gone before the loop even starts
        stream_trades_resilient(Venue::Coinbase, &sym(), tx).await;
    }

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

    /// Any other unwired venue (Kalshi, book-only with no synthesized-tick feed) is
    /// refused generically. Polymarket is NOT here — it now has a synthesized feed.
    #[tokio::test]
    async fn stream_trades_refuses_other_venues_generically() {
        for v in [Venue::Kalshi] {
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

    // -- stream_book: Kalshi, Kraken, Binance, and Polymarket are wired -------

    /// Every venue except the wired book feeds (Kalshi, Kraken, Binance,
    /// Polymarket) refuses the order-book feed, naming itself — their keyless
    /// book feeds are wired and proven by those adapters' own tests.
    #[tokio::test]
    async fn stream_book_refuses_every_unwired_venue() {
        for v in [Venue::Coinbase, Venue::Massive] {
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
