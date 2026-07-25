//! Venue adapters. These implement ports from `core` and know nothing about
//! the engine — see docs/architecture/layout.md#the-dependency-rule.
pub mod binance;
pub mod binance_ws;
pub mod coinbase;
pub mod coinbase_ws;
pub mod generator;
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

/// How long a live feed may produce NOTHING before it is treated as dead.
///
/// Every venue read loop is `while let Some(msg) = ws.next().await`, which on a
/// half-open socket (a NAT/load-balancer idle drop, a wedged venue process)
/// stays pending FOREVER: no error, no EOF, so the reconnect wrapper — which
/// only re-enters when the inner future *returns* — never fires. The feed goes
/// silent and the engine keeps trading the last price it saw, with nothing in
/// the log. This bound turns that invisible stall into an ordinary reconnect.
///
/// Generous by design: it must exceed the quietest legitimate gap between
/// prints on a thin market/instrument, or a healthy-but-idle feed would flap.
pub const FEED_IDLE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

/// Run `stream` (a venue read loop that forwards items into the channel it is
/// given) and fail it when nothing arrives for `idle`.
///
/// The inner loop sends into a private channel that this function forwards from,
/// so "produced nothing" is observed WITHOUT touching any adapter: one place
/// covers every venue and both feeds. A stall returns `VenueUnavailable`, which
/// the resilient wrappers already handle — reconnect with backoff.
async fn with_idle_timeout<T, F, Fut>(
    idle: std::time::Duration,
    venue: Venue,
    tx: mpsc::Sender<T>,
    stream: F,
) -> Result<()>
where
    T: Send + 'static,
    F: FnOnce(mpsc::Sender<T>) -> Fut,
    Fut: std::future::Future<Output = Result<()>>,
{
    let (inner_tx, mut inner_rx) = mpsc::channel::<T>(256);
    let mut inner = std::pin::pin!(stream(inner_tx));
    loop {
        tokio::select! {
            // The read loop ended on its own (clean close or error) — its
            // verdict stands; the caller reconnects as before. Drain whatever
            // it had already produced first: those items are real data the
            // consumer must still get (the same "don't drop what was already
            // produced" rule the frontier's lane retirement follows).
            r = &mut inner => {
                while let Ok(item) = inner_rx.try_recv() {
                    if tx.send(item).await.is_err() {
                        break;
                    }
                }
                return r;
            }
            got = tokio::time::timeout(idle, inner_rx.recv()) => match got {
                Ok(Some(item)) => {
                    crate::observability::feed_item(venue.as_str());
                    if tx.send(item).await.is_err() {
                        return Ok(()); // consumer gone → clean stop
                    }
                }
                // Sender dropped: the read loop is finishing. `recv` now returns
                // None IMMEDIATELY every time, so looping here would spin the
                // CPU — wait for the future's verdict instead, bounded by the
                // same idle budget so a loop that drops its sender and then
                // never returns still becomes a reconnect rather than a hang.
                Ok(None) => {
                    return match tokio::time::timeout(idle, &mut inner).await {
                        Ok(r) => r,
                        Err(_) => Err(Error::VenueUnavailable(format!(
                            "stream ended but did not return within {}s",
                            idle.as_secs()
                        ))),
                    }
                }
                Err(_elapsed) => {
                    crate::observability::feed_disconnect(venue.as_str(), "stalled");
                    return Err(Error::VenueUnavailable(format!(
                        "no data for {}s — treating the socket as half-open",
                        idle.as_secs()
                    )));
                }
            },
        }
    }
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
        // A silent (half-open) socket fails the idle bound and reconnects,
        // instead of hanging forever with no error.
        match with_idle_timeout(FEED_IDLE_TIMEOUT, venue, tx.clone(), |itx| {
            stream_trades(venue, symbol, itx)
        })
        .await
        {
            // Clean stream end (server closed) or the receiver is gone. If the
            // receiver still wants data, reconnect; the loop guard sorts it out.
            // Log it: a venue that accepts the handshake and immediately closes
            // would otherwise reconnect in complete silence.
            Ok(()) => {
                crate::observability::feed_disconnect(venue.as_str(), "closed");
                tracing::info!("{venue} trade stream ended — reconnecting in {backoff}s");
            }
            Err(e) => {
                // A stall already counted itself as `stalled`; anything else is
                // a venue-reported failure.
                if !e.to_string().contains("half-open") {
                    crate::observability::feed_disconnect(venue.as_str(), "error");
                }
                // STOP on a failure reconnecting cannot fix. Revoked
                // credentials, a bad symbol, an unsupported timeframe: retrying
                // hammers the venue forever, keeps a dead feed looking alive,
                // and buries the real cause under a stream of the wrong error
                // code. The classification already exists (`net.rs` names auth
                // failures precisely so they are not retried) — this loop was
                // discarding it and reconnecting on everything.
                if !e.retryable() {
                    tracing::error!(
                        venue = %venue,
                        "FEED.PERMANENT: {e} — not reconnecting; fix the cause and restart"
                    );
                    return;
                }
                tracing::error!("VENUE.UNAVAILABLE: {e} — reconnecting in {backoff}s");
            }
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
        match with_idle_timeout(FEED_IDLE_TIMEOUT, venue, tx.clone(), |itx| {
            stream_quotes(venue, symbol, itx)
        })
        .await
        {
            Ok(()) => {
                crate::observability::feed_disconnect(venue.as_str(), "closed");
                tracing::info!("{venue} quote stream ended — reconnecting in {backoff}s");
            }
            Err(e) => {
                if !e.to_string().contains("half-open") {
                    crate::observability::feed_disconnect(venue.as_str(), "error");
                }
                tracing::error!("VENUE.UNAVAILABLE: {e} — reconnecting quotes in {backoff}s");
            }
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

    /// A HALF-OPEN socket — the read future stays pending forever with no error
    /// or EOF — must fail the idle bound and become a reconnect, instead of
    /// silently freezing the feed while the engine trades a stale price.
    #[tokio::test]
    async fn a_silent_feed_fails_the_idle_bound_instead_of_hanging() {
        let (tx, _rx) = mpsc::channel::<Tick>(4);
        // The true half-open shape: the read loop is alive and still HOLDS its
        // sender (as every adapter does), but nothing ever arrives.
        let r = with_idle_timeout(
            std::time::Duration::from_millis(50),
            Venue::Coinbase,
            tx,
            |itx| async move {
                let _held = itx; // keep the channel open, like a live socket
                std::future::pending::<Result<()>>().await
            },
        )
        .await;
        match r {
            Err(Error::VenueUnavailable(m)) => {
                assert!(m.contains("half-open"), "explains the stall: {m}")
            }
            other => panic!("a silent feed must fail, got {other:?}"),
        }
    }

    /// A read loop that DROPS its sender and then never returns must not spin
    /// the CPU (recv() then returns None instantly, forever) nor hang: the wait
    /// for its verdict is bounded by the same idle budget.
    #[tokio::test]
    async fn a_stream_that_drops_its_sender_without_returning_is_bounded() {
        let (tx, _rx) = mpsc::channel::<Tick>(4);
        let started = std::time::Instant::now();
        let r = with_idle_timeout(
            std::time::Duration::from_millis(50),
            Venue::Coinbase,
            tx,
            |_itx| async {
                // `_itx` is dropped here — the channel closes immediately.
                std::future::pending::<Result<()>>().await
            },
        )
        .await;
        assert!(
            r.is_err(),
            "a stream that never returns must fail, not hang"
        );
        assert!(
            started.elapsed() < std::time::Duration::from_secs(5),
            "bounded, and did not busy-spin"
        );
    }

    /// The idle bound must not fire while data keeps flowing, and items must
    /// pass through unchanged (the wrapper forwards, it does not filter).
    #[tokio::test]
    async fn a_live_feed_passes_through_and_never_trips_the_bound() {
        let (tx, mut rx) = mpsc::channel::<Tick>(8);
        let idle = std::time::Duration::from_millis(400);
        let task = tokio::spawn(async move {
            with_idle_timeout(idle, Venue::Coinbase, tx, |itx| async move {
                // Three ticks, each well inside the bound, then a clean end.
                for i in 1..=3 {
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                    let t = Tick {
                        ts: chrono::Utc::now(),
                        symbol: Symbol::new("BTC-USD").unwrap(),
                        price: crate::core::Price(rust_decimal::Decimal::from(i)),
                        size: crate::core::Quantity(rust_decimal::Decimal::from(1)),
                    };
                    if itx.send(t).await.is_err() {
                        break;
                    }
                }
                Ok(())
            })
            .await
        });
        let mut seen = 0;
        while let Some(_t) = rx.recv().await {
            seen += 1;
        }
        assert_eq!(seen, 3, "every tick forwarded");
        assert!(
            matches!(task.await, Ok(Ok(()))),
            "clean end, no idle failure"
        );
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
