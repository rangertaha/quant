//! Live market data over a **websocket** — the real streaming source that
//! replaces REST polling. [`CoinbaseStream`] implements [`MarketStream`], so the
//! engine/strategies consume live ticks through the same trait used everywhere
//! else.
//!
//! It connects to Coinbase's `ticker` channel and pushes each price update as a
//! [`MarketEvent::Tick`] into a channel, exposed as a boxed async stream.
//!
//! ## What this crate teaches (Rust)
//! - Websockets with `tokio-tungstenite` (connect, subscribe, read loop).
//! - Bridging a background task to a consumer via an `mpsc` channel + a `Stream`.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use futures::stream::BoxStream;
use futures::{SinkExt, StreamExt};
use quant_core::{Candle, Error, MarketEvent, MarketStream, Symbol, Tick, Timeframe, Venue};
use rust_decimal::prelude::FromPrimitive;
use rust_decimal::Decimal;
use tokio_stream::wrappers::ReceiverStream;
use tokio_tungstenite::{connect_async, tungstenite::Message};

const COINBASE_WS: &str = "wss://ws-feed.exchange.coinbase.com";

/// A live Coinbase websocket market-data source.
pub struct CoinbaseStream {
    url: String,
}

impl Default for CoinbaseStream {
    fn default() -> Self {
        CoinbaseStream::new()
    }
}

impl CoinbaseStream {
    pub fn new() -> Self {
        CoinbaseStream {
            url: COINBASE_WS.to_string(),
        }
    }
}

#[async_trait]
impl MarketStream for CoinbaseStream {
    async fn subscribe(
        &self,
        symbol: &Symbol,
    ) -> quant_core::Result<BoxStream<'static, MarketEvent>> {
        // Connect up front so connection errors surface here, not silently later.
        let (ws, _resp) = connect_async(&self.url)
            .await
            .map_err(|e| Error::Venue(format!("websocket connect failed: {e}")))?;

        let (tx, rx) = tokio::sync::mpsc::channel::<MarketEvent>(256);
        let symbol = symbol.clone();

        // The background task owns the socket: subscribe, then forward ticks.
        tokio::spawn(async move {
            let (mut write, mut read) = ws.split();
            let subscribe = serde_json::json!({
                "type": "subscribe",
                "product_ids": [symbol.as_str()],
                "channels": ["ticker"],
            });
            if write
                .send(Message::Text(subscribe.to_string()))
                .await
                .is_err()
            {
                return;
            }

            while let Some(Ok(message)) = read.next().await {
                if let Message::Text(text) = message {
                    if let Some(event) = parse_ticker(&text, &symbol) {
                        // Stop if the consumer dropped the stream.
                        if tx.send(event).await.is_err() {
                            break;
                        }
                    }
                }
            }
        });

        Ok(Box::pin(ReceiverStream::new(rx)))
    }
}

/// Parse a Coinbase `ticker` message into a [`MarketEvent::Tick`].
fn parse_ticker(text: &str, symbol: &Symbol) -> Option<MarketEvent> {
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    if value.get("type")?.as_str()? != "ticker" {
        return None;
    }
    let price: f64 = value.get("price")?.as_str()?.parse().ok()?;
    let size: f64 = value
        .get("last_size")
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse().ok())
        .unwrap_or(0.0);
    let ts = value
        .get("time")
        .and_then(|v| v.as_str())
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|d| d.with_timezone(&Utc))
        .unwrap_or_else(Utc::now);

    Some(MarketEvent::Tick(Tick {
        venue: Venue::Coinbase,
        symbol: symbol.clone(),
        ts,
        price: Decimal::from_f64(price)?,
        size: Decimal::from_f64(size).unwrap_or_default(),
    }))
}

/// Aggregates a stream of ticks into fixed-duration OHLCV [`Candle`]s.
///
/// Feed each tick to [`CandleAggregator::on_tick`]; it returns `Some(candle)` the
/// moment a time bucket rolls over (i.e. the *previous* candle is complete). This
/// is how a candle-based strategy consumes a tick stream.
pub struct CandleAggregator {
    bucket_secs: i64,
    /// `(bucket_start_unix, candle-in-progress)`.
    current: Option<(i64, Candle)>,
}

impl CandleAggregator {
    /// Bucket ticks into candles of `bucket_secs` seconds each.
    pub fn new(bucket_secs: i64) -> Self {
        CandleAggregator {
            bucket_secs: bucket_secs.max(1),
            current: None,
        }
    }

    /// Feed a tick. Returns the just-completed candle when the bucket advances.
    pub fn on_tick(&mut self, tick: &Tick) -> Option<Candle> {
        let bucket = (tick.ts.timestamp() / self.bucket_secs) * self.bucket_secs;
        match self.current.as_mut() {
            // Same bucket: update the in-progress candle.
            Some((start, candle)) if *start == bucket => {
                candle.high = candle.high.max(tick.price);
                candle.low = candle.low.min(tick.price);
                candle.close = tick.price;
                candle.volume += tick.size;
                None
            }
            // New bucket: emit the completed candle and start a fresh one.
            Some(_) => {
                let completed = self.current.take().map(|(_, c)| c);
                self.current = Some((bucket, self.start_candle(tick, bucket)));
                completed
            }
            // First tick ever.
            None => {
                self.current = Some((bucket, self.start_candle(tick, bucket)));
                None
            }
        }
    }

    fn start_candle(&self, tick: &Tick, bucket_start: i64) -> Candle {
        Candle {
            venue: tick.venue,
            symbol: tick.symbol.clone(),
            timeframe: Timeframe::M1,
            ts: DateTime::from_timestamp(bucket_start, 0).unwrap_or(tick.ts),
            open: tick.price,
            high: tick.price,
            low: tick.price,
            close: tick.price,
            volume: tick.size,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tick(unix: i64, price: f64) -> Tick {
        Tick {
            venue: Venue::Coinbase,
            symbol: Symbol::new("BTC-USD"),
            ts: DateTime::from_timestamp(unix, 0).unwrap(),
            price: Decimal::from_f64(price).unwrap(),
            size: Decimal::from_f64(1.0).unwrap(),
        }
    }

    #[test]
    fn aggregates_ticks_into_candles() {
        let mut agg = CandleAggregator::new(60); // 1-minute buckets
                                                 // Bucket [0,60): three ticks, no candle emitted yet.
        assert!(agg.on_tick(&tick(0, 100.0)).is_none());
        assert!(agg.on_tick(&tick(30, 110.0)).is_none());
        assert!(agg.on_tick(&tick(59, 105.0)).is_none());
        // First tick of the next bucket emits the completed [0,60) candle.
        let candle = agg.on_tick(&tick(60, 106.0)).expect("bucket completed");
        assert_eq!(candle.open, Decimal::from_f64(100.0).unwrap());
        assert_eq!(candle.high, Decimal::from_f64(110.0).unwrap());
        assert_eq!(candle.low, Decimal::from_f64(100.0).unwrap());
        assert_eq!(candle.close, Decimal::from_f64(105.0).unwrap());
    }

    #[test]
    fn parses_a_ticker_message() {
        let msg = r#"{"type":"ticker","product_id":"BTC-USD","price":"60000.50","last_size":"0.01","time":"2026-06-28T00:00:00.000000Z"}"#;
        let ev = parse_ticker(msg, &Symbol::new("BTC-USD")).unwrap();
        match ev {
            MarketEvent::Tick(t) => {
                assert_eq!(t.price, Decimal::from_f64(60000.50).unwrap());
            }
            _ => panic!("expected a tick"),
        }
    }

    #[test]
    fn ignores_non_ticker() {
        let msg = r#"{"type":"subscriptions","channels":[]}"#;
        assert!(parse_ticker(msg, &Symbol::new("BTC-USD")).is_none());
    }
}
