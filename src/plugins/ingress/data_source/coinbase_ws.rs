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
use crate::core::{Error, Price, Quantity, Result, Symbol};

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
}
