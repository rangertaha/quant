//! Massive live trade feed — the realtime leg of the three access modes.
//!
//! Unlike the exchange feeds, Massive's socket is *authenticated* and multiplexed
//! and delivers events in JSON **arrays**: connect, `auth` with `MASSIVE_API_KEY`,
//! `subscribe` to one crypto-trades channel (`XT.<ticker>`), then each frame is
//! an array of events to walk. Ticks flow out over an `mpsc`, bars built later by
//! the shared `data::aggregate` — the same discipline as every other feed.

use chrono::DateTime;
use futures_util::{SinkExt, StreamExt};
use rust_decimal::Decimal;
use serde_json::json;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

use super::massive::to_massive_ticker;
use crate::core::event::Tick;
use crate::core::{Error, Price, Quantity, Result, Symbol};

const WS_URL: &str = "wss://socket.polygon.io/crypto";

/// Stream one pair's trades over `tx`. Needs `MASSIVE_API_KEY`: a *missing* key
/// fails fast and named here, and a *present-but-rejected* key (expired,
/// revoked, mistyped) surfaces as a named `VENUE.AUTH_FAILED` from the read loop
/// when the venue replies `status: auth_failed` — either way named, never a
/// silent no-data connection.
pub async fn stream_trades(symbol: &Symbol, tx: mpsc::Sender<Tick>) -> Result<()> {
    let key = std::env::var("MASSIVE_API_KEY").map_err(|_| {
        Error::Other(anyhow::anyhow!(
            "VENUE.AUTH_FAILED: set MASSIVE_API_KEY — the Massive feed is authenticated"
        ))
    })?;

    stream_trades_at(WS_URL, &key, symbol, tx).await
}

/// [`stream_trades`] against an explicit URL and key — the seam a test points at
/// an in-process server, without touching the process environment. The public
/// entry reads `MASSIVE_API_KEY` and passes the hardcoded [`WS_URL`].
async fn stream_trades_at(
    url: &str,
    key: &str,
    symbol: &Symbol,
    tx: mpsc::Sender<Tick>,
) -> Result<()> {
    let (mut ws, _) = tokio_tungstenite::connect_async(url)
        .await
        .map_err(|e| Error::VenueUnavailable(format!("websocket connect: {e}")))?;

    let auth = json!({ "action": "auth", "params": key });
    ws.send(Message::Text(auth.to_string().into()))
        .await
        .map_err(|e| Error::VenueUnavailable(format!("auth: {e}")))?;

    let sub =
        json!({ "action": "subscribe", "params": format!("XT.{}", to_massive_ticker(symbol)) });
    ws.send(Message::Text(sub.to_string().into()))
        .await
        .map_err(|e| Error::VenueUnavailable(format!("subscribe: {e}")))?;

    while let Some(msg) = ws.next().await {
        let msg = msg.map_err(|e| Error::VenueUnavailable(format!("stream: {e}")))?;
        let Message::Text(text) = msg else { continue };

        // Every data frame is an array of events; status frames are too.
        let Ok(events) = serde_json::from_str::<Vec<serde_json::Value>>(&text) else {
            continue;
        };
        for ev in &events {
            // A rejected/timed-out auth is a NAMED error, not a silent
            // reconnect. The venue answers a bad/expired/revoked key with a
            // `status: auth_failed` event and then closes cleanly — which
            // would otherwise surface as `Ok(())` and reconnect forever with
            // no log line, the exact "silent no-data connection" the module
            // doc says can't happen. Auth is unfixable at runtime, so we
            // surface it named and let the resilient loop log each retry.
            if let Some(err) = auth_failure(ev) {
                return Err(err);
            }
            if let Some(tick) = parse_xt(ev, symbol) {
                if tx.send(tick).await.is_err() {
                    return Ok(()); // consumer gone
                }
            }
        }
    }
    Ok(())
}

/// A `status` event reporting a failed or timed-out authentication, as a named
/// [`Error`]; `None` for any other event (data, `auth_success`, `connected`).
fn auth_failure(v: &serde_json::Value) -> Option<Error> {
    if v.get("ev")?.as_str()? != "status" {
        return None;
    }
    let status = v.get("status")?.as_str()?;
    if status == "auth_failed" || status == "auth_timeout" {
        let msg = v.get("message").and_then(|m| m.as_str()).unwrap_or(status);
        return Some(Error::Other(anyhow::anyhow!(
            "VENUE.AUTH_FAILED: Massive rejected MASSIVE_API_KEY ({status}): {msg}"
        )));
    }
    None
}

/// Parse a crypto-trade (`XT`) event: `p` price and `s` size are numbers, `t` is
/// epoch **millis**. Non-`XT` events (status, aggregates) return `None`.
fn parse_xt(v: &serde_json::Value, symbol: &Symbol) -> Option<Tick> {
    if v.get("ev")?.as_str()? != "XT" {
        return None;
    }
    let ts = DateTime::from_timestamp_millis(v.get("t")?.as_i64()?)?;
    let price = Decimal::try_from(v.get("p")?.as_f64()?).ok()?;
    let size = Decimal::try_from(v.get("s")?.as_f64()?).ok()?;
    // A non-positive price (or negative size) is malformed feed data. This stream
    // is wired — trades aggregate into OHLCV bars strategies act on — so a
    // 0/negative price must not become a bar's open/close. Mirrors the Coinbase
    // adapter's parse_match guard.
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
    fn an_xt_event_becomes_a_tick() {
        let v: serde_json::Value = serde_json::from_str(
            r#"{"ev":"XT","pair":"BTC-USD","p":42000.5,"s":0.01,"t":1704067200000,"x":1}"#,
        )
        .unwrap();
        let tick = parse_xt(&v, &sym()).unwrap();
        assert_eq!(tick.price, Price(dec!(42000.5)));
        assert_eq!(tick.size, Quantity(dec!(0.01)));
        assert_eq!(tick.ts.timestamp(), 1_704_067_200);
    }

    #[test]
    fn a_nonpositive_price_or_negative_size_xt_is_dropped() {
        // A malformed trade must not become a bar's OHLC. A zero-size but
        // positively-priced print is still kept (degenerate, not invalid).
        for bad in [
            r#"{"ev":"XT","p":0,"s":1,"t":1704067200000}"#,
            r#"{"ev":"XT","p":-5,"s":1,"t":1704067200000}"#,
            r#"{"ev":"XT","p":100,"s":-1,"t":1704067200000}"#,
        ] {
            let v: serde_json::Value = serde_json::from_str(bad).unwrap();
            assert!(parse_xt(&v, &sym()).is_none(), "should drop: {bad}");
        }
        let ok: serde_json::Value =
            serde_json::from_str(r#"{"ev":"XT","p":100,"s":0,"t":1704067200000}"#).unwrap();
        assert_eq!(parse_xt(&ok, &sym()).unwrap().price, Price(dec!(100)));
    }

    #[test]
    fn status_and_aggregate_events_are_ignored() {
        for text in [
            r#"{"ev":"status","status":"auth_success","message":"authenticated"}"#,
            r#"{"ev":"XA","pair":"BTC-USD","c":42000}"#, // aggregate, not a trade
            r#"{"ev":"XT","p":"nan","s":1,"t":1704067200000}"#, // p not a number
            r#"{"ev":"XT","p":1,"s":1,"t":"nope"}"#,     // bad time
        ] {
            let v: serde_json::Value = serde_json::from_str(text).unwrap();
            assert!(parse_xt(&v, &sym()).is_none(), "ignore: {text}");
        }
    }

    #[test]
    fn an_xt_missing_the_ev_field_is_ignored() {
        let v: serde_json::Value =
            serde_json::from_str(r#"{"pair":"BTC-USD","p":1,"s":1,"t":1704067200000}"#).unwrap();
        assert!(parse_xt(&v, &sym()).is_none());
    }

    #[test]
    fn an_xt_missing_price_or_size_or_time_is_ignored() {
        for text in [
            r#"{"ev":"XT","s":1,"t":1704067200000}"#, // no price
            r#"{"ev":"XT","p":1,"t":1704067200000}"#, // no size
            r#"{"ev":"XT","p":1,"s":1}"#,             // no time
        ] {
            let v: serde_json::Value = serde_json::from_str(text).unwrap();
            assert!(parse_xt(&v, &sym()).is_none(), "ignore: {text}");
        }
    }

    #[test]
    fn an_xt_with_a_size_that_is_not_a_number_is_ignored() {
        // s is documented as a JSON number; a string fails as_f64().
        let v: serde_json::Value =
            serde_json::from_str(r#"{"ev":"XT","p":1,"s":"0.01","t":1704067200000}"#).unwrap();
        assert!(parse_xt(&v, &sym()).is_none());
    }

    #[test]
    fn an_xt_with_integer_valued_price_and_size_parses() {
        // p and s arrive as JSON numbers; integers are valid numbers too.
        let v: serde_json::Value = serde_json::from_str(
            r#"{"ev":"XT","pair":"BTC-USD","p":42000,"s":2,"t":1704067200000}"#,
        )
        .unwrap();
        let tick = parse_xt(&v, &sym()).unwrap();
        assert_eq!(tick.price, Price(dec!(42000)));
        assert_eq!(tick.size, Quantity(dec!(2)));
    }

    #[test]
    fn an_xt_stamps_the_requested_symbol_and_millis_time() {
        // pair in the frame is ignored; the caller's Symbol is stamped, and `t`
        // is read as epoch millis.
        let v: serde_json::Value =
            serde_json::from_str(r#"{"ev":"XT","pair":"ETH-USD","p":1,"s":1,"t":1704067200500}"#)
                .unwrap();
        let tick = parse_xt(&v, &sym()).unwrap();
        assert_eq!(tick.symbol, sym());
        assert_eq!(tick.ts.timestamp_millis(), 1_704_067_200_500);
    }

    // -- live socket: stream_trades_at ----------------------------------------
    //
    // A throwaway in-process server exercises the streaming loop the pure
    // `parse_xt` tests cannot reach: the auth + subscribe handshake, walking each
    // array frame for `XT` events into `tx`, and the two ways a connection ends —
    // receiver-gone (clean stop) vs stream-closed (reconnect-worthy Err).
    use tokio::net::TcpListener;
    use tokio::sync::mpsc as test_mpsc;
    use tokio_tungstenite::accept_async;

    /// The loop sends `auth` with the key then `subscribe` to `XT.<ticker>`,
    /// walks an array frame (a status event is skipped, an `XT` event becomes a
    /// tick on `tx`), and ends with `Ok(())` on a clean close.
    #[tokio::test]
    async fn stream_trades_at_auths_subscribes_and_delivers_a_tick() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (frames_tx, frames_rx) = tokio::sync::oneshot::channel::<(String, String)>();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(stream).await.unwrap();
            let auth = match ws.next().await {
                Some(Ok(Message::Text(t))) => t.to_string(),
                other => panic!("expected auth text frame, got {other:?}"),
            };
            let sub = match ws.next().await {
                Some(Ok(Message::Text(t))) => t.to_string(),
                other => panic!("expected subscribe text frame, got {other:?}"),
            };
            let _ = frames_tx.send((auth, sub));
            // One array frame carrying a status event (ignored) and a trade.
            ws.send(Message::Text(
                r#"[{"ev":"status","status":"auth_success"},
                    {"ev":"XT","pair":"X:BTCUSD","p":42000.5,"s":0.01,"t":1704067200000,"x":1}]"#
                    .to_string()
                    .into(),
            ))
            .await
            .ok();
            ws.close(None).await.ok();
        });

        let (tx, mut rx) = test_mpsc::channel(4);
        let result = stream_trades_at(&format!("ws://{addr}"), "test-key", &sym(), tx).await;

        let (auth, sub) = frames_rx.await.unwrap();
        let auth: serde_json::Value = serde_json::from_str(&auth).unwrap();
        assert_eq!(auth["action"], "auth");
        assert_eq!(auth["params"], "test-key");
        let sub: serde_json::Value = serde_json::from_str(&sub).unwrap();
        assert_eq!(sub["action"], "subscribe");
        assert_eq!(sub["params"], format!("XT.{}", to_massive_ticker(&sym())));

        let tick = rx.recv().await.expect("one tick made it through");
        assert_eq!(tick.price, Price(dec!(42000.5)));
        assert_eq!(tick.size, Quantity(dec!(0.01)));
        assert!(result.is_ok(), "a clean close ends the loop with Ok(())");
    }

    #[test]
    fn auth_failed_and_timeout_status_events_are_named_errors() {
        for status in ["auth_failed", "auth_timeout"] {
            let v: serde_json::Value = serde_json::from_str(&format!(
                r#"{{"ev":"status","status":"{status}","message":"bad key"}}"#
            ))
            .unwrap();
            let err = auth_failure(&v).expect("a failed auth is an error");
            assert!(
                err.to_string().contains("VENUE.AUTH_FAILED"),
                "named: {err}"
            );
        }
    }

    #[test]
    fn a_successful_or_non_status_event_is_not_an_auth_error() {
        for text in [
            r#"{"ev":"status","status":"auth_success"}"#,
            r#"{"ev":"status","status":"connected"}"#,
            r#"{"ev":"XT","p":1,"s":1,"t":1704067200000}"#,
        ] {
            let v: serde_json::Value = serde_json::from_str(text).unwrap();
            assert!(auth_failure(&v).is_none(), "not an auth error: {text}");
        }
    }

    /// A rejected key (venue sends `status: auth_failed`, then closes) surfaces
    /// as a named error rather than an `Ok(())` that reconnects in silence.
    #[tokio::test]
    async fn stream_trades_at_surfaces_a_rejected_key_as_a_named_error() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(stream).await.unwrap();
            let _ = ws.next().await; // auth
            let _ = ws.next().await; // subscribe
            ws.send(Message::Text(
                r#"[{"ev":"status","status":"auth_failed","message":"invalid key"}]"#
                    .to_string()
                    .into(),
            ))
            .await
            .ok();
            ws.close(None).await.ok();
        });

        let (tx, _rx) = test_mpsc::channel(4);
        let result = stream_trades_at(&format!("ws://{addr}"), "bad-key", &sym(), tx).await;
        match result {
            Err(Error::Other(e)) => {
                assert!(e.to_string().contains("VENUE.AUTH_FAILED"), "named: {e}")
            }
            other => panic!("expected a named auth error, got {other:?}"),
        }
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
            let _ = ws.next().await; // auth
            let _ = ws.next().await; // subscribe
            ws.send(Message::Text(
                r#"[{"ev":"XT","p":1,"s":1,"t":1704067200000}]"#.to_string().into(),
            ))
            .await
            .ok();
            drop(ws); // no close handshake → the client sees a reset
        });

        let (tx, mut rx) = test_mpsc::channel(4);
        let result = stream_trades_at(&format!("ws://{addr}"), "k", &sym(), tx).await;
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
            let _ = ws.next().await; // auth
            let _ = ws.next().await; // subscribe
            ws.send(Message::Text(
                r#"[{"ev":"XT","p":1,"s":1,"t":1704067200000}]"#.to_string().into(),
            ))
            .await
            .ok();
            let _ = ws.next().await;
        });

        let (tx, rx) = test_mpsc::channel(4);
        drop(rx);
        let result = stream_trades_at(&format!("ws://{addr}"), "k", &sym(), tx).await;
        assert!(
            result.is_ok(),
            "a dropped receiver is a clean stop, not an error"
        );
    }

    /// A non-array frame (and a binary frame) on the socket is skipped rather
    /// than crashing the loop; the loop keeps draining and still ends on close.
    #[tokio::test]
    async fn stream_trades_at_skips_non_array_and_binary_frames() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(stream).await.unwrap();
            let _ = ws.next().await; // auth
            let _ = ws.next().await; // subscribe
            ws.send(Message::Binary(vec![1, 2].into())).await.ok();
            // Polygon sometimes sends a bare object on connect, not an array.
            ws.send(Message::Text(
                r#"{"status":"connected"}"#.to_string().into(),
            ))
            .await
            .ok();
            ws.close(None).await.ok();
        });

        let (tx, mut rx) = test_mpsc::channel(4);
        let result = stream_trades_at(&format!("ws://{addr}"), "k", &sym(), tx).await;
        assert!(rx.try_recv().is_err(), "no tick from control frames");
        assert!(result.is_ok(), "a clean close ends the loop with Ok(())");
    }

    /// A connection that cannot be established is a named `VenueUnavailable`.
    #[tokio::test]
    async fn stream_trades_at_reports_a_connect_failure() {
        let (tx, _rx) = test_mpsc::channel::<Tick>(1);
        match stream_trades_at("ws://127.0.0.1:1", "k", &sym(), tx).await {
            Err(Error::VenueUnavailable(msg)) => {
                assert!(msg.contains("connect"), "names the connect stage: {msg}")
            }
            other => panic!("expected a connect failure, got {other:?}"),
        }
    }
}
