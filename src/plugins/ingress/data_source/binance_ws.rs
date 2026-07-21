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
use crate::core::{Error, Price, Quantity, Result, Symbol};

// The public market-data websocket host (not `stream.binance.com`, which is
// geo-blocked in restricted regions) — keyless, unrestricted, trades only.
const WS_BASE: &str = "wss://data-stream.binance.vision/ws";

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
            serde_json::from_str(r#"{"e":"trade","p":42000.5,"q":0.01,"T":1704067200000}"#).unwrap();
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
        let v: serde_json::Value =
            serde_json::from_str(r#"{"e":"trade","s":"BTCUSDT","p":"1","q":"1","T":1704067200000}"#)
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
            ws.send(
                Message::Text(
                    r#"{"e":"trade","E":1704067200123,"s":"BTCUSDT","t":42,
                        "p":"42000.50","q":"0.01","T":1704067200000,"m":false}"#
                        .to_string()
                        .into(),
                ),
            )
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
        assert!(result.is_ok(), "a dropped receiver is a clean stop, not an error");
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
