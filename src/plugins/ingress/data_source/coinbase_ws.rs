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
    let (mut ws, _) = tokio_tungstenite::connect_async(WS_URL)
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
    let (mut ws, _) = tokio_tungstenite::connect_async(WS_URL)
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
        let v: serde_json::Value = serde_json::from_str(
            r#"{"price":"1","size":"1","time":"2024-01-01T00:00:00Z"}"#,
        )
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
}
