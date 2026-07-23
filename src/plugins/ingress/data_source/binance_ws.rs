//! Binance live trade feed — free, public, keyless.
//!
//! The streaming counterpart to [`binance`](super::binance)'s batch klines, and
//! the mirror of [`coinbase_ws`](super::coinbase_ws): ticks in over an `mpsc`,
//! bars built later by the shared `data::aggregate`. Binance addresses a stream
//! by URL (`/ws/<symbol>@trade`), so there is no subscribe frame to send — the
//! socket delivers that symbol's trades from the moment it opens.

use chrono::{TimeZone, Utc};
use futures_util::StreamExt;
use rust_decimal::Decimal;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

use super::binance::to_binance_symbol_lower;
use crate::core::event::Tick;
use crate::core::{BookSnapshot, Error, Level, MarketData, Price, Quantity, Result, Symbol};

// The public market-data websocket host (not `stream.binance.com`, which is
// geo-blocked in restricted regions) — keyless, unrestricted. Serves both the
// trade feed (`@trade`) and the partial-book depth feed (`@depth20@100ms`).
const WS_BASE: &str = "wss://data-stream.binance.vision/ws";

// The partial-book depth stream: the top-20 book, pushed every 100 ms. Each
// frame is a FULL snapshot, so — unlike Polymarket/Kalshi — there is no delta to
// fold; every tick replaces the book outright.
const DEPTH_STREAM: &str = "@depth20@100ms";

/// Stream one symbol's trades, forwarding ticks over `tx`.
///
/// `mpsc`, not `broadcast`: broadcast drops for slow receivers, and drop-on-lag
/// is scheduler-dependent — nondeterminism upstream of a core whose value is
/// determinism.
pub async fn stream_trades(symbol: &Symbol, tx: mpsc::Sender<Tick>) -> Result<()> {
    stream_trades_at(WS_BASE, symbol, tx).await
}

/// [`stream_trades`] against an explicit base URL — the seam a test points at an
/// in-process server. Binance addresses a stream by URL, so the stream name
/// (`<symbol>@trade`) is appended to `base` exactly as against the live host.
/// The public entry passes the hardcoded [`WS_BASE`].
async fn stream_trades_at(base: &str, symbol: &Symbol, tx: mpsc::Sender<Tick>) -> Result<()> {
    let url = format!("{base}/{}@trade", to_binance_symbol_lower(symbol));
    let (mut ws, _) = tokio_tungstenite::connect_async(&url)
        .await
        .map_err(|e| Error::VenueUnavailable(format!("websocket connect: {e}")))?;

    while let Some(msg) = ws.next().await {
        let msg = msg.map_err(|e| Error::VenueUnavailable(format!("stream: {e}")))?;
        let Message::Text(text) = msg else { continue };

        let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
            continue;
        };
        if let Some(tick) = parse_trade(&v, symbol) {
            if tx.send(tick).await.is_err() {
                break; // consumer gone — stop cleanly
            }
        }
    }
    Ok(())
}

/// Parse a Binance `trade` event into a tick. Trade time `T` is epoch **millis**;
/// price `p` and quantity `q` are strings.
fn parse_trade(v: &serde_json::Value, symbol: &Symbol) -> Option<Tick> {
    if v.get("e")?.as_str()? != "trade" {
        return None;
    }
    let ts = Utc.timestamp_millis_opt(v.get("T")?.as_i64()?).single()?;
    let price: Decimal = v.get("p")?.as_str()?.parse().ok()?;
    let size: Decimal = v.get("q")?.as_str()?.parse().ok()?;
    // A non-positive price (or negative size) is malformed feed data. This stream
    // is wired — trades aggregate into OHLCV bars strategies act on — so a
    // 0/negative price must not become a bar's open/close. Mirrors parse_ticker /
    // parse_match on the Coinbase adapter.
    if price <= Decimal::ZERO || size < Decimal::ZERO {
        return None;
    }
    Some(Tick {
        ts,
        symbol: symbol.clone(),
        price: Price(price),
        size: Quantity(size),
    })
}

/// Stream one symbol's live L2 order book, forwarding [`MarketData::Book`]
/// snapshots over `tx`. Keyless, like [`stream_trades`].
///
/// Binance's `@depth20@100ms` channel pushes a full top-20 book each tick, so a
/// snapshot is emitted directly — there is no delta to fold and no subscribe
/// frame to send (the stream is named in the URL path).
pub async fn stream_book(symbol: &Symbol, tx: mpsc::Sender<MarketData>) -> Result<()> {
    stream_book_at(WS_BASE, symbol, tx).await
}

/// [`stream_book`] against an explicit base URL — the seam a test points at an
/// in-process server, mirroring [`stream_trades_at`]. The stream name
/// (`<symbol>@depth20@100ms`) is appended to `base` exactly as against the live
/// host. The public entry passes the hardcoded [`WS_BASE`].
async fn stream_book_at(base: &str, symbol: &Symbol, tx: mpsc::Sender<MarketData>) -> Result<()> {
    let url = format!("{base}/{}{DEPTH_STREAM}", to_binance_symbol_lower(symbol));
    let (mut ws, _) = tokio_tungstenite::connect_async(&url)
        .await
        .map_err(|e| Error::VenueUnavailable(format!("websocket connect: {e}")))?;

    while let Some(msg) = ws.next().await {
        let msg = msg.map_err(|e| Error::VenueUnavailable(format!("stream: {e}")))?;
        let Message::Text(text) = msg else { continue };

        let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
            continue;
        };
        if let Some(snap) = parse_book(&v, symbol) {
            // Each frame is a full top-N snapshot (not a fold), so a crossed book
            // is transient venue noise the next tick replaces — skip it rather
            // than emit a corrupt top or force a reconnect.
            if snap.is_crossed() {
                continue;
            }
            if tx.send(MarketData::Book(snap)).await.is_err() {
                break; // consumer gone — stop cleanly
            }
        }
    }
    Ok(())
}

/// Parse a Binance `@depth20` partial-book frame into a normalized
/// [`BookSnapshot`]. The frame is a full top-20 snapshot each tick —
/// `{"lastUpdateId":..,"bids":[["px","qty"],..],"asks":[["px","qty"],..]}` — and
/// on a combined stream it may arrive wrapped as `{"stream":..,"data":{..}}`, so
/// the inner `data` object is unwrapped when present.
///
/// Prices/sizes are strings. Binance already delivers bids best-first
/// (descending) and asks best-first (ascending), but we sort defensively — like
/// the Polymarket/Kraken adapters — so a mis-ordered frame (venue glitch, a
/// reordering proxy, an envelope change) can never yield a wrong or crossed top
/// of book. Malformed / zero / non-positive rows are dropped; a one-sided (or
/// empty) frame yields `None` — a book with no real top is not worth emitting.
fn parse_book(v: &serde_json::Value, symbol: &Symbol) -> Option<BookSnapshot> {
    // Combined streams wrap the payload in `{"stream":..,"data":{..}}`; the bare
    // single-stream form has bids/asks at the top level. Unwrap `data` if present.
    let payload = v.get("data").unwrap_or(v);

    let mut bids = parse_levels(payload.get("bids"));
    let mut asks = parse_levels(payload.get("asks"));
    // A one-sided (or empty) book has no quote — drop it.
    if bids.is_empty() || asks.is_empty() {
        return None;
    }
    // Best-first: highest bid, lowest ask — regardless of the frame's order.
    bids.sort_by_key(|l| std::cmp::Reverse(l.price.0));
    asks.sort_by_key(|l| l.price.0);
    Some(BookSnapshot {
        ts: Utc::now(),
        symbol: symbol.clone(),
        bids,
        asks,
    })
}

/// Parse a `[["px","qty"], …]` depth array into [`Level`]s, dropping any
/// malformed entry and any non-positive price/size (not a resting order).
/// Binance's per-side ordering is preserved (it is already best-first).
fn parse_levels(v: Option<&serde_json::Value>) -> Vec<Level> {
    let Some(arr) = v.and_then(|x| x.as_array()) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|lvl| {
            let row = lvl.as_array()?;
            let price = parse_decimal(row.first()?)?;
            let size = parse_decimal(row.get(1)?)?;
            if price <= Decimal::ZERO || size <= Decimal::ZERO {
                return None;
            }
            Some(Level {
                price: Price(price),
                size: Quantity(size),
            })
        })
        .collect()
}

/// Binance sends depth prices/sizes as JSON strings (`"42000.50"`), parsed
/// exactly. Tolerates a numeric JSON value as a fallback — but that path goes
/// through serde_json's f64 (no `arbitrary_precision`), so it is the shortest
/// f64 round-trip, exact only for ≤15 significant digits (see
/// `kraken_ws::parse_decimal`). Binance's string encoding means the exact path
/// is the one actually taken.
fn parse_decimal(v: &serde_json::Value) -> Option<Decimal> {
    if let Some(s) = v.as_str() {
        s.parse().ok()
    } else if v.is_number() {
        v.to_string().parse().ok()
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    fn sym() -> Symbol {
        Symbol::new("BTC-USD").unwrap()
    }

    #[test]
    fn a_trade_event_becomes_a_tick_from_millis_and_strings() {
        let v: serde_json::Value = serde_json::from_str(
            r#"{"e":"trade","E":1704067200123,"s":"BTCUSDT","t":42,
                "p":"42000.50","q":"0.01","T":1704067200000,"m":false}"#,
        )
        .unwrap();
        let tick = parse_trade(&v, &sym()).unwrap();
        assert_eq!(tick.price, Price(dec!(42000.50)));
        assert_eq!(tick.size, Quantity(dec!(0.01)));
        assert_eq!(tick.ts.timestamp(), 1_704_067_200);
    }

    #[test]
    fn a_nonpositive_price_or_negative_size_trade_is_dropped() {
        // A malformed print must not become a bar's OHLC. A zero-size but
        // positively-priced print is still kept (degenerate, not invalid).
        for bad in [
            r#"{"e":"trade","p":"0","q":"1","T":1704067200000}"#,
            r#"{"e":"trade","p":"-5","q":"1","T":1704067200000}"#,
            r#"{"e":"trade","p":"100","q":"-1","T":1704067200000}"#,
        ] {
            let v: serde_json::Value = serde_json::from_str(bad).unwrap();
            assert!(parse_trade(&v, &sym()).is_none(), "should drop: {bad}");
        }
        let ok: serde_json::Value =
            serde_json::from_str(r#"{"e":"trade","p":"100","q":"0","T":1704067200000}"#).unwrap();
        assert_eq!(parse_trade(&ok, &sym()).unwrap().price, Price(dec!(100)));
    }

    #[test]
    fn non_trade_events_and_malformed_messages_are_ignored() {
        for text in [
            r#"{"e":"kline","k":{}}"#,
            r#"{"e":"trade","T":1704067200000}"#, // no price/qty
            r#"{"e":"trade","p":"x","q":"1","T":1704067200000}"#, // bad price
            r#"{"e":"trade","p":"1","q":"1","T":"nope"}"#, // bad time
        ] {
            let v: serde_json::Value = serde_json::from_str(text).unwrap();
            assert!(parse_trade(&v, &sym()).is_none(), "should ignore: {text}");
        }
    }

    #[test]
    fn a_trade_missing_the_event_field_is_ignored() {
        // Without `e` there is no way to know the frame is a trade — drop it.
        let v: serde_json::Value =
            serde_json::from_str(r#"{"p":"1","q":"1","T":1704067200000}"#).unwrap();
        assert!(parse_trade(&v, &sym()).is_none());
    }

    #[test]
    fn a_trade_with_a_bad_quantity_is_ignored() {
        let v: serde_json::Value =
            serde_json::from_str(r#"{"e":"trade","p":"1","q":"NaN","T":1704067200000}"#).unwrap();
        assert!(parse_trade(&v, &sym()).is_none());
    }

    #[test]
    fn a_trade_with_numeric_price_and_qty_not_strings_is_ignored() {
        // Binance sends p/q as strings; JSON numbers fail as_str() and are dropped
        // rather than silently mis-parsed.
        let v: serde_json::Value =
            serde_json::from_str(r#"{"e":"trade","p":42000.5,"q":0.01,"T":1704067200000}"#)
                .unwrap();
        assert!(parse_trade(&v, &sym()).is_none());
    }

    #[test]
    fn a_trade_with_a_string_timestamp_is_ignored() {
        // T is documented as epoch millis (a number); a stringified number is not
        // accepted by as_i64().
        let v: serde_json::Value =
            serde_json::from_str(r#"{"e":"trade","p":"1","q":"1","T":"1704067200000"}"#).unwrap();
        assert!(parse_trade(&v, &sym()).is_none());
    }

    #[test]
    fn a_trade_stamps_the_requested_symbol() {
        // The frame's `s` (BTCUSDT) is ignored; the caller's Symbol is stamped.
        let v: serde_json::Value = serde_json::from_str(
            r#"{"e":"trade","s":"BTCUSDT","p":"1","q":"1","T":1704067200000}"#,
        )
        .unwrap();
        let tick = parse_trade(&v, &sym()).unwrap();
        assert_eq!(tick.symbol, sym());
    }

    #[test]
    fn a_trade_time_uses_trade_time_millis_not_event_time() {
        // Only the trade time `T` is read; the event time `E` must not leak in.
        let v: serde_json::Value = serde_json::from_str(
            r#"{"e":"trade","E":1704067200999,"p":"1","q":"1","T":1704067200000}"#,
        )
        .unwrap();
        let tick = parse_trade(&v, &sym()).unwrap();
        assert_eq!(tick.ts.timestamp_millis(), 1_704_067_200_000);
    }

    // -- live socket: stream_trades_at ----------------------------------------
    //
    // Binance has no subscribe frame — the stream is named in the URL path
    // (`/<symbol>@trade`). A throwaway in-process server captures the requested
    // path on the handshake, then feeds a documented trade frame, exercising the
    // streaming loop the pure `parse_trade` tests cannot reach.
    use futures_util::SinkExt;
    use tokio::net::TcpListener;
    use tokio::sync::mpsc as test_mpsc;
    use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
    use tokio_tungstenite::{accept_async, accept_hdr_async};

    /// The stream loop connects to `<base>/<symbol>@trade`, drains a `trade`
    /// frame into `tx`, and ends with `Ok(())` on a clean close. A binary frame
    /// on the socket is skipped, not parsed.
    // The `accept_hdr_async` callback's return type (`Result<Response,
    // ErrorResponse>`) is fixed by tungstenite's `Callback` trait, so the large
    // `Err` variant is not ours to shrink.
    #[allow(clippy::result_large_err)]
    #[tokio::test]
    async fn stream_trades_at_addresses_the_symbol_stream_and_delivers_a_tick() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (path_tx, path_rx) = tokio::sync::oneshot::channel::<String>();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut sender = Some(path_tx);
            let capture = |req: &Request, resp: Response| {
                if let Some(s) = sender.take() {
                    let _ = s.send(req.uri().path().to_string());
                }
                Ok(resp)
            };
            let mut ws = accept_hdr_async(stream, capture).await.unwrap();
            ws.send(Message::Binary(vec![9, 9].into())).await.ok();
            ws.send(Message::Text(
                r#"{"e":"trade","E":1704067200123,"s":"BTCUSDT","t":42,
                        "p":"42000.50","q":"0.01","T":1704067200000,"m":false}"#
                    .to_string()
                    .into(),
            ))
            .await
            .ok();
            ws.close(None).await.ok();
        });

        let (tx, mut rx) = test_mpsc::channel(4);
        let result = stream_trades_at(&format!("ws://{addr}"), &sym(), tx).await;

        let path = path_rx.await.unwrap();
        assert_eq!(path, format!("/{}@trade", to_binance_symbol_lower(&sym())));

        let tick = rx.recv().await.expect("one tick made it through");
        assert_eq!(tick.price, Price(dec!(42000.50)));
        assert_eq!(tick.size, Quantity(dec!(0.01)));
        assert!(result.is_ok(), "a clean close ends the loop with Ok(())");
    }

    /// A connection reset without a close handshake surfaces as a named
    /// `VenueUnavailable` stream error — the reconnect-worthy path.
    #[tokio::test]
    async fn stream_trades_at_reports_a_reset_as_a_stream_error() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(stream).await.unwrap();
            ws.send(Message::Text(
                r#"{"e":"trade","p":"1","q":"1","T":1704067200000}"#.to_string().into(),
            ))
            .await
            .ok();
            drop(ws); // no close handshake → the client sees a reset
        });

        let (tx, mut rx) = test_mpsc::channel(4);
        let result = stream_trades_at(&format!("ws://{addr}"), &sym(), tx).await;
        rx.recv().await.expect("the tick before the reset arrives");
        match result {
            Err(Error::VenueUnavailable(msg)) => {
                assert!(msg.contains("stream"), "names the stream stage: {msg}")
            }
            other => panic!("expected a stream error, got {other:?}"),
        }
    }

    /// A failed send (receiver dropped) stops the loop cleanly with `Ok(())`
    /// rather than reconnecting forever — the shutdown path.
    #[tokio::test]
    async fn stream_trades_at_stops_cleanly_when_the_receiver_is_dropped() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(stream).await.unwrap();
            ws.send(Message::Text(
                r#"{"e":"trade","p":"1","q":"1","T":1704067200000}"#.to_string().into(),
            ))
            .await
            .ok();
            let _ = ws.next().await;
        });

        let (tx, rx) = test_mpsc::channel(4);
        drop(rx);
        let result = stream_trades_at(&format!("ws://{addr}"), &sym(), tx).await;
        assert!(
            result.is_ok(),
            "a dropped receiver is a clean stop, not an error"
        );
    }

    /// A connection that cannot be established is a named `VenueUnavailable`.
    #[tokio::test]
    async fn stream_trades_at_reports_a_connect_failure() {
        let (tx, _rx) = test_mpsc::channel::<Tick>(1);
        match stream_trades_at("ws://127.0.0.1:1", &sym(), tx).await {
            Err(Error::VenueUnavailable(msg)) => {
                assert!(msg.contains("connect"), "names the connect stage: {msg}")
            }
            other => panic!("expected a connect failure, got {other:?}"),
        }
    }

    // -- pure: parse_book (@depth20 partial-book) ------------------------------

    /// A documented `@depth20@100ms` frame: a full top-20 snapshot with string
    /// prices/sizes, bids best-first (descending), asks best-first (ascending).
    fn depth_frame() -> serde_json::Value {
        serde_json::json!({
            "lastUpdateId": 1_027_024,
            "bids": [
                ["42000.50", "1.2"],
                ["41999.00", "3.5"],
            ],
            "asks": [
                ["42001.00", "0.8"],
                ["42002.50", "2.0"],
            ],
        })
    }

    #[test]
    fn parse_book_maps_a_documented_depth_frame_top_of_book() {
        let snap = parse_book(&depth_frame(), &sym()).expect("a well-formed depth frame parses");
        // Prices/sizes come in as strings and become Decimals.
        assert_eq!(snap.best_bid().unwrap().price, Price(dec!(42000.50)));
        assert_eq!(snap.best_bid().unwrap().size, Quantity(dec!(1.2)));
        assert_eq!(snap.best_ask().unwrap().price, Price(dec!(42001.00)));
        assert_eq!(snap.best_ask().unwrap().size, Quantity(dec!(0.8)));
        // Venue ordering is preserved, best-first on each side.
        assert_eq!(snap.bids[1].price, Price(dec!(41999.00)));
        assert_eq!(snap.asks[1].price, Price(dec!(42002.50)));
        // The caller's symbol is stamped.
        assert_eq!(snap.symbol, sym());
    }

    #[test]
    fn parse_book_keeps_the_venues_best_first_ordering() {
        // Binance delivers bids descending and asks ascending; parse_book keeps it.
        let snap = parse_book(&depth_frame(), &sym()).unwrap();
        assert!(
            snap.bids[0].price.0 > snap.bids[1].price.0,
            "bids descending"
        );
        assert!(
            snap.asks[0].price.0 < snap.asks[1].price.0,
            "asks ascending"
        );
    }

    #[test]
    fn parse_book_unwraps_a_combined_stream_data_envelope() {
        // On a combined stream the payload arrives as {"stream":..,"data":{..}}.
        let wrapped = serde_json::json!({
            "stream": "btcusdt@depth20@100ms",
            "data": depth_frame(),
        });
        let snap = parse_book(&wrapped, &sym()).expect("the inner data object is unwrapped");
        assert_eq!(snap.best_bid().unwrap().price, Price(dec!(42000.50)));
        assert_eq!(snap.best_ask().unwrap().price, Price(dec!(42001.00)));
    }

    #[test]
    fn parse_book_rejects_a_one_sided_or_empty_frame() {
        let no_asks = serde_json::json!({ "bids": [["42000.50", "1.2"]], "asks": [] });
        assert!(parse_book(&no_asks, &sym()).is_none(), "no asks -> None");

        let no_bids = serde_json::json!({ "bids": [], "asks": [["42001.00", "0.8"]] });
        assert!(parse_book(&no_bids, &sym()).is_none(), "no bids -> None");

        let neither = serde_json::json!({ "lastUpdateId": 1 });
        assert!(parse_book(&neither, &sym()).is_none(), "no sides -> None");
    }

    #[test]
    fn parse_book_drops_malformed_and_non_positive_rows() {
        // A row with a bad price, a short row, and a zero-size row are all dropped,
        // emptying the bid side -> None.
        let bad = serde_json::json!({
            "bids": [["oops", "1"], ["42000.50"], ["42000.00", "0"]],
            "asks": [["42001.00", "0.8"]],
        });
        assert!(
            parse_book(&bad, &sym()).is_none(),
            "all bids dropped -> None"
        );

        // A single bad row among good ones is skipped, the rest survive.
        let mixed = serde_json::json!({
            "bids": [["42000.50", "1.2"], ["bad", "9"]],
            "asks": [["42001.00", "0.8"], ["42002.00", "0"]],
        });
        let snap = parse_book(&mixed, &sym()).unwrap();
        assert_eq!(snap.bids.len(), 1, "the malformed bid is skipped");
        assert_eq!(snap.asks.len(), 1, "the zero-size ask is skipped");
        assert_eq!(snap.best_bid().unwrap().price, Price(dec!(42000.50)));
    }

    // -- live socket: stream_book_at ------------------------------------------
    //
    // Binance has no subscribe frame — the depth stream is named in the URL path
    // (`/<symbol>@depth20@100ms`). The same in-process-server pattern as the trade
    // tests exercises the streaming loop: capture the requested path, feed a
    // documented depth frame, and check the two ways the connection ends.

    /// The book loop connects to `<base>/<symbol>@depth20@100ms`, turns one depth
    /// frame into a `MarketData::Book` with the right top of book, and ends `Ok`
    /// on a clean close. A binary frame on the socket is skipped, not parsed.
    #[allow(clippy::result_large_err)]
    #[tokio::test]
    async fn stream_book_at_addresses_the_depth_stream_and_emits_a_book() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (path_tx, path_rx) = tokio::sync::oneshot::channel::<String>();
        let frame = depth_frame().to_string();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut sender = Some(path_tx);
            let capture = |req: &Request, resp: Response| {
                if let Some(s) = sender.take() {
                    let _ = s.send(req.uri().path().to_string());
                }
                Ok(resp)
            };
            let mut ws = accept_hdr_async(stream, capture).await.unwrap();
            ws.send(Message::Binary(vec![9, 9].into())).await.ok();
            ws.send(Message::Text(frame.into())).await.ok();
            ws.close(None).await.ok();
        });

        let (tx, mut rx) = test_mpsc::channel(4);
        let result = stream_book_at(&format!("ws://{addr}"), &sym(), tx).await;

        let path = path_rx.await.unwrap();
        assert_eq!(
            path,
            format!("/{}@depth20@100ms", to_binance_symbol_lower(&sym()))
        );

        let got = rx.recv().await.expect("a book was emitted");
        match got {
            MarketData::Book(snap) => {
                assert_eq!(snap.best_bid().expect("a bid").price, Price(dec!(42000.50)));
                assert_eq!(
                    snap.best_ask().expect("an ask").price,
                    Price(dec!(42001.00))
                );
            }
            other => panic!("expected a Book, got {other:?}"),
        }
        assert!(result.is_ok(), "a clean close ends the loop with Ok(())");
    }

    /// A crossed frame (best bid at/above best ask) is skipped, not emitted:
    /// each `@depth20` frame is a full snapshot, so the next clean tick replaces
    /// it. A crossed frame followed by a valid one emits only the valid book.
    #[tokio::test]
    async fn a_crossed_frame_is_skipped_not_emitted() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        // Bid 42002 sits above ask 42001 — a crossed top.
        let crossed = serde_json::json!({
            "lastUpdateId": 1,
            "bids": [["42002.00", "1.0"]],
            "asks": [["42001.00", "1.0"]],
        })
        .to_string();
        let valid = depth_frame().to_string();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(stream).await.unwrap();
            ws.send(Message::Text(crossed.into())).await.ok();
            ws.send(Message::Text(valid.into())).await.ok();
            ws.close(None).await.ok();
        });

        let (tx, mut rx) = test_mpsc::channel(4);
        let result = stream_book_at(&format!("ws://{addr}"), &sym(), tx).await;

        // The first book received is the VALID one — the crossed frame was skipped.
        let got = rx.recv().await.expect("a book was emitted");
        let MarketData::Book(snap) = got else {
            panic!("expected a Book")
        };
        assert_eq!(snap.best_bid().expect("a bid").price, Price(dec!(42000.50)));
        assert!(!snap.is_crossed(), "only an uncrossed book is emitted");
        assert!(
            rx.recv().await.is_none(),
            "no second book — the cross was dropped"
        );
        assert!(result.is_ok());
    }

    /// A connection reset without a close handshake surfaces as a named
    /// `VenueUnavailable` stream error — the reconnect-worthy path.
    #[tokio::test]
    async fn stream_book_at_reports_a_reset_as_a_stream_error() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let frame = depth_frame().to_string();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(stream).await.unwrap();
            ws.send(Message::Text(frame.into())).await.ok();
            drop(ws); // no close handshake → the client sees a reset
        });

        let (tx, mut rx) = test_mpsc::channel(4);
        let result = stream_book_at(&format!("ws://{addr}"), &sym(), tx).await;
        rx.recv().await.expect("the book before the reset arrives");
        match result {
            Err(Error::VenueUnavailable(msg)) => {
                assert!(msg.contains("stream"), "names the stream stage: {msg}")
            }
            other => panic!("expected a stream error, got {other:?}"),
        }
    }

    /// A failed send (receiver dropped) stops the loop cleanly with `Ok(())`
    /// rather than reconnecting forever — the shutdown path.
    #[tokio::test]
    async fn stream_book_at_stops_cleanly_when_the_receiver_is_dropped() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let frame = depth_frame().to_string();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(stream).await.unwrap();
            for _ in 0..100 {
                if ws.send(Message::Text(frame.clone().into())).await.is_err() {
                    break;
                }
            }
        });

        let (tx, rx) = test_mpsc::channel(1);
        drop(rx);
        let result = stream_book_at(&format!("ws://{addr}"), &sym(), tx).await;
        assert!(
            result.is_ok(),
            "a dropped receiver is a clean stop, not an error"
        );
    }

    /// A connection that cannot be established is a named `VenueUnavailable`.
    #[tokio::test]
    async fn stream_book_at_reports_a_connect_failure() {
        let (tx, _rx) = test_mpsc::channel::<MarketData>(1);
        match stream_book_at("ws://127.0.0.1:1", &sym(), tx).await {
            Err(Error::VenueUnavailable(msg)) => {
                assert!(msg.contains("connect"), "names the connect stage: {msg}")
            }
            other => panic!("expected a connect failure, got {other:?}"),
        }
    }
}
