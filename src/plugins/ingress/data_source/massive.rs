//! Massive adapter — a non-venue market-data provider, three access modes.
//!
//! Massive (the aggregates API formerly branded Polygon) is the first source
//! that is a *provider*, not an exchange: it has no order book to trade against,
//! which makes it the sharpest test of the `DataSource` port — a data source
//! with no `Broker` attached, exactly the separation the port exists to allow.
//!
//! It offers three ways in:
//!
//! - **REST** — `/v2/aggs/...` historical aggregates, the `DataSource::candles`
//!   path. Requires `MASSIVE_API_KEY`. This is the mode `quant backfill --venue
//!   massive` uses today.
//! - **Flat files** — day-partitioned gzipped CSV of aggregates for bulk history,
//!   parsed by [`bars_from_flat_gz`]. No per-request rate limit; the intended way
//!   to load years without 50k-row REST pagination. **The parser is built and
//!   tested but not yet wired to a CLI ingest path** — a follow-up (there is no
//!   `--from-flat-file` flag).
//! - **Realtime websocket** — live trades, in [`super::massive_ws`].
//!
//! Where it disagrees with the exchanges:
//!
//! - **Prefixed, dashless tickers.** `BTC-USD` is `X:BTCUSD` (the `X:` marks a
//!   crypto pair). The engine keeps `BTC-USD`; the translation lives here.
//! - **Keyed, not keyless.** Unlike Coinbase/Kraken/Binance market data, Massive
//!   needs an API key; a missing one fails at submission, named, not mid-fetch.
//! - **Numeric OHLCV, millisecond `t`.** Aggregates carry JSON *numbers* (not the
//!   exchange convention of strings) and a millisecond window-start.

use std::io::Read;

use async_trait::async_trait;
use chrono::DateTime;
use flate2::read::GzDecoder;
use rust_decimal::Decimal;
use serde_json::Value;

use crate::core::{Bar, Error, Price, Quantity, Result, Symbol, TimeRange, Timeframe, Venue};
use crate::plugins::sdk::managed::{CandleSource, SourceMeta};
use crate::plugins::sdk::Context;

const BASE: &str = "https://api.polygon.io";
const MAX_LIMIT: usize = 50_000;

pub struct Massive {
    http: reqwest::Client,
    base: String,
    key: Option<String>,
}

impl Default for Massive {
    fn default() -> Self {
        Self::new()
    }
}

impl Massive {
    pub fn new() -> Self {
        let http = crate::net::http_client(crate::net::Profile::Bulk);
        Massive {
            http,
            base: BASE.to_string(),
            key: std::env::var("MASSIVE_API_KEY").ok(),
        }
    }

    /// Point at a mock server, for tests.
    pub fn with_base(mut self, base: impl Into<String>) -> Self {
        self.base = base.into();
        self
    }

    fn key(&self) -> Result<&str> {
        self.key.as_deref().ok_or_else(|| {
            Error::Other(anyhow::anyhow!(
                "VENUE.AUTH_FAILED: set MASSIVE_API_KEY — Massive requires an API key"
            ))
        })
    }

    /// One aggregates page over `[from_ms, to_ms]`.
    async fn fetch_page(
        &self,
        symbol: &Symbol,
        tf: Timeframe,
        from_ms: i64,
        to_ms: i64,
    ) -> Result<(Vec<Bar>, usize)> {
        let (mult, span) = aggregate_span(tf);
        let url = format!(
            "{}/v2/aggs/ticker/{}/range/{}/{}/{}/{}?adjusted=true&sort=asc&limit={}",
            self.base,
            to_massive_ticker(symbol),
            mult,
            span,
            from_ms,
            to_ms,
            MAX_LIMIT,
        );

        let resp = self
            .http
            .get(&url)
            .bearer_auth(self.key()?)
            .send()
            .await
            .map_err(|e| Error::VenueUnavailable(e.to_string()))?;

        let status = resp.status();
        if status.as_u16() == 429 {
            return Err(Error::VenueRateLimited);
        }
        if status.as_u16() == 401 || status.as_u16() == 403 {
            return Err(Error::Other(anyhow::anyhow!(
                "VENUE.AUTH_FAILED: Massive rejected the API key (HTTP {})",
                status.as_u16()
            )));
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
            .map_err(|e| Error::VenueUnavailable(format!("malformed aggregates JSON: {e}")))?;
        // Raw row count drives end-of-data detection (see the Binance adapter):
        // the parsed count would truncate the backfill after one unparseable row.
        let raw_len = body
            .get("results")
            .and_then(Value::as_array)
            .map(|a| a.len())
            .unwrap_or(0);
        Ok((parse_aggregates(&body, symbol, tf), raw_len))
    }
}

#[async_trait]
impl CandleSource for Massive {
    fn meta(&self) -> SourceMeta {
        SourceMeta {
            venue: Venue::Massive,
            name: "massive",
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
                break;
            }
            cursor = next;
        }

        // Raw rows: the wrapper sorts, dedupes, clamps, drops malformed.
        Ok(out)
    }
}

// -- flat files --------------------------------------------------------------

/// Parse a Massive **flat file** — a gzipped CSV of aggregates — into bars.
///
/// The bulk-history path: one gzipped day-file instead of paginated REST, so
/// years load without a rate limit. Columns are addressed by *name* from the
/// header row (`open`, `high`, `low`, `close`, `volume`, `window_start`), not by
/// position, so a reordered or extended export still parses. `window_start` is a
/// nanosecond epoch. A malformed row is dropped, never returned as a zero bar.
pub fn bars_from_flat_gz(reader: impl Read, symbol: &Symbol, tf: Timeframe) -> Result<Vec<Bar>> {
    let mut text = String::new();
    GzDecoder::new(reader)
        .read_to_string(&mut text)
        .map_err(|e| Error::Other(anyhow::anyhow!("massive flat file: {e}")))?;
    parse_flat_csv(&text, symbol, tf)
}

fn parse_flat_csv(text: &str, symbol: &Symbol, tf: Timeframe) -> Result<Vec<Bar>> {
    let mut lines = text.lines();
    let header = lines
        .next()
        .ok_or_else(|| Error::Other(anyhow::anyhow!("massive flat file: empty")))?;
    let cols: Vec<&str> = header.split(',').map(str::trim).collect();
    let col = |name: &str| -> Result<usize> {
        cols.iter()
            .position(|c| *c == name)
            .ok_or_else(|| Error::Other(anyhow::anyhow!("massive flat file: no `{name}` column")))
    };
    let (o, h, l, c, v, ws) = (
        col("open")?,
        col("high")?,
        col("low")?,
        col("close")?,
        col("volume")?,
        col("window_start")?,
    );

    let bars = lines
        .filter_map(|line| {
            let f: Vec<&str> = line.split(',').collect();
            let ns: i64 = f.get(ws)?.trim().parse().ok()?;
            let ts_open = DateTime::from_timestamp_nanos(ns);
            let dec = |i: usize| -> Option<Decimal> { f.get(i)?.trim().parse().ok() };
            Some(Bar::new(
                Venue::Massive,
                symbol.clone(),
                tf,
                ts_open,
                Price(dec(o)?),
                Price(dec(h)?),
                Price(dec(l)?),
                Price(dec(c)?),
                Quantity(dec(v)?),
            ))
        })
        .collect();
    Ok(bars)
}

// -- shared translation ------------------------------------------------------

/// Timeframe → Massive's `(multiplier, timespan)`.
fn aggregate_span(tf: Timeframe) -> (u32, &'static str) {
    match tf {
        Timeframe::M1 => (1, "minute"),
        Timeframe::M5 => (5, "minute"),
        Timeframe::M15 => (15, "minute"),
        Timeframe::H1 => (1, "hour"),
        Timeframe::H6 => (6, "hour"),
        Timeframe::D1 => (1, "day"),
    }
}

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

/// `BTC-USD` → `X:BTCUSD`. The `X:` prefix marks a crypto pair; the dash is
/// dropped and the quote passes through (USD stays USD, unlike Binance's USDT).
/// Shared with the websocket, which subscribes by this ticker.
pub(crate) fn to_massive_ticker(symbol: &Symbol) -> String {
    let s = symbol.as_str();
    let (base, quote) = s.split_once('-').unwrap_or((s, ""));
    format!("X:{base}{quote}").to_uppercase()
}

/// Parse a Massive aggregates response. `results` is an array of objects keyed
/// `t` (ms window-start), `o/h/l/c` (prices), `v` (volume) — JSON numbers.
fn parse_aggregates(body: &Value, symbol: &Symbol, tf: Timeframe) -> Vec<Bar> {
    let Some(rows) = body.get("results").and_then(Value::as_array) else {
        return Vec::new();
    };
    rows.iter()
        .filter_map(|r| {
            let ms = r.get("t")?.as_i64()?;
            let ts_open = DateTime::from_timestamp_millis(ms)?;
            let px = |k: &str| -> Option<Price> {
                Decimal::try_from(r.get(k)?.as_f64()?).ok().map(Price)
            };
            let vol = Decimal::try_from(r.get("v")?.as_f64()?)
                .ok()
                .map(Quantity)?;
            Some(Bar::new(
                Venue::Massive,
                symbol.clone(),
                tf,
                ts_open,
                px("o")?,
                px("h")?,
                px("l")?,
                px("c")?,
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
    fn massive_at(uri: String) -> crate::plugins::sdk::managed::Managed<Massive> {
        // Massive requires an API key; supply a test one (the real `new()`
        // reads it from the environment, which tests must not depend on).
        let inner = Massive {
            http: crate::net::http_client(crate::net::Profile::Venue),
            base: uri,
            key: Some("test-key".into()),
        };
        crate::plugins::sdk::managed::Managed::new(inner, crate::net::Profile::Venue).with_retry(
            crate::plugins::sdk::managed::Retry {
                attempts: 0,
                base: std::time::Duration::from_millis(1),
                max: std::time::Duration::from_millis(1),
            },
        )
    }

    use super::*;
    use flate2::{write::GzEncoder, Compression};
    use rust_decimal_macros::dec;
    use std::io::Write;

    fn sym() -> Symbol {
        Symbol::new("BTC-USD").unwrap()
    }

    // -- translation ---------------------------------------------------------

    #[test]
    fn a_pair_becomes_a_prefixed_dashless_ticker() {
        assert_eq!(to_massive_ticker(&sym()), "X:BTCUSD");
        assert_eq!(
            to_massive_ticker(&Symbol::new("ETH-USD").unwrap()),
            "X:ETHUSD"
        );
    }

    #[test]
    fn every_timeframe_has_a_span_and_a_stride() {
        for &tf in Massive::new().meta().timeframes {
            let (m, s) = aggregate_span(tf);
            assert!(m >= 1 && !s.is_empty());
            assert!(tf_millis(tf) > 0);
        }
    }

    // -- REST aggregates -----------------------------------------------------

    #[test]
    fn aggregates_parse_from_numbers_and_millis() {
        let body: Value = serde_json::from_str(
            r#"{"status":"OK","resultsCount":2,"results":[
                {"t":1704067200000,"o":42000.0,"h":42100.5,"l":41950.0,"c":42080.0,"v":12.5},
                {"t":1704070800000,"o":42080.0,"h":42200.0,"l":42050.0,"c":42150.0,"v":9.1}
            ]}"#,
        )
        .unwrap();
        let bars = parse_aggregates(&body, &sym(), Timeframe::H1);
        assert_eq!(bars.len(), 2);
        assert_eq!(bars[0].venue, Venue::Massive);
        assert_eq!(bars[0].ts_open.timestamp(), 1_704_067_200);
        assert_eq!(bars[0].high, Price(dec!(42100.5)));
        assert_eq!(bars[1].close, Price(dec!(42150.0)));
    }

    #[test]
    fn an_error_envelope_yields_no_bars() {
        let body: Value = serde_json::json!({ "status": "ERROR", "error": "Unknown API Key" });
        assert!(parse_aggregates(&body, &sym(), Timeframe::H1).is_empty());
    }

    #[test]
    fn a_missing_key_fails_before_any_request() {
        // No MASSIVE_API_KEY set in the struct → key() is a named auth error.
        let m = Massive {
            http: reqwest::Client::new(),
            base: BASE.into(),
            key: None,
        };
        let err = m.key().unwrap_err();
        assert!(err.to_string().contains("MASSIVE_API_KEY"));
    }

    // -- flat files ----------------------------------------------------------

    fn gz(s: &str) -> Vec<u8> {
        let mut e = GzEncoder::new(Vec::new(), Compression::default());
        e.write_all(s.as_bytes()).unwrap();
        e.finish().unwrap()
    }

    #[test]
    fn a_flat_gz_file_parses_by_column_name() {
        // Columns deliberately NOT in O/H/L/C/V order, to prove name-addressing.
        let csv = "ticker,window_start,open,high,low,close,volume,transactions\n\
                   X:BTCUSD,1704067200000000000,42000,42100.5,41950,42080,12.5,300\n\
                   X:BTCUSD,1704070800000000000,42080,42200,42050,42150,9.1,270\n";
        let bars = bars_from_flat_gz(gz(csv).as_slice(), &sym(), Timeframe::H1).unwrap();
        assert_eq!(bars.len(), 2);
        // window_start is nanoseconds.
        assert_eq!(bars[0].ts_open.timestamp(), 1_704_067_200);
        assert_eq!(bars[0].open, Price(dec!(42000)));
        assert_eq!(bars[0].volume, Quantity(dec!(12.5)));
        assert_eq!(bars[1].high, Price(dec!(42200)));
    }

    #[test]
    fn a_flat_file_drops_a_malformed_row() {
        let csv = "window_start,open,high,low,close,volume\n\
                   1704067200000000000,42000,42100,41950,42080,12.5\n\
                   1704070800000000000,bad,1,1,1,1\n";
        let bars = bars_from_flat_gz(gz(csv).as_slice(), &sym(), Timeframe::H1).unwrap();
        assert_eq!(bars.len(), 1, "only the well-formed row survives");
    }

    #[test]
    fn a_flat_file_missing_a_required_column_is_an_error() {
        let csv = "window_start,open,high,low,close\n1704067200000000000,1,1,1,1\n"; // no volume
        assert!(bars_from_flat_gz(gz(csv).as_slice(), &sym(), Timeframe::H1).is_err());
    }

    /// A flat file with only a header row is valid and simply yields no bars.
    #[test]
    fn a_flat_file_with_only_a_header_yields_no_bars() {
        let csv = "window_start,open,high,low,close,volume\n";
        let bars = bars_from_flat_gz(gz(csv).as_slice(), &sym(), Timeframe::H1).unwrap();
        assert!(bars.is_empty());
    }

    /// A completely empty file (no header) is an error, not an empty result.
    #[test]
    fn an_empty_flat_file_is_an_error() {
        assert!(bars_from_flat_gz(gz("").as_slice(), &sym(), Timeframe::H1).is_err());
    }

    /// A corrupt gzip stream fails at decompression, surfaced as an error.
    #[test]
    fn a_corrupt_gzip_stream_is_an_error() {
        let bogus: &[u8] = b"this is not a gzip stream";
        assert!(bars_from_flat_gz(bogus, &sym(), Timeframe::H1).is_err());
    }

    // -- networked REST paths, against an API-doc-shaped mock (wiremock) --------
    use chrono::{TimeZone, Utc};
    use wiremock::matchers::{header, method};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn range(from: i64, to: i64) -> TimeRange {
        TimeRange::new(
            Utc.timestamp_opt(from, 0).unwrap(),
            Utc.timestamp_opt(to, 0).unwrap(),
        )
        .unwrap()
    }

    /// The documented aggregates body is `{"results":[{"t":ms,"o","h","l","c",
    /// "v"},...]}` with JSON numbers and a millisecond `t`. `candles` parses it
    /// oldest-first and derives `ts_close` one interval past `t`.
    #[tokio::test]
    async fn candles_parses_documented_aggregates_oldest_first() {
        let server = MockServer::start().await;
        let step_ms = tf_millis(Timeframe::H1);
        let t0_ms = 1_704_067_200_000i64;
        let body = serde_json::json!({
            "status": "OK",
            "resultsCount": 2,
            "results": [
                {"t": t0_ms, "o": 42000.0, "h": 42100.5, "l": 41950.0, "c": 42080.0, "v": 12.5},
                {"t": t0_ms + step_ms, "o": 42080.0, "h": 42200.0, "l": 42050.0, "c": 42150.0, "v": 9.1}
            ]
        });
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_json(&body))
            .mount(&server)
            .await;

        let m = massive_at(server.uri());
        let t0 = t0_ms / 1000;
        let step = step_ms / 1000;
        let bars = m
            .candles(&sym(), Timeframe::H1, range(t0, t0 + 2 * step))
            .await
            .unwrap();
        assert_eq!(bars.len(), 2);
        assert_eq!(bars[0].venue, Venue::Massive);
        assert_eq!(bars[0].ts_open.timestamp(), t0, "oldest first");
        assert_eq!(bars[0].high, Price(dec!(42100.5)));
        assert_eq!(bars[1].close, Price(dec!(42150.0)));
        assert_eq!(bars[0].ts_close.timestamp(), t0 + step);
    }

    /// The API key is sent as an HTTP Bearer token — the mock only responds when
    /// the `Authorization: Bearer <key>` header is present.
    #[tokio::test]
    async fn candles_sends_the_api_key_as_a_bearer_token() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(header("authorization", "Bearer test-key"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "status": "OK",
                "results": [
                    {"t": 1_704_067_200_000i64, "o": 1.0, "h": 2.0, "l": 0.5, "c": 1.5, "v": 3.0}
                ]
            })))
            .mount(&server)
            .await;
        let m = massive_at(server.uri());
        let t0 = 1_704_067_200;
        let bars = m
            .candles(&sym(), Timeframe::H1, range(t0, t0 + 3600))
            .await
            .unwrap();
        assert_eq!(bars.len(), 1);
    }

    /// An empty `results` array is a valid "no data" page — no bars, no error.
    #[tokio::test]
    async fn candles_treats_empty_results_as_no_data() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "status": "OK", "resultsCount": 0, "results": []
            })))
            .mount(&server)
            .await;
        let m = massive_at(server.uri());
        let t0 = 1_704_067_200;
        let bars = m
            .candles(&sym(), Timeframe::H1, range(t0, t0 + 3600))
            .await
            .unwrap();
        assert!(bars.is_empty());
    }

    /// HTTP 429 maps to the retryable rate-limit error.
    #[tokio::test]
    async fn candles_maps_429_to_rate_limited() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(429))
            .mount(&server)
            .await;
        let m = massive_at(server.uri());
        let t0 = 1_704_067_200;
        let err = m
            .candles(&sym(), Timeframe::H1, range(t0, t0 + 3600))
            .await
            .unwrap_err();
        assert!(matches!(err, Error::VenueRateLimited), "got {err:?}");
    }

    /// A rejected key (HTTP 401/403) is a named auth failure, not a generic
    /// rejection — the caller must fix credentials, not retry.
    #[tokio::test]
    async fn candles_maps_401_and_403_to_a_named_auth_failure() {
        for code in [401u16, 403u16] {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .respond_with(ResponseTemplate::new(code))
                .mount(&server)
                .await;
            let m = massive_at(server.uri());
            let t0 = 1_704_067_200;
            let err = m
                .candles(&sym(), Timeframe::H1, range(t0, t0 + 3600))
                .await
                .unwrap_err();
            assert!(
                err.to_string().contains("AUTH_FAILED"),
                "status {code} → {err}"
            );
        }
    }

    /// Any other non-2xx status is a rejection carrying the venue's body.
    #[tokio::test]
    async fn candles_maps_other_non_2xx_to_a_rejection_with_body() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(500).set_body_string("internal error"))
            .mount(&server)
            .await;
        let m = massive_at(server.uri());
        let t0 = 1_704_067_200;
        let err = m
            .candles(&sym(), Timeframe::H1, range(t0, t0 + 3600))
            .await
            .unwrap_err();
        match err {
            Error::VenueRejected { status, body } => {
                assert_eq!(status, 500);
                assert!(body.contains("internal error"), "body carried: {body}");
            }
            other => panic!("expected VenueRejected, got {other:?}"),
        }
    }

    /// Unparseable JSON is an error, never a silent empty backfill.
    #[tokio::test]
    async fn candles_rejects_malformed_json() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_string("not json at all"))
            .mount(&server)
            .await;
        let m = massive_at(server.uri());
        let t0 = 1_704_067_200;
        assert!(m
            .candles(&sym(), Timeframe::H1, range(t0, t0 + 3600))
            .await
            .is_err());
    }

    /// A missing API key fails on the request path with the named auth error,
    /// before any network call is made.
    #[tokio::test]
    async fn candles_without_a_key_fails_named_before_any_request() {
        let m = crate::plugins::sdk::managed::Managed::new(
            Massive {
                http: reqwest::Client::new(),
                base: "http://127.0.0.1:0".into(),
                key: None,
            },
            crate::net::Profile::Venue,
        );
        let t0 = 1_704_067_200;
        let err = m
            .candles(&sym(), Timeframe::H1, range(t0, t0 + 3600))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("MASSIVE_API_KEY"), "{err}");
    }
}
