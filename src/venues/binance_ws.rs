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
    let url = format!("{WS_BASE}/{}@trade", to_binance_symbol_lower(symbol));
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
}
