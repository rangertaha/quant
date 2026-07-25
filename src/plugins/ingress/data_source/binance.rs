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

use async_trait::async_trait;
use chrono::{TimeZone, Utc};
use rust_decimal::Decimal;
use serde_json::Value;

use crate::core::{
    Bar, Error, MarketDataLevel, Price, Quantity, Result, Symbol, TimeRange, Timeframe, Venue,
};
use crate::plugins::sdk::managed::{CandleSource, SourceMeta};
use crate::plugins::sdk::Context;

// Binance's public **market-data** host, not the trading API. It serves klines
// keyless and — unlike `api.binance.com`, which answers 451 from restricted
// regions — is not geo-blocked, which is what makes it a genuinely free public
// data source rather than one that works only where Binance trades.
const BASE: &str = "https://data-api.binance.vision";
const MAX_LIMIT: usize = 1000;

pub struct Binance {
    http: reqwest::Client,
    base: String,
}

impl Default for Binance {
    fn default() -> Self {
        Self::new()
    }
}

impl Binance {
    pub fn new() -> Self {
        let http = crate::net::http_client(crate::net::Profile::Venue);
        Binance {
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
    ) -> Result<(Vec<Bar>, usize)> {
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
        // The RAW row count drives end-of-data detection; the parsed count would
        // conflate "the venue sent a short page" with "a row in a full page
        // failed to parse", silently truncating the backfill after one bad row.
        let raw_len = body.as_array().map(|a| a.len()).unwrap_or(0);
        Ok((parse_klines(&body, symbol, tf), raw_len))
    }
}

#[async_trait]
impl CandleSource for Binance {
    /// Binance offers a 6-hour candle (Coinbase does, Kraken does not).
    fn meta(&self) -> SourceMeta {
        SourceMeta {
            venue: Venue::Binance,
            name: "binance",
            timeframes: &[
                Timeframe::M1,
                Timeframe::M5,
                Timeframe::M15,
                Timeframe::H1,
                Timeframe::H6,
                Timeframe::D1,
            ],
        }
    }

    /// Binance streams a keyless L2 book (`@depth20@100ms`).
    fn levels(&self) -> &'static [MarketDataLevel] {
        &[MarketDataLevel::L2]
    }

    async fn fetch(
        &self,
        _cx: &Context,
        symbol: &Symbol,
        tf: Timeframe,
        range: TimeRange,
    ) -> Result<Vec<Bar>> {
        let end_ms = range.end.timestamp_millis();
        let mut cursor = tf.bucket_start(range.start).timestamp_millis();
        let step = tf_millis(tf);
        let mut out: Vec<Bar> = Vec::new();

        while cursor <= end_ms {
            let (page, raw_len) = self.fetch_page(symbol, tf, cursor, end_ms).await?;
            if raw_len == 0 {
                break; // the venue has no more data in the window
            }
            // A full RAW page means there may be more, even if a row or two
            // failed to parse. Advance past the last parsed bar; if the whole
            // page failed to parse, step forward by the page span to make
            // progress rather than refetch or truncate.
            let last_open = page.last().map(|b| b.ts_open.timestamp_millis());
            let short = raw_len < MAX_LIMIT;
            out.extend(page);
            if short {
                break;
            }
            let next = match last_open {
                Some(o) => o + step,
                None => cursor + step * MAX_LIMIT as i64,
            };
            if next <= cursor {
                break; // no progress — never refetch the same page forever
            }
            cursor = next;
        }

        // Raw rows: the wrapper sorts, dedupes, clamps, drops malformed.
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
    // The wrapper implements the port; the trait must be in scope to call it.
    use crate::plugins::ingress::data_source::source::DataSource;

    /// Build the adapter EXACTLY as production does — wrapped by the SDK — so
    /// these tests exercise the real retry/contract/instrumentation path.
    fn binance_at(uri: String) -> crate::plugins::sdk::managed::Managed<Binance> {
        crate::plugins::sdk::managed::Managed::new(
            Binance::new().with_base(uri),
            crate::net::Profile::Venue,
        )
        .with_retry(crate::plugins::sdk::managed::Retry {
            attempts: 0,
            base: std::time::Duration::from_millis(1),
            max: std::time::Duration::from_millis(1),
        })
    }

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
        for &tf in Binance::new().meta().timeframes {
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

    /// Every enum timeframe is on Binance's menu, so `ensure_supported` accepts
    /// them all — the guard exists for venues with a narrower menu (Kraken).
    #[test]
    fn ensure_supported_accepts_every_offered_timeframe() {
        // The guard now lives in the wrapper (that is the point): assert it
        // through the same path production uses.
        let b = binance_at("http://127.0.0.1:1".into());
        for &tf in Binance::new().meta().timeframes {
            assert!(b.ensure_supported(tf).is_ok());
        }
    }

    // --- networked paths, against an API-doc-shaped mock (wiremock) ------------
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn range(from: i64, to: i64) -> TimeRange {
        TimeRange::new(
            Utc.timestamp_opt(from, 0).unwrap(),
            Utc.timestamp_opt(to, 0).unwrap(),
        )
        .unwrap()
    }

    /// A documented kline row: `[openTime, o, h, l, c, v, closeTime, ...]`, with
    /// millisecond times and string OHLCV. Well-formed so it survives the filter.
    fn kline(open_ms: i64) -> Value {
        serde_json::json!([
            open_ms,
            "100.0",
            "110.0",
            "90.0",
            "105.0",
            "1.0",
            open_ms + 3_599_999i64,
            "0",
            1,
            "0",
            "0",
            "0"
        ])
    }

    /// A venue row that is arithmetically impossible must be DROPPED at the
    /// boundary, exactly as `DataSource::candles` documents.
    ///
    /// This adapter used to hand-roll sort/dedup/clamp and simply omitted the
    /// malformed filter, so a `low = 0` kline reached the catalogue — and a bar
    /// with a zero low later marks a position at zero. Routing the tail through
    /// `sdk::finalize_bars` is what fixes it; this test is what proves it, and
    /// `testkit::assert_bar_contract` checks the whole contract at once.
    #[tokio::test]
    async fn candles_drop_a_malformed_row_at_the_boundary() {
        let server = MockServer::start().await;
        let step_ms = tf_millis(Timeframe::H1);
        let t0_ms = 1_704_067_200_000i64;
        // A good bar, then one with low = 0 (impossible), then another good one.
        let mut bad = kline(t0_ms + step_ms);
        bad[3] = serde_json::json!("0"); // low
        let body = serde_json::json!([kline(t0_ms), bad, kline(t0_ms + 2 * step_ms)]);
        Mock::given(method("GET"))
            .and(path("/api/v3/klines"))
            .respond_with(ResponseTemplate::new(200).set_body_json(&body))
            .mount(&server)
            .await;

        let b = binance_at(server.uri());
        let t0 = t0_ms / 1000;
        let step = step_ms / 1000;
        let r = range(t0, t0 + 3 * step);
        let bars = b.candles(&sym(), Timeframe::H1, r).await.unwrap();

        assert_eq!(bars.len(), 2, "the impossible row was dropped: {bars:?}");
        assert!(
            bars.iter().all(|b| b.low.0 > rust_decimal::Decimal::ZERO),
            "no zero-priced bar survives to mark a position at zero"
        );
        // And the full contract holds, not just this clause.
        crate::plugins::sdk::testkit::assert_bar_contract(&bars, r);
    }

    /// The documented `/api/v3/klines` response is a JSON array of positional
    /// rows. `candles` must parse it, order oldest-first, and derive `ts_close`
    /// one interval past the millisecond `openTime`.
    #[tokio::test]
    async fn candles_parses_a_documented_klines_page_oldest_first() {
        let server = MockServer::start().await;
        let step_ms = tf_millis(Timeframe::H1);
        let t0_ms = 1_704_067_200_000i64;
        let body = serde_json::json!([kline(t0_ms), kline(t0_ms + step_ms)]);
        Mock::given(method("GET"))
            .and(path("/api/v3/klines"))
            .and(query_param("symbol", "BTCUSDT"))
            .and(query_param("interval", "1h"))
            .respond_with(ResponseTemplate::new(200).set_body_json(&body))
            .mount(&server)
            .await;

        let b = binance_at(server.uri());
        let t0 = t0_ms / 1000;
        let step = step_ms / 1000;
        let bars = b
            .candles(&sym(), Timeframe::H1, range(t0, t0 + 2 * step))
            .await
            .unwrap();

        assert_eq!(bars.len(), 2);
        assert_eq!(bars[0].ts_open.timestamp(), t0, "oldest first");
        assert_eq!(bars[1].ts_open.timestamp(), t0 + step);
        assert_eq!(bars[0].open, Price(dec!(100.0)));
        assert_eq!(bars[0].close, Price(dec!(105.0)));
        assert_eq!(
            bars[0].ts_close.timestamp(),
            t0 + step,
            "ts_close is one interval past the bucket start"
        );
    }

    /// A full (`limit`-sized) page means "there may be more": the loop advances
    /// the cursor to the last bar's open + one step and fetches again, stopping
    /// on the first short page. This pins the page-cursor arithmetic end-to-end.
    #[tokio::test]
    async fn candles_paginates_across_a_full_page_then_stops_on_a_short_page() {
        let server = MockServer::start().await;
        let step_ms = tf_millis(Timeframe::H1);
        let t0_ms = 1_704_067_200_000i64;

        let page1: Vec<Value> = (0..MAX_LIMIT as i64)
            .map(|i| kline(t0_ms + i * step_ms))
            .collect();
        Mock::given(method("GET"))
            .and(path("/api/v3/klines"))
            .and(query_param("startTime", t0_ms.to_string()))
            .respond_with(ResponseTemplate::new(200).set_body_json(Value::Array(page1)))
            .mount(&server)
            .await;

        // last_open of page 1 is t0 + 999*step, so the next request starts at
        // t0 + 1000*step. Page 2 is short → the walk stops.
        let next_ms = t0_ms + (MAX_LIMIT as i64) * step_ms;
        let page2 = serde_json::json!([kline(next_ms), kline(next_ms + step_ms)]);
        Mock::given(method("GET"))
            .and(path("/api/v3/klines"))
            .and(query_param("startTime", next_ms.to_string()))
            .respond_with(ResponseTemplate::new(200).set_body_json(&page2))
            .mount(&server)
            .await;

        let b = binance_at(server.uri());
        let t0 = t0_ms / 1000;
        let step = step_ms / 1000;
        let end = t0 + (MAX_LIMIT as i64 + 2) * step;
        let bars = b
            .candles(&sym(), Timeframe::H1, range(t0, end))
            .await
            .unwrap();

        assert_eq!(bars.len(), MAX_LIMIT + 2);
        assert_eq!(bars[0].ts_open.timestamp(), t0, "oldest first");
        assert_eq!(
            bars.last().unwrap().ts_open.timestamp(),
            t0 + (MAX_LIMIT as i64 + 1) * step
        );
    }

    /// An empty array is a valid "no data in this window" page — the walk stops
    /// cleanly and returns no bars, not an error.
    #[tokio::test]
    async fn candles_treats_an_empty_page_as_no_data() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([])))
            .mount(&server)
            .await;
        let b = binance_at(server.uri());
        let t0 = 1_704_067_200;
        let bars = b
            .candles(&sym(), Timeframe::H1, range(t0, t0 + 3600))
            .await
            .unwrap();
        assert!(bars.is_empty());
    }

    /// HTTP 429 maps to the retryable rate-limit error, keying backoff.
    #[tokio::test]
    async fn candles_maps_429_to_rate_limited() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(429))
            .mount(&server)
            .await;
        let b = binance_at(server.uri());
        let t0 = 1_704_067_200;
        let err = b
            .candles(&sym(), Timeframe::H1, range(t0, t0 + 3600))
            .await
            .unwrap_err();
        assert!(matches!(err, Error::VenueRateLimited), "got {err:?}");
    }

    /// Binance signals an IP ban with HTTP 418 ("I'm a teapot") — like 429, it is
    /// a rate-limit condition, not a generic rejection.
    #[tokio::test]
    async fn candles_maps_418_ban_to_rate_limited() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(418))
            .mount(&server)
            .await;
        let b = binance_at(server.uri());
        let t0 = 1_704_067_200;
        let err = b
            .candles(&sym(), Timeframe::H1, range(t0, t0 + 3600))
            .await
            .unwrap_err();
        assert!(matches!(err, Error::VenueRateLimited), "got {err:?}");
    }

    /// A bad symbol is HTTP 400 with a `{code,msg}` body; it surfaces as a
    /// rejection carrying the venue's status and body.
    #[tokio::test]
    async fn candles_maps_400_to_a_rejection_with_body() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(
                ResponseTemplate::new(400)
                    .set_body_string(r#"{"code":-1121,"msg":"Invalid symbol."}"#),
            )
            .mount(&server)
            .await;
        let b = binance_at(server.uri());
        let t0 = 1_704_067_200;
        let err = b
            .candles(&sym(), Timeframe::H1, range(t0, t0 + 3600))
            .await
            .unwrap_err();
        match err {
            Error::VenueRejected { status, body } => {
                assert_eq!(status, 400);
                assert!(body.contains("Invalid symbol"), "body carried: {body}");
            }
            other => panic!("expected VenueRejected, got {other:?}"),
        }
    }

    /// Unparseable JSON is surfaced as an error, never silently treated as an
    /// empty backfill.
    #[tokio::test]
    async fn candles_rejects_malformed_json() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_string("this is not json"))
            .mount(&server)
            .await;
        let b = binance_at(server.uri());
        let t0 = 1_704_067_200;
        assert!(b
            .candles(&sym(), Timeframe::H1, range(t0, t0 + 3600))
            .await
            .is_err());
    }
}
