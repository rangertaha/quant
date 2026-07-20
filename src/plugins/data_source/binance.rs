//! Binance adapter — historical klines from a free, public, keyless endpoint.
//!
//! A third `DataSource`, and the first that is *only* a data source: Binance is
//! wired for backfill, never as a `Broker`, which is exactly the separation the
//! port exists to allow (a pure provider with nothing that can place an order).
//!
//! Where it disagrees with the others — the reasons the port keeps earning its
//! keep:
//!
//! - **No dashes, and USD is USDT.** Binance spells `BTC-USD` as `BTCUSDT`; its
//!   dollar markets settle in the USDT stablecoin. The engine keeps `BTC-USD`;
//!   the translation lives here.
//! - **Explicit `[startTime, endTime]` window, ≤1000 rows.** Unlike Kraken's
//!   opaque `since` cursor, Binance takes an inclusive-ish millisecond window and
//!   returns up to 1000 klines; pagination advances by the last close time.
//! - **Millisecond timestamps, string OHLCV.** Times are epoch **millis**, and
//!   O/H/L/C/V arrive as JSON strings inside a positional array.
//! - **Errors are HTTP status + `{code,msg}`.** A bad symbol is a 400 with a
//!   JSON body, and a rate limit is 429 (a ban, 418) — status-code-driven, the
//!   opposite of Kraken's HTTP-200 error envelope.

use std::time::Duration;

use async_trait::async_trait;
use chrono::{TimeZone, Utc};
use rust_decimal::Decimal;
use serde_json::Value;

use crate::core::{Bar, Error, Price, Quantity, Result, Symbol, TimeRange, Timeframe, Venue};
use crate::plugins::data_source::source::DataSource;

// Binance's public **market-data** host, not the trading API. It serves klines
// keyless and — unlike `api.binance.com`, which answers 451 from restricted
// regions — is not geo-blocked, which is what makes it a genuinely free public
// data source rather than one that works only where Binance trades.
const BASE: &str = "https://data-api.binance.vision";
const MAX_LIMIT: usize = 1000;

pub struct BinanceDataSource {
    http: reqwest::Client,
    base: String,
}

impl Default for BinanceDataSource {
    fn default() -> Self {
        Self::new()
    }
}

impl BinanceDataSource {
    pub fn new() -> Self {
        let http = reqwest::Client::builder()
            .user_agent(concat!("quant/", env!("CARGO_PKG_VERSION")))
            .timeout(Duration::from_secs(20))
            .build()
            .expect("reqwest client builds with valid settings");
        BinanceDataSource {
            http,
            base: BASE.to_string(),
        }
    }

    /// Point at a mock server, for tests.
    pub fn with_base(mut self, base: impl Into<String>) -> Self {
        self.base = base.into();
        self
    }

    /// One page: up to `MAX_LIMIT` klines in `[start_ms, end_ms]`.
    async fn fetch_page(
        &self,
        symbol: &Symbol,
        tf: Timeframe,
        start_ms: i64,
        end_ms: i64,
    ) -> Result<Vec<Bar>> {
        let url = format!(
            "{}/api/v3/klines?symbol={}&interval={}&startTime={}&endTime={}&limit={}",
            self.base,
            to_binance_symbol(symbol),
            binance_interval(tf),
            start_ms,
            end_ms,
            MAX_LIMIT,
        );

        let resp = self
            .http
            .get(&url)
            .send()
            .await
            .map_err(|e| Error::VenueUnavailable(e.to_string()))?;

        let status = resp.status();
        if status.as_u16() == 429 || status.as_u16() == 418 {
            return Err(Error::VenueRateLimited);
        }
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(Error::VenueRejected {
                status: status.as_u16(),
                body,
            });
        }

        let body: Value = resp
            .json()
            .await
            .map_err(|e| Error::VenueUnavailable(format!("malformed klines JSON: {e}")))?;
        Ok(parse_klines(&body, symbol, tf))
    }
}

#[async_trait]
impl DataSource for BinanceDataSource {
    fn venue(&self) -> Venue {
        Venue::Binance
    }

    /// Binance offers a 6-hour candle (Coinbase does, Kraken does not) — one more
    /// reason the menu is a per-venue method and not a shared constant.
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

    async fn candles(&self, symbol: &Symbol, tf: Timeframe, range: TimeRange) -> Result<Vec<Bar>> {
        self.ensure_supported(tf)?;

        let end_ms = range.end.timestamp_millis();
        let mut cursor = tf.bucket_start(range.start).timestamp_millis();
        let step = tf_millis(tf);
        let mut out: Vec<Bar> = Vec::new();

        while cursor <= end_ms {
            let page = self.fetch_page(symbol, tf, cursor, end_ms).await?;
            if page.is_empty() {
                break;
            }
            // Advance past the last bar we got. If the page was short, the venue
            // has no more data in the window, so stop.
            let last_open = page.last().expect("non-empty").ts_open.timestamp_millis();
            let short = page.len() < MAX_LIMIT;
            out.extend(page);
            if short {
                break;
            }
            let next = last_open + step;
            if next <= cursor {
                break; // no progress — never refetch the same page forever
            }
            cursor = next;
        }

        out.sort_by_key(|b| b.ts_open);
        out.dedup_by_key(|b| b.ts_open);
        out.retain(|b| range.contains(b.ts_open));
        Ok(out)
    }
}

/// Map the engine's timeframe onto Binance's interval string.
fn binance_interval(tf: Timeframe) -> &'static str {
    match tf {
        Timeframe::M1 => "1m",
        Timeframe::M5 => "5m",
        Timeframe::M15 => "15m",
        Timeframe::H1 => "1h",
        Timeframe::H6 => "6h",
        Timeframe::D1 => "1d",
    }
}

/// A timeframe's length in milliseconds, for advancing the page cursor.
fn tf_millis(tf: Timeframe) -> i64 {
    match tf {
        Timeframe::M1 => 60_000,
        Timeframe::M5 => 300_000,
        Timeframe::M15 => 900_000,
        Timeframe::H1 => 3_600_000,
        Timeframe::H6 => 21_600_000,
        Timeframe::D1 => 86_400_000,
    }
}

/// Translate `BTC-USD` into Binance's `BTCUSDT`.
///
/// Drop the dash and settle dollars in USDT — Binance's spot dollar markets are
/// stablecoin-quoted. `BTC-USDT` (already stable-quoted) passes through, and any
/// other quote is left as-is.
fn to_binance_symbol(symbol: &Symbol) -> String {
    let s = symbol.as_str();
    let (base, quote) = s.split_once('-').unwrap_or((s, ""));
    let quote = match quote {
        "USD" => "USDT",
        other => other,
    };
    format!("{base}{quote}").to_uppercase()
}

/// The same, lowercased — Binance's websocket streams are addressed by a
/// lowercase symbol (`btcusdt@trade`). Shared with [`super::binance_ws`].
pub(crate) fn to_binance_symbol_lower(symbol: &Symbol) -> String {
    to_binance_symbol(symbol).to_lowercase()
}

/// Parse a Binance klines response — a positional array per bar:
/// `[openTime, "open", "high", "low", "close", "volume", closeTime, ...]`.
///
/// Pure, so the millisecond epoch, the string-encoded OHLCV, and the positional
/// layout are all tested without a network. A malformed row is dropped, never
/// returned as a zero-filled bar.
fn parse_klines(body: &Value, symbol: &Symbol, tf: Timeframe) -> Vec<Bar> {
    let Some(rows) = body.as_array() else {
        return Vec::new();
    };
    rows.iter()
        .filter_map(|row| {
            let arr = row.as_array()?;
            let ms = arr.first()?.as_i64()?;
            let ts_open = Utc.timestamp_millis_opt(ms).single()?;
            let px = |i: usize| -> Option<Price> {
                Some(Price(arr.get(i)?.as_str()?.parse::<Decimal>().ok()?))
            };
            let vol = Quantity(arr.get(5)?.as_str()?.parse::<Decimal>().ok()?);
            Some(Bar::new(
                Venue::Binance,
                symbol.clone(),
                tf,
                ts_open,
                px(1)?, // open
                px(2)?, // high
                px(3)?, // low
                px(4)?, // close
                vol,
            ))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    fn sym() -> Symbol {
        Symbol::new("BTC-USD").unwrap()
    }

    #[test]
    fn usd_markets_map_to_usdt_and_lose_the_dash() {
        assert_eq!(to_binance_symbol(&sym()), "BTCUSDT");
        assert_eq!(
            to_binance_symbol(&Symbol::new("ETH-USDT").unwrap()),
            "ETHUSDT"
        );
        assert_eq!(
            to_binance_symbol(&Symbol::new("SOL-BTC").unwrap()),
            "SOLBTC"
        );
    }

    #[test]
    fn intervals_and_millis_cover_every_supported_timeframe() {
        for &tf in BinanceDataSource::new().supported_timeframes() {
            assert!(!binance_interval(tf).is_empty());
            assert!(tf_millis(tf) > 0);
        }
    }

    #[test]
    fn a_klines_page_parses_positionally_from_millis_and_strings() {
        // Two bars; openTime is epoch millis, OHLCV are strings.
        let body: Value = serde_json::from_str(
            r#"[
              [1704067200000,"42000.0","42100.5","41950.0","42080.0","12.5",1704070799999,"0",1,"0","0","0"],
              [1704070800000,"42080.0","42200.0","42050.0","42150.0","9.1",1704074399999,"0",1,"0","0","0"]
            ]"#,
        )
        .unwrap();
        let bars = parse_klines(&body, &sym(), Timeframe::H1);
        assert_eq!(bars.len(), 2);
        assert_eq!(bars[0].venue, Venue::Binance);
        assert_eq!(bars[0].ts_open.timestamp(), 1_704_067_200);
        assert_eq!(bars[0].open, Price(dec!(42000.0)));
        assert_eq!(bars[0].high, Price(dec!(42100.5)));
        assert_eq!(bars[0].volume, Quantity(dec!(12.5)));
        assert_eq!(bars[1].close, Price(dec!(42150.0)));
    }

    #[test]
    fn a_malformed_row_is_dropped_not_zero_filled() {
        let body: Value = serde_json::from_str(
            r#"[
              [1704067200000,"42000.0","42100.5","41950.0","42080.0","12.5",1704070799999],
              [1704070800000,"bad","1","1","1","1",1704074399999],
              "not-an-array"
            ]"#,
        )
        .unwrap();
        let bars = parse_klines(&body, &sym(), Timeframe::H1);
        assert_eq!(bars.len(), 1, "only the well-formed row survives");
    }

    #[test]
    fn a_non_array_body_yields_no_bars() {
        let body: Value = serde_json::json!({ "code": -1121, "msg": "Invalid symbol." });
        assert!(parse_klines(&body, &sym(), Timeframe::H1).is_empty());
    }
}
