//! Coinbase live trade feed.
//!
//! Ticks only. Bars are built by `data::aggregate`, a pure function shared by
//! every mode — so the bar-construction logic is exercised by backtests too,
//! rather than running only in paper and live where no test would reach it.

use chrono::{DateTime, Utc};
use futures_util::{SinkExt, StreamExt};
use rust_decimal::Decimal;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

use crate::core::event::Tick;
use crate::core::{Error, Price, Quantity, Quote, Result, Symbol};

const WS_URL: &str = "wss://ws-feed.exchange.coinbase.com";

/// Subscribe to the trade feed, forwarding ticks over a channel.
///
/// Market data enters over an `mpsc`, not a `broadcast`: broadcast drops
/// messages for slow receivers, and drop-on-lag is scheduler-dependent —
/// nondeterminism upstream of a core whose whole value is determinism.
pub async fn stream_trades(symbol: &Symbol, tx: mpsc::Sender<Tick>) -> Result<()> {
    stream_trades_at(WS_URL, symbol, tx).await
}

/// [`stream_trades`] against an explicit URL — the seam a test points at an
/// in-process server. The public entry passes the hardcoded [`WS_URL`].
async fn stream_trades_at(url: &str, symbol: &Symbol, tx: mpsc::Sender<Tick>) -> Result<()> {
    let (mut ws, _) = tokio_tungstenite::connect_async(url)
        .await
        .map_err(|e| Error::VenueUnavailable(format!("websocket connect: {e}")))?;

    let subscribe = serde_json::json!({
        "type": "subscribe",
        "product_ids": [symbol.as_str()],
        "channels": ["matches"],
    });
    ws.send(Message::Text(subscribe.to_string().into()))
        .await
        .map_err(|e| Error::VenueUnavailable(format!("subscribe: {e}")))?;

    while let Some(msg) = ws.next().await {
        let msg = msg.map_err(|e| Error::VenueUnavailable(format!("stream: {e}")))?;
        let Message::Text(text) = msg else { continue };

        let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
            continue;
        };
        if let Some(tick) = parse_match(&v, symbol) {
            // A closed receiver means the consumer is done; stop cleanly.
            if tx.send(tick).await.is_err() {
                break;
            }
        }
    }
    Ok(())
}

/// Subscribe to the L1 quote feed (the `ticker` channel), forwarding best
/// bid/ask into `tx`. Same `mpsc`/determinism rationale as [`stream_trades`].
pub async fn stream_quotes(symbol: &Symbol, tx: mpsc::Sender<Quote>) -> Result<()> {
    stream_quotes_at(WS_URL, symbol, tx).await
}

/// [`stream_quotes`] against an explicit URL — the seam a test points at an
/// in-process server. The public entry passes the hardcoded [`WS_URL`].
async fn stream_quotes_at(url: &str, symbol: &Symbol, tx: mpsc::Sender<Quote>) -> Result<()> {
    let (mut ws, _) = tokio_tungstenite::connect_async(url)
        .await
        .map_err(|e| Error::VenueUnavailable(format!("websocket connect: {e}")))?;

    let subscribe = serde_json::json!({
        "type": "subscribe",
        "product_ids": [symbol.as_str()],
        "channels": ["ticker"],
    });
    ws.send(Message::Text(subscribe.to_string().into()))
        .await
        .map_err(|e| Error::VenueUnavailable(format!("subscribe: {e}")))?;

    while let Some(msg) = ws.next().await {
        let msg = msg.map_err(|e| Error::VenueUnavailable(format!("stream: {e}")))?;
        let Message::Text(text) = msg else { continue };

        let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
            continue;
        };
        if let Some(quote) = parse_ticker(&v, symbol) {
            if tx.send(quote).await.is_err() {
                break;
            }
        }
    }
    Ok(())
}

/// Parse a `ticker` message into an L1 [`Quote`]. A ticker without both sides
/// priced (e.g. the initial snapshot before a book forms) is dropped.
fn parse_ticker(v: &serde_json::Value, symbol: &Symbol) -> Option<Quote> {
    if v.get("type")?.as_str()? != "ticker" {
        return None;
    }
    let ts: DateTime<Utc> = v.get("time")?.as_str()?.parse().ok()?;
    let bid: Decimal = v.get("best_bid")?.as_str()?.parse().ok()?;
    let ask: Decimal = v.get("best_ask")?.as_str()?.parse().ok()?;
    // Drop a non-positive or CROSSED (best_bid > best_ask) ticker. This is the
    // one WIRED quote path — it feeds the `/quote` cache and server-side alert
    // evaluation — so a crossed/locked print would otherwise put a `mid()`
    // outside the spread in front of the operator (the L2 book paths already
    // guard this; the L1 ticker did not).
    if bid <= Decimal::ZERO || ask <= Decimal::ZERO || bid > ask {
        return None;
    }
    // Sizes are present on the exchange feed; default to zero if a variant omits
    // them rather than dropping an otherwise-valid quote.
    let bid_size: Decimal = v
        .get("best_bid_size")
        .and_then(|x| x.as_str())
        .and_then(|s| s.parse().ok())
        .unwrap_or(Decimal::ZERO);
    let ask_size: Decimal = v
        .get("best_ask_size")
        .and_then(|x| x.as_str())
        .and_then(|s| s.parse().ok())
        .unwrap_or(Decimal::ZERO);

    Some(Quote {
        ts,
        symbol: symbol.clone(),
        bid: Price(bid),
        bid_size: Quantity(bid_size),
        ask: Price(ask),
        ask_size: Quantity(ask_size),
    })
}

/// Parse a `match`/`last_match` message into a tick.
fn parse_match(v: &serde_json::Value, symbol: &Symbol) -> Option<Tick> {
    let kind = v.get("type")?.as_str()?;
    if kind != "match" && kind != "last_match" {
        return None;
    }
    let ts: DateTime<Utc> = v.get("time")?.as_str()?.parse().ok()?;
    let price: Decimal = v.get("price")?.as_str()?.parse().ok()?;
    let size: Decimal = v.get("size")?.as_str()?.parse().ok()?;

    // A trade print at a non-positive price (or a negative size) is malformed feed
    // data — the exchange never sends it, but this stream is wired (trades
    // aggregate into OHLCV bars that strategies act on), so a 0/negative price
    // must not become a bar's open/close. Same defensive stance as the L1 ticker.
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

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    fn sym() -> Symbol {
        Symbol::new("BTC-USD").unwrap()
    }

    #[test]
    fn a_match_message_becomes_a_tick() {
        let v: serde_json::Value = serde_json::from_str(
            r#"{"type":"match","trade_id":1,"price":"42000.50","size":"0.01",
                "time":"2024-01-01T14:00:00.123456Z","product_id":"BTC-USD"}"#,
        )
        .unwrap();
        let tick = parse_match(&v, &sym()).unwrap();
        assert_eq!(tick.price, Price(dec!(42000.50)));
        assert_eq!(tick.size, Quantity(dec!(0.01)));
        assert_eq!(tick.ts.timestamp(), 1_704_117_600);
    }

    #[test]
    fn subscription_acks_and_heartbeats_are_ignored() {
        for text in [
            r#"{"type":"subscriptions","channels":[]}"#,
            r#"{"type":"heartbeat","sequence":1}"#,
            r#"{"type":"ticker","price":"42000"}"#,
        ] {
            let v: serde_json::Value = serde_json::from_str(text).unwrap();
            assert!(parse_match(&v, &sym()).is_none(), "should ignore: {text}");
        }
    }

    #[test]
    fn malformed_messages_are_dropped_not_panicked_on() {
        for text in [
            r#"{"type":"match"}"#,
            r#"{"type":"match","price":"abc","size":"1","time":"2024-01-01T00:00:00Z"}"#,
            r#"{"type":"match","price":"1","size":"1","time":"not-a-time"}"#,
        ] {
            let v: serde_json::Value = serde_json::from_str(text).unwrap();
            assert!(parse_match(&v, &sym()).is_none());
        }
    }

    #[test]
    fn a_nonpositive_price_or_negative_size_match_is_dropped() {
        // Malformed trade prints must not become a bar's OHLC. A locked-in valid
        // print (positive price, zero size) is still accepted — only price<=0 and
        // negative size are dropped.
        for bad in [
            r#"{"type":"match","price":"0","size":"1","time":"2024-01-01T00:00:00Z"}"#,
            r#"{"type":"match","price":"-5","size":"1","time":"2024-01-01T00:00:00Z"}"#,
            r#"{"type":"match","price":"100","size":"-1","time":"2024-01-01T00:00:00Z"}"#,
        ] {
            let v: serde_json::Value = serde_json::from_str(bad).unwrap();
            assert!(parse_match(&v, &sym()).is_none(), "should drop: {bad}");
        }
        // A zero-size (but positively-priced) print is kept — degenerate, not invalid.
        let ok: serde_json::Value = serde_json::from_str(
            r#"{"type":"match","price":"100","size":"0","time":"2024-01-01T00:00:00Z"}"#,
        )
        .unwrap();
        assert_eq!(parse_match(&ok, &sym()).unwrap().price, Price(dec!(100)));
    }

    #[test]
    fn last_match_is_accepted_too() {
        let v: serde_json::Value = serde_json::from_str(
            r#"{"type":"last_match","price":"1","size":"1","time":"2024-01-01T00:00:00Z"}"#,
        )
        .unwrap();
        assert!(parse_match(&v, &sym()).is_some());
    }

    #[test]
    fn a_ticker_message_becomes_an_l1_quote() {
        let v: serde_json::Value = serde_json::from_str(
            r#"{"type":"ticker","product_id":"BTC-USD","price":"42000.5",
                "best_bid":"42000.10","best_bid_size":"1.25",
                "best_ask":"42000.90","best_ask_size":"0.80",
                "time":"2024-01-01T14:00:00.123456Z"}"#,
        )
        .unwrap();
        let q = parse_ticker(&v, &sym()).unwrap();
        assert_eq!(q.bid, Price(dec!(42000.10)));
        assert_eq!(q.bid_size, Quantity(dec!(1.25)));
        assert_eq!(q.ask, Price(dec!(42000.90)));
        assert_eq!(q.ask_size, Quantity(dec!(0.80)));
        assert_eq!(q.mid(), Price(dec!(42000.50)));
        assert_eq!(q.ts.timestamp(), 1_704_117_600);
    }

    #[test]
    fn a_match_is_not_a_quote_and_vice_versa() {
        let ticker: serde_json::Value = serde_json::from_str(
            r#"{"type":"ticker","best_bid":"1","best_ask":"2","time":"2024-01-01T00:00:00Z"}"#,
        )
        .unwrap();
        assert!(parse_match(&ticker, &sym()).is_none());
        let m: serde_json::Value = serde_json::from_str(
            r#"{"type":"match","price":"1","size":"1","time":"2024-01-01T00:00:00Z"}"#,
        )
        .unwrap();
        assert!(parse_ticker(&m, &sym()).is_none());
    }

    #[test]
    fn a_ticker_missing_a_side_is_dropped() {
        let v: serde_json::Value = serde_json::from_str(
            r#"{"type":"ticker","best_bid":"1","time":"2024-01-01T00:00:00Z"}"#,
        )
        .unwrap();
        assert!(parse_ticker(&v, &sym()).is_none(), "no ask -> no quote");
    }

    #[test]
    fn a_crossed_or_nonpositive_ticker_is_dropped() {
        let tick = |bid: &str, ask: &str| -> serde_json::Value {
            serde_json::from_str(&format!(
                r#"{{"type":"ticker","best_bid":"{bid}","best_ask":"{ask}","time":"2024-01-01T00:00:00Z"}}"#
            ))
            .unwrap()
        };
        // best_bid > best_ask is a crossed book → a mid outside the spread.
        assert!(
            parse_ticker(&tick("100.5", "100.0"), &sym()).is_none(),
            "crossed dropped"
        );
        // Non-positive prices are invalid.
        assert!(
            parse_ticker(&tick("0", "100"), &sym()).is_none(),
            "zero bid dropped"
        );
        assert!(
            parse_ticker(&tick("100", "0"), &sym()).is_none(),
            "zero ask dropped"
        );
        // A locked book (bid == ask) is valid — mid is that price.
        assert!(
            parse_ticker(&tick("100", "100"), &sym()).is_some(),
            "locked kept"
        );
    }

    #[test]
    fn a_ticker_without_sizes_defaults_them_to_zero() {
        // The `ticker` channel always carries sizes, but a variant/snapshot that
        // omits them must still yield a valid quote with zero size, not a drop.
        let v: serde_json::Value = serde_json::from_str(
            r#"{"type":"ticker","best_bid":"100.5","best_ask":"101.5",
                "time":"2024-01-01T00:00:00Z"}"#,
        )
        .unwrap();
        let q = parse_ticker(&v, &sym()).unwrap();
        assert_eq!(q.bid, Price(dec!(100.5)));
        assert_eq!(q.ask, Price(dec!(101.5)));
        assert_eq!(q.bid_size, Quantity(Decimal::ZERO));
        assert_eq!(q.ask_size, Quantity(Decimal::ZERO));
    }

    #[test]
    fn a_ticker_with_unparseable_sizes_falls_back_to_zero() {
        // A garbage size field must not sink an otherwise-priced quote.
        let v: serde_json::Value = serde_json::from_str(
            r#"{"type":"ticker","best_bid":"1","best_ask":"2",
                "best_bid_size":"oops","best_ask_size":"",
                "time":"2024-01-01T00:00:00Z"}"#,
        )
        .unwrap();
        let q = parse_ticker(&v, &sym()).unwrap();
        assert_eq!(q.bid_size, Quantity(Decimal::ZERO));
        assert_eq!(q.ask_size, Quantity(Decimal::ZERO));
    }

    #[test]
    fn a_ticker_with_a_bad_price_or_time_is_dropped() {
        for text in [
            // unparseable bid
            r#"{"type":"ticker","best_bid":"nan","best_ask":"2","time":"2024-01-01T00:00:00Z"}"#,
            // unparseable ask
            r#"{"type":"ticker","best_bid":"1","best_ask":"x","time":"2024-01-01T00:00:00Z"}"#,
            // unparseable time
            r#"{"type":"ticker","best_bid":"1","best_ask":"2","time":"tomorrow"}"#,
            // missing time entirely
            r#"{"type":"ticker","best_bid":"1","best_ask":"2"}"#,
            // prices as numbers, not the documented strings -> as_str() fails
            r#"{"type":"ticker","best_bid":1,"best_ask":2,"time":"2024-01-01T00:00:00Z"}"#,
        ] {
            let v: serde_json::Value = serde_json::from_str(text).unwrap();
            assert!(parse_ticker(&v, &sym()).is_none(), "should drop: {text}");
        }
    }

    #[test]
    fn a_ticker_without_a_type_is_dropped() {
        let v: serde_json::Value = serde_json::from_str(
            r#"{"best_bid":"1","best_ask":"2","time":"2024-01-01T00:00:00Z"}"#,
        )
        .unwrap();
        assert!(parse_ticker(&v, &sym()).is_none());
    }

    #[test]
    fn a_match_without_a_type_is_dropped() {
        let v: serde_json::Value =
            serde_json::from_str(r#"{"price":"1","size":"1","time":"2024-01-01T00:00:00Z"}"#)
                .unwrap();
        assert!(parse_match(&v, &sym()).is_none());
    }

    #[test]
    fn a_match_with_numeric_price_is_dropped() {
        // Coinbase sends price/size as strings; a numeric JSON value fails as_str.
        let v: serde_json::Value = serde_json::from_str(
            r#"{"type":"match","price":42000,"size":1,"time":"2024-01-01T00:00:00Z"}"#,
        )
        .unwrap();
        assert!(parse_match(&v, &sym()).is_none());
    }

    #[test]
    fn a_match_stamps_the_requested_symbol_not_the_frames() {
        // The parser stamps the caller's symbol; product_id in the frame is ignored.
        let v: serde_json::Value = serde_json::from_str(
            r#"{"type":"match","price":"1","size":"1","time":"2024-01-01T00:00:00Z",
                "product_id":"ETH-USD"}"#,
        )
        .unwrap();
        let tick = parse_match(&v, &sym()).unwrap();
        assert_eq!(tick.symbol, sym());
    }

    // -- live socket: stream_trades_at / stream_quotes_at ---------------------
    //
    // A throwaway in-process websocket server exercises the streaming loops the
    // pure parser tests cannot reach: connecting, sending the documented
    // subscribe frame, draining frames into `tx`, and the two ways a connection
    // ends — receiver-gone (clean stop) vs stream-closed (reconnect-worthy Err).
    use tokio::net::TcpListener;
    use tokio::sync::mpsc as test_mpsc;
    use tokio_tungstenite::accept_async;

    /// The trade loop: the subscribe frame names the `matches` channel and the
    /// product, a `match` frame becomes a tick on `tx`, and a clean server close
    /// ends the loop with `Ok(())`.
    #[tokio::test]
    async fn stream_trades_at_subscribes_and_delivers_a_tick() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (got_tx, got_rx) = tokio::sync::oneshot::channel::<String>();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(stream).await.unwrap();
            if let Some(Ok(Message::Text(t))) = ws.next().await {
                let _ = got_tx.send(t.to_string());
            }
            // A binary frame is not a trade — it must be skipped, not parsed.
            ws.send(Message::Binary(vec![1, 2, 3].into())).await.ok();
            ws.send(Message::Text(
                r#"{"type":"match","price":"42000.50","size":"0.01",
                        "time":"2024-01-01T14:00:00Z","product_id":"BTC-USD"}"#
                    .to_string()
                    .into(),
            ))
            .await
            .ok();
            ws.close(None).await.ok();
        });

        let (tx, mut rx) = test_mpsc::channel(4);
        let result = stream_trades_at(&format!("ws://{addr}"), &sym(), tx).await;

        let frame: serde_json::Value = serde_json::from_str(&got_rx.await.unwrap()).unwrap();
        assert_eq!(frame["type"], "subscribe");
        assert_eq!(frame["product_ids"][0], "BTC-USD");
        assert_eq!(frame["channels"][0], "matches");

        let tick = rx.recv().await.expect("one tick made it through");
        assert_eq!(tick.price, Price(dec!(42000.50)));
        assert_eq!(tick.size, Quantity(dec!(0.01)));
        assert!(result.is_ok(), "a clean close ends the loop with Ok(())");
    }

    /// A connection reset without a close handshake surfaces as a named
    /// `VenueUnavailable` stream error — the reconnect-worthy path the caller
    /// retries on.
    #[tokio::test]
    async fn stream_trades_at_reports_a_reset_as_a_stream_error() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(stream).await.unwrap();
            let _ = ws.next().await; // subscribe
            ws.send(Message::Text(
                r#"{"type":"match","price":"1","size":"1","time":"2024-01-01T00:00:00Z"}"#
                    .to_string()
                    .into(),
            ))
            .await
            .ok();
            // Drop the socket without a close handshake → the client sees a reset.
            drop(ws);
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

    /// The quote loop: the subscribe frame names the `ticker` channel and a
    /// `ticker` frame becomes an L1 quote on `tx`. A subscription-ack frame on
    /// the same socket is ignored rather than parsed into a bogus quote.
    #[tokio::test]
    async fn stream_quotes_at_subscribes_and_delivers_a_quote() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (got_tx, got_rx) = tokio::sync::oneshot::channel::<String>();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(stream).await.unwrap();
            if let Some(Ok(Message::Text(t))) = ws.next().await {
                let _ = got_tx.send(t.to_string());
            }
            // A subscription ack is control chatter — dropped, not turned into a quote.
            ws.send(Message::Text(
                r#"{"type":"subscriptions","channels":[]}"#.to_string().into(),
            ))
            .await
            .ok();
            ws.send(Message::Text(
                r#"{"type":"ticker","product_id":"BTC-USD",
                        "best_bid":"42000.10","best_bid_size":"1.25",
                        "best_ask":"42000.90","best_ask_size":"0.80",
                        "time":"2024-01-01T14:00:00Z"}"#
                    .to_string()
                    .into(),
            ))
            .await
            .ok();
            ws.close(None).await.ok();
        });

        let (tx, mut rx) = test_mpsc::channel(4);
        let _ = stream_quotes_at(&format!("ws://{addr}"), &sym(), tx).await;

        let frame: serde_json::Value = serde_json::from_str(&got_rx.await.unwrap()).unwrap();
        assert_eq!(frame["type"], "subscribe");
        assert_eq!(frame["channels"][0], "ticker");

        let q = rx.recv().await.expect("one quote made it through");
        assert_eq!(q.bid, Price(dec!(42000.10)));
        assert_eq!(q.ask, Price(dec!(42000.90)));
        assert_eq!(q.mid(), Price(dec!(42000.50)));
    }

    /// A failed send (receiver dropped) stops the trade loop cleanly with
    /// `Ok(())` rather than reconnecting forever — the shutdown path.
    #[tokio::test]
    async fn stream_trades_at_stops_cleanly_when_the_receiver_is_dropped() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(stream).await.unwrap();
            let _ = ws.next().await; // subscribe frame
            ws.send(Message::Text(
                r#"{"type":"match","price":"1","size":"1","time":"2024-01-01T00:00:00Z"}"#
                    .to_string()
                    .into(),
            ))
            .await
            .ok();
            // Keep the socket open; the client should stop on its own.
            let _ = ws.next().await;
        });

        let (tx, rx) = test_mpsc::channel(4);
        drop(rx); // receiver gone before the tick arrives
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
}
