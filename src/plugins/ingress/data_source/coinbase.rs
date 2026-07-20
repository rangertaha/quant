//! Coinbase Exchange adapter — historical candles.
//!
//! TEACHES (Rust): this module knows about Coinbase and `core`, and nothing
//! else. It cannot see the engine, the risk gate, or bots. That is the
//! dependency rule from docs/architecture/index.md, and it is what allows a second
//! venue to be added without touching anything upstream.

use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, TimeZone, Utc};
use rust_decimal::prelude::FromPrimitive;
use rust_decimal::Decimal;

use crate::core::{
    Bar, Error, MarketDataLevel, Price, Quantity, Result, Symbol, TimeRange, Timeframe, Venue,
};
use crate::plugins::ingress::data_source::source::DataSource;

const BASE: &str = "https://api.exchange.coinbase.com";

/// Coinbase returns at most 300 candles per request.
const MAX_CANDLES_PER_REQUEST: i64 = 300;

pub struct Coinbase {
    http: reqwest::Client,
    base: String,
}

impl Default for Coinbase {
    fn default() -> Self {
        Self::new()
    }
}

impl Coinbase {
    pub fn new() -> Self {
        let http = reqwest::Client::builder()
            // Exchanges reject requests without a descriptive User-Agent, and a
            // timeout stops a hung connection stalling the process.
            .user_agent(concat!("quant/", env!("CARGO_PKG_VERSION")))
            .timeout(Duration::from_secs(20))
            .build()
            .expect("reqwest client builds with valid settings");
        Coinbase {
            http,
            base: BASE.to_string(),
        }
    }

    /// Point at a mock server, for tests.
    pub fn with_base(mut self, base: impl Into<String>) -> Self {
        self.base = base.into();
        self
    }

    async fn fetch_window(
        &self,
        symbol: &Symbol,
        tf: Timeframe,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
    ) -> Result<Vec<Bar>> {
        let url = format!(
            "{}/products/{}/candles?granularity={}&start={}&end={}",
            self.base,
            symbol.as_str(),
            tf.seconds(),
            start.to_rfc3339(),
            end.to_rfc3339(),
        );

        let resp = self
            .http
            .get(&url)
            .send()
            .await
            .map_err(|e| Error::VenueUnavailable(e.to_string()))?;

        let status = resp.status();
        if status.as_u16() == 429 {
            return Err(Error::VenueRateLimited);
        }
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(Error::VenueRejected {
                status: status.as_u16(),
                body,
            });
        }

        // Each row is [time, low, high, open, close, volume].
        // `time` is the bucket START — see Bar's docs for why that matters.
        let rows: Vec<[f64; 6]> = resp
            .json()
            .await
            .map_err(|e| Error::VenueUnavailable(format!("malformed candle JSON: {e}")))?;

        Ok(rows
            .iter()
            .filter_map(|row| row_to_bar(symbol, tf, row))
            .collect())
    }
}

#[async_trait]
impl DataSource for Coinbase {
    fn venue(&self) -> Venue {
        Venue::Coinbase
    }

    /// Coinbase offers the full menu, including a 6-hour candle Kraken lacks.
    fn supported_timeframes(&self) -> &'static [Timeframe] {
        &[
            Timeframe::M1,
            Timeframe::M5,
            Timeframe::M15,
            Timeframe::H1,
            Timeframe::H6,
            Timeframe::D1,
        ]
    }

    /// L1 quotes via the `ticker` channel are wired (`coinbase_ws::stream_quotes`).
    /// L2 (`level2`) exists at the venue but is not streamed yet, so it is not
    /// advertised until it is.
    fn supported_levels(&self) -> &'static [MarketDataLevel] {
        &[MarketDataLevel::L1]
    }

    /// Fetch every bar in `range`, paginating as needed.
    ///
    /// Coinbase caps a response at 300 candles, so a multi-year backfill is
    /// many requests. Pagination walks forward from `range.start`; each window
    /// is clamped so the final request cannot overshoot `range.end`.
    async fn candles(&self, symbol: &Symbol, tf: Timeframe, range: TimeRange) -> Result<Vec<Bar>> {
        self.ensure_supported(tf)?;

        let window = chrono::Duration::seconds(tf.seconds() * MAX_CANDLES_PER_REQUEST);
        let mut out: Vec<Bar> = Vec::new();
        let mut cursor = tf.bucket_start(range.start);

        while cursor < range.end {
            let chunk_end = std::cmp::min(cursor + window, range.end);
            let mut chunk = self.fetch_window(symbol, tf, cursor, chunk_end).await?;
            out.append(&mut chunk);

            // Always advance, even on an empty response — a venue with no data
            // for a window would otherwise loop forever.
            cursor = chunk_end;
        }

        // Oldest-first, de-duplicated, clamped: overlapping windows and venue
        // quirks both produce repeats.
        out.sort_by_key(|b| b.ts_open);
        out.dedup_by_key(|b| b.ts_open);
        out.retain(|b| range.contains(b.ts_open));
        Ok(out)
    }
}

/// Convert one Coinbase row into a [`Bar`], or `None` if malformed.
fn row_to_bar(symbol: &Symbol, tf: Timeframe, row: &[f64; 6]) -> Option<Bar> {
    let [time, low, high, open, close, volume] = *row;
    let ts_open = Utc.timestamp_opt(time as i64, 0).single()?;
    let dec = Decimal::from_f64;

    let bar = Bar::new(
        Venue::Coinbase,
        symbol.clone(),
        tf,
        ts_open,
        Price(dec(open)?),
        Price(dec(high)?),
        Price(dec(low)?),
        Price(dec(close)?),
        Quantity(dec(volume)?),
    );

    // Drop malformed rows at the boundary rather than letting them into the
    // catalogue, where they would surface later as a confusing backtest.
    bar.is_well_formed().then_some(bar)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sym() -> Symbol {
        Symbol::new("BTC-USD").unwrap()
    }

    #[test]
    fn row_becomes_a_bar_with_both_timestamps() {
        // [time, low, high, open, close, volume]
        let row = [1_704_117_600.0, 90.0, 110.0, 100.0, 105.0, 3.5];
        let bar = row_to_bar(&sym(), Timeframe::H1, &row).unwrap();

        assert_eq!(bar.ts_open.timestamp(), 1_704_117_600);
        assert_eq!(
            bar.ts_close.timestamp(),
            1_704_117_600 + 3_600,
            "ts_close must be one interval after the venue's bucket start"
        );
    }

    #[test]
    fn coinbase_column_order_is_not_ohlc() {
        // The row is [time, LOW, HIGH, OPEN, close, volume] — easy to get
        // wrong, and wrong silently. This pins it.
        let row = [1_704_117_600.0, 1.0, 9.0, 2.0, 8.0, 1.0];
        let bar = row_to_bar(&sym(), Timeframe::H1, &row).unwrap();
        assert_eq!(bar.low, Price(Decimal::from(1)));
        assert_eq!(bar.high, Price(Decimal::from(9)));
        assert_eq!(bar.open, Price(Decimal::from(2)));
        assert_eq!(bar.close, Price(Decimal::from(8)));
    }

    #[test]
    fn malformed_rows_are_dropped_at_the_boundary() {
        // high (1.0) below low (9.0)
        let row = [1_704_117_600.0, 9.0, 1.0, 2.0, 8.0, 1.0];
        assert!(row_to_bar(&sym(), Timeframe::H1, &row).is_none());
    }

    #[test]
    fn nan_rows_are_dropped() {
        let row = [1_704_117_600.0, f64::NAN, 110.0, 100.0, 105.0, 1.0];
        assert!(row_to_bar(&sym(), Timeframe::H1, &row).is_none());
    }
}
