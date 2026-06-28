//! # quant-data
//!
//! Ingestion: fetch market data from a venue, normalize it into the domain
//! [`Candle`] type, and persist it via [`Store`]. For M1 this is a direct
//! **Coinbase REST** client (good for bulk historical backfill); live streaming
//! and the MCP-server wrapping come in later milestones.
//!
//! ## What this crate teaches (Rust)
//! - Making HTTP requests with `reqwest` and parsing JSON.
//! - Converting an external, untyped API shape into strict domain types.
//! - Why we set a `User-Agent` and validate inputs (real-world API hygiene).

use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use chrono::DateTime;
use quant_core::{Candle, Symbol, Timeframe, Venue};
use quant_store::Store;
use rust_decimal::prelude::FromPrimitive;
use rust_decimal::Decimal;

mod broker;
mod stream;
pub use broker::{CoinbaseBroker, CoinbaseCredentials};
pub use stream::{CandleAggregator, CoinbaseStream};

/// Default Coinbase Exchange REST base URL.
pub(crate) const COINBASE_BASE: &str = "https://api.exchange.coinbase.com";

/// A minimal Coinbase Exchange REST client for historical candles.
///
/// Coinbase returns candles as arrays `[time, low, high, open, close, volume]`,
/// newest first, up to 300 per request.
pub struct CoinbaseClient {
    http: reqwest::Client,
    base: String,
}

impl Default for CoinbaseClient {
    fn default() -> Self {
        CoinbaseClient::new()
    }
}

impl CoinbaseClient {
    pub fn new() -> Self {
        // A descriptive User-Agent is required by many exchange APIs; without one
        // requests are often rejected. A request timeout is basic hygiene so a
        // hung connection can't stall the whole program.
        let http = reqwest::Client::builder()
            .user_agent("quant/0.1 (+https://github.com/Rangertaha/quant)")
            .timeout(Duration::from_secs(15))
            .build()
            .expect("reqwest client builds with valid settings");
        CoinbaseClient {
            http,
            base: COINBASE_BASE.to_string(),
        }
    }

    /// Override the base URL (useful for tests pointing at a mock server).
    pub fn with_base(mut self, base: impl Into<String>) -> Self {
        self.base = base.into();
        self
    }

    /// Fetch the most recent candles for `symbol` at `timeframe` (up to 300).
    pub async fn fetch_candles(
        &self,
        symbol: &Symbol,
        timeframe: Timeframe,
    ) -> Result<Vec<Candle>> {
        let granularity = coinbase_granularity(timeframe)?;
        let url = format!(
            "{}/products/{}/candles?granularity={}",
            self.base,
            symbol.as_str(),
            granularity
        );

        let resp = self
            .http
            .get(&url)
            .send()
            .await
            .with_context(|| format!("requesting candles from {url}"))?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(anyhow!("Coinbase returned {status}: {body}"));
        }

        // Each row is `[time, low, high, open, close, volume]` as numbers.
        let rows: Vec<[f64; 6]> = resp.json().await.context("parsing Coinbase candles")?;

        let mut candles: Vec<Candle> = rows
            .iter()
            .filter_map(|row| row_to_candle(symbol, timeframe, row))
            .collect();
        // Coinbase returns newest-first; store/backtest want oldest-first.
        candles.sort_by_key(|c| c.ts);
        tracing::info!(
            symbol = symbol.as_str(),
            count = candles.len(),
            "fetched candles"
        );
        Ok(candles)
    }
}

/// Convert one Coinbase row into a [`Candle`], or `None` if it's malformed.
fn row_to_candle(symbol: &Symbol, timeframe: Timeframe, row: &[f64; 6]) -> Option<Candle> {
    let [time, low, high, open, close, volume] = *row;
    let ts = DateTime::from_timestamp(time as i64, 0)?;
    let dec = |x: f64| Decimal::from_f64(x).unwrap_or_default();
    Some(Candle {
        venue: Venue::Coinbase,
        symbol: symbol.clone(),
        timeframe,
        ts,
        open: dec(open),
        high: dec(high),
        low: dec(low),
        close: dec(close),
        volume: dec(volume),
    })
}

/// Map our [`Timeframe`] to a Coinbase granularity in seconds.
/// Coinbase supports only: 60, 300, 900, 3600, 21600, 86400.
fn coinbase_granularity(tf: Timeframe) -> Result<u32> {
    Ok(match tf {
        Timeframe::M1 => 60,
        Timeframe::M5 => 300,
        Timeframe::M15 => 900,
        Timeframe::H1 => 3600,
        Timeframe::H4 => return Err(anyhow!("Coinbase has no 4h granularity; use H1 or D1")),
        Timeframe::D1 => 86400,
    })
}

/// High-level ingestion routines.
pub struct Ingestor;

impl Ingestor {
    /// Backfill recent candles for one Coinbase symbol into the store. Returns
    /// the number of candles written.
    pub async fn backfill_coinbase(
        store: &Store,
        symbol: &Symbol,
        timeframe: Timeframe,
    ) -> Result<usize> {
        let client = CoinbaseClient::new();
        let candles = client.fetch_candles(symbol, timeframe).await?;
        store.save_candles(&candles).await?;
        Ok(candles.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn granularity_mapping() {
        assert_eq!(coinbase_granularity(Timeframe::M1).unwrap(), 60);
        assert_eq!(coinbase_granularity(Timeframe::D1).unwrap(), 86400);
        assert!(coinbase_granularity(Timeframe::H4).is_err());
    }

    #[test]
    fn parses_a_row() {
        let row = [1_700_000_000.0, 99.0, 101.0, 100.0, 100.5, 12.0];
        let c = row_to_candle(&Symbol::new("BTC-USD"), Timeframe::M1, &row).unwrap();
        assert_eq!(c.close, Decimal::from_f64(100.5).unwrap());
        assert_eq!(c.high, Decimal::from_f64(101.0).unwrap());
    }

    // Live network test — run explicitly with: cargo test -p quant-data -- --ignored
    #[tokio::test(flavor = "current_thread")]
    #[ignore = "hits the live Coinbase API"]
    async fn live_fetch_smoke() {
        let client = CoinbaseClient::new();
        let candles = client
            .fetch_candles(&Symbol::new("BTC-USD"), Timeframe::M1)
            .await
            .unwrap();
        assert!(!candles.is_empty());
    }
}
