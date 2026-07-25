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

        // Timed so a slow venue shows up as latency + a WARN, not just a stall.
        let resp = crate::observability::timed_call("coinbase", "candles", async {
            self.http.get(&url).send().await
        })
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
        // Parse the page as an array of raw values, then convert each row
        // independently: a single structurally-bad row (wrong arity, or a null
        // field) is DROPPED, not fatal — matching binance/kraken/massive, which
        // keep the good rows in a page rather than aborting the whole backfill on
        // one malformed entry.
        let rows: Vec<serde_json::Value> = resp
            .json()
            .await
            .map_err(|e| Error::VenueUnavailable(format!("malformed candle JSON: {e}")))?;

        Ok(rows
            .iter()
            .filter_map(|row| row_to_bar(symbol, tf, &parse_candle_row(row)?))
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
    /// many requests. See [`candle_pages`] for the window arithmetic.
    async fn candles(&self, symbol: &Symbol, tf: Timeframe, range: TimeRange) -> Result<Vec<Bar>> {
        self.ensure_supported(tf)?;

        let mut out: Vec<Bar> = Vec::new();
        for (start, end) in candle_pages(range, tf) {
            let mut chunk = self.fetch_window(symbol, tf, start, end).await?;
            out.append(&mut chunk);
        }

        // Oldest-first, de-duplicated, clamped: overlapping windows and venue
        // quirks both produce repeats.
        out.sort_by_key(|b| b.ts_open);
        out.dedup_by_key(|b| b.ts_open);
        out.retain(|b| range.contains(b.ts_open));
        Ok(out)
    }
}

/// The `[start, end]` request windows that cover `range`, each spanning at most
/// `MAX_CANDLES_PER_REQUEST` candles.
///
/// Coinbase's candles endpoint treats `[start, end]` **inclusively** and rejects
/// (HTTP 400) any request spanning more than 300 candles. A naive `300 * step`
/// window asks for 301 bucket boundaries (`cursor` … `cursor + 300*step`
/// inclusive) and 400s, aborting the whole backfill — so each window spans
/// `299` steps (= 300 candles). Windows are contiguous and non-overlapping: the
/// next starts one step past the previous window's inclusive end. The final
/// window is clamped to `range.end`.
fn candle_pages(range: TimeRange, tf: Timeframe) -> Vec<(DateTime<Utc>, DateTime<Utc>)> {
    let step = chrono::Duration::seconds(tf.seconds());
    let span = chrono::Duration::seconds(tf.seconds() * (MAX_CANDLES_PER_REQUEST - 1));
    let mut pages = Vec::new();
    let mut cursor = tf.bucket_start(range.start);
    while cursor < range.end {
        let end = std::cmp::min(cursor + span, range.end);
        pages.push((cursor, end));
        // Advance one step past the inclusive end so the next window neither
        // repeats the last bucket nor skips one. Always advances (step > 0), so
        // an empty venue response cannot loop forever.
        cursor = end + step;
    }
    pages
}

/// Parse one raw candle row into `[time, low, high, open, close, volume]`,
/// returning `None` for a structurally-bad row — wrong arity, or a null /
/// non-numeric field — so a single bad entry is dropped rather than aborting the
/// whole page (the same drop-not-abort contract binance/kraken/massive follow).
fn parse_candle_row(row: &serde_json::Value) -> Option<[f64; 6]> {
    let nums: Vec<f64> = row
        .as_array()?
        .iter()
        .map(|v| v.as_f64())
        .collect::<Option<_>>()?;
    nums.try_into().ok()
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
    fn a_structurally_bad_row_is_dropped_not_fatal() {
        use serde_json::json;
        // A well-formed row parses; a short row, an over-long row, a null field,
        // and a non-numeric field each parse to None (dropped) rather than
        // aborting — so one bad entry in a page never loses the good rows.
        assert!(
            parse_candle_row(&json!([1_704_117_600, 90.0, 110.0, 100.0, 105.0, 3.5])).is_some()
        );
        assert!(
            parse_candle_row(&json!([1, 2, 3, 4, 5])).is_none(),
            "wrong arity (short)"
        );
        assert!(
            parse_candle_row(&json!([1, 2, 3, 4, 5, 6, 7])).is_none(),
            "wrong arity (long)"
        );
        assert!(
            parse_candle_row(&json!([1, 2, 3, 4, null, 6])).is_none(),
            "null field"
        );
        assert!(
            parse_candle_row(&json!([1, 2, 3, 4, "x", 6])).is_none(),
            "non-numeric field"
        );
        assert!(parse_candle_row(&json!({})).is_none(), "not an array");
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

    fn range(from: i64, to: i64) -> TimeRange {
        TimeRange::new(
            Utc.timestamp_opt(from, 0).unwrap(),
            Utc.timestamp_opt(to, 0).unwrap(),
        )
        .unwrap()
    }

    /// Coinbase caps a request at 300 candles over an INCLUSIVE [start,end]. Each
    /// page must therefore span at most 299 steps (= 300 buckets); a 300-step
    /// span asks for 301 and the venue 400s the whole backfill.
    #[test]
    fn candle_pages_never_exceed_the_300_candle_cap() {
        let step = Timeframe::H1.seconds(); // 3600
                                            // Two full pages plus a bit: 700 hourly buckets.
        let start = 1_704_117_600;
        let r = range(start, start + 700 * step);
        let pages = candle_pages(r, Timeframe::H1);

        for (s, e) in &pages {
            let candles = (e.timestamp() - s.timestamp()) / step + 1; // inclusive
            assert!(
                candles <= MAX_CANDLES_PER_REQUEST,
                "page {s}..{e} spans {candles} candles, over the 300 cap"
            );
        }
        assert!(pages.len() >= 3, "700 buckets need at least 3 pages of 300");
    }

    /// Pages are contiguous and gap-free: the next window starts exactly one step
    /// after the previous window's inclusive end, so no bucket is skipped or
    /// double-counted (before dedup).
    #[test]
    fn candle_pages_are_contiguous_and_gap_free() {
        let step = Timeframe::H1.seconds();
        let start = 1_704_117_600;
        let r = range(start, start + 700 * step);
        let pages = candle_pages(r, Timeframe::H1);

        // First page starts at the bucket containing range.start.
        assert_eq!(pages[0].0.timestamp(), start);
        // Each subsequent page starts one step after the prior page's end.
        for w in pages.windows(2) {
            assert_eq!(
                w[1].0.timestamp(),
                w[0].1.timestamp() + step,
                "windows must be contiguous with no gap or overlap"
            );
        }
        // The last page is clamped to range.end.
        assert_eq!(pages.last().unwrap().1.timestamp(), start + 700 * step);
    }

    /// A range smaller than one page yields a single clamped window.
    #[test]
    fn a_sub_page_range_is_one_window() {
        let step = Timeframe::H1.seconds();
        let start = 1_704_117_600;
        let r = range(start, start + 5 * step);
        let pages = candle_pages(r, Timeframe::H1);
        assert_eq!(pages.len(), 1);
        assert_eq!(
            pages[0],
            (
                Utc.timestamp_opt(start, 0).unwrap(),
                Utc.timestamp_opt(start + 5 * step, 0).unwrap(),
            )
        );
    }

    // --- networked paths, against an API-doc-shaped mock (wiremock) ------------
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    /// The documented Coinbase Exchange candles response is a JSON array of
    /// `[time, low, high, open, close, volume]` rows, newest-first. `candles`
    /// must parse it, order oldest-first, and clamp to the requested range.
    #[tokio::test]
    async fn candles_parses_a_documented_response_oldest_first() {
        let server = MockServer::start().await;
        let step = Timeframe::H1.seconds();
        let t0 = 1_704_117_600;
        // Two hourly rows, newest-first as the venue returns them.
        let body = serde_json::json!([
            [t0 + step, 101.0, 111.0, 105.0, 108.0, 2.0],
            [t0, 90.0, 110.0, 100.0, 105.0, 3.5],
        ]);
        Mock::given(method("GET"))
            .and(path("/products/BTC-USD/candles"))
            .and(query_param("granularity", step.to_string()))
            .respond_with(ResponseTemplate::new(200).set_body_json(&body))
            .mount(&server)
            .await;

        let cb = Coinbase::new().with_base(server.uri());
        let bars = cb
            .candles(&sym(), Timeframe::H1, range(t0, t0 + 2 * step))
            .await
            .unwrap();

        assert_eq!(bars.len(), 2);
        assert_eq!(bars[0].ts_open.timestamp(), t0, "oldest first");
        assert_eq!(bars[1].ts_open.timestamp(), t0 + step);
        assert_eq!(bars[0].close, Price(Decimal::from(105)));
    }

    /// HTTP 429 maps to the dedicated rate-limit error, not a generic failure —
    /// backfill retry/backoff keys off it.
    #[tokio::test]
    async fn candles_maps_429_to_rate_limited() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(429))
            .mount(&server)
            .await;

        let cb = Coinbase::new().with_base(server.uri());
        let t0 = 1_704_117_600;
        let err = cb
            .candles(&sym(), Timeframe::H1, range(t0, t0 + 3600))
            .await
            .unwrap_err();
        assert!(matches!(err, Error::VenueRateLimited), "got {err:?}");
    }

    /// A non-success, non-429 status is a rejection carrying the venue's body.
    #[tokio::test]
    async fn candles_maps_400_to_a_rejection_with_body() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(400).set_body_string("granularity too small"))
            .mount(&server)
            .await;

        let cb = Coinbase::new().with_base(server.uri());
        let t0 = 1_704_117_600;
        let err = cb
            .candles(&sym(), Timeframe::H1, range(t0, t0 + 3600))
            .await
            .unwrap_err();
        match err {
            Error::VenueRejected { status, body } => {
                assert_eq!(status, 400);
                assert!(body.contains("granularity"), "body carried: {body}");
            }
            other => panic!("expected VenueRejected, got {other:?}"),
        }
    }

    /// Malformed JSON (not the documented array shape) is surfaced as an error,
    /// never silently treated as an empty result.
    #[tokio::test]
    async fn candles_rejects_malformed_json() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_string("{\"not\":\"an array\"}"))
            .mount(&server)
            .await;

        let cb = Coinbase::new().with_base(server.uri());
        let t0 = 1_704_117_600;
        assert!(cb
            .candles(&sym(), Timeframe::H1, range(t0, t0 + 3600))
            .await
            .is_err());
    }
}
