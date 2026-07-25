//! Kraken adapter — historical OHLC candles.
//!
//! The second venue, and its job is to disagree with Coinbase so the
//! `DataSource` port has to earn its name. Every place it differs is a place
//! the abstraction was previously free to be secretly Coinbase-shaped:
//!
//! - **Bitcoin is `XBT`, not `BTC`.** Kraken predates the `BTC` ticker and
//!   never switched. The engine's `Symbol` stays `BTC-USD`; the translation
//!   lives here and nowhere else.
//! - **No 6-hour candle.** Kraken offers a 4-hour bar instead, which the engine
//!   has no `Timeframe` for — so `supported_timeframes` genuinely differs.
//! - **Errors arrive as HTTP 200.** A bad request returns a success status with
//!   a populated `error` array in the body. Code that trusts the status code
//!   would read a Kraken failure as an empty-but-fine response.
//! - **Row order is OHLC, not the Coinbase LHOC.** `[time, open, high, low,
//!   close, vwap, volume, count]`. Getting it wrong is silent.

use async_trait::async_trait;
use chrono::{TimeZone, Utc};
use rust_decimal::Decimal;
use serde_json::Value;

use crate::core::{
    Bar, Error, MarketDataLevel, Price, Quantity, Result, Symbol, TimeRange, Timeframe, Venue,
};
use crate::plugins::sdk::managed::{CandleSource, SourceMeta};
use crate::plugins::sdk::Context;

const BASE: &str = "https://api.kraken.com";

pub struct Kraken {
    http: reqwest::Client,
    base: String,
}

impl Default for Kraken {
    fn default() -> Self {
        Self::new()
    }
}

impl Kraken {
    pub fn new() -> Self {
        let http = crate::net::http_client(crate::net::Profile::Venue);
        Kraken {
            http,
            base: BASE.to_string(),
        }
    }

    /// Point at a mock server, for tests.
    pub fn with_base(mut self, base: impl Into<String>) -> Self {
        self.base = base.into();
        self
    }

    async fn fetch_since(
        &self,
        symbol: &Symbol,
        tf: Timeframe,
        since: i64,
    ) -> Result<(Vec<Bar>, Option<i64>)> {
        let interval = interval_minutes(tf).ok_or_else(|| Error::UnsupportedTimeframe {
            venue: Venue::Kraken.to_string(),
            timeframe: tf.to_string(),
        })?;
        let url = format!(
            "{}/0/public/OHLC?pair={}&interval={}&since={}",
            self.base,
            to_kraken_pair(symbol),
            interval,
            since,
        );

        let resp = self
            .http
            .get(&url)
            .send()
            .await
            .map_err(|e| Error::VenueUnavailable(e.to_string()))?;

        // Kraken usually answers 200 even for application errors, but transport
        // and gateway failures still show up as status codes — handle both.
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

        let body: Value = resp
            .json()
            .await
            .map_err(|e| Error::VenueUnavailable(format!("malformed OHLC JSON: {e}")))?;
        parse_ohlc(&body, symbol, tf)
    }
}

#[async_trait]
impl CandleSource for Kraken {
    /// No `H6`: Kraken's next step above one hour is four hours, which the
    /// engine has no timeframe for. This is the concrete reason the menu is a
    /// per-venue declaration and not a shared constant.
    fn meta(&self) -> SourceMeta {
        SourceMeta {
            venue: Venue::Kraken,
            name: "kraken",
            timeframes: &[
                Timeframe::M1,
                Timeframe::M5,
                Timeframe::M15,
                Timeframe::H1,
                Timeframe::D1,
            ],
        }
    }

    /// L1 + L2 via the websocket book feed (`kraken_ws::stream_book`) — a full
    /// depth book serves both the top of book and the aggregated depth.
    fn levels(&self) -> &'static [MarketDataLevel] {
        &[MarketDataLevel::L1, MarketDataLevel::L2]
    }

    /// Fetch every bar in `range`, walking Kraken's `since` cursor.
    ///
    /// Unlike Coinbase's explicit `[start, end]` window, Kraken takes only a
    /// `since` and returns up to 720 candles at or after it, plus a `last`
    /// cursor for the next page. Pagination therefore advances by `last` and
    /// stops when the cursor fails to progress (the venue has no newer data) or
    /// crosses `range.end`.
    async fn fetch(
        &self,
        _cx: &Context,
        symbol: &Symbol,
        tf: Timeframe,
        range: TimeRange,
    ) -> Result<Vec<Bar>> {
        let mut out: Vec<Bar> = Vec::new();
        let mut since = tf.bucket_start(range.start).timestamp();
        let end = range.end.timestamp();

        loop {
            let (bars, last) = self.fetch_since(symbol, tf, since).await?;
            let empty = bars.is_empty();
            out.extend(bars);

            // Stop on no data, on a cursor that did not advance (else we would
            // refetch the same page forever), or once past the requested end.
            match last {
                Some(next) if next > since && !empty => {
                    since = next;
                    if next >= end {
                        break;
                    }
                }
                _ => break,
            }
        }

        // Raw rows: the wrapper sorts, dedupes, clamps, and drops malformed.
        Ok(out)
    }
}

/// Map the engine's timeframe onto Kraken's interval-in-minutes.
///
/// `None` is not a bug — it is Kraken declaring it does not offer that bar.
/// `H6` maps to nothing, which is exactly why it is absent from
/// `supported_timeframes`.
fn interval_minutes(tf: Timeframe) -> Option<i64> {
    match tf {
        Timeframe::M1 => Some(1),
        Timeframe::M5 => Some(5),
        Timeframe::M15 => Some(15),
        Timeframe::H1 => Some(60),
        Timeframe::H6 => None,
        Timeframe::D1 => Some(1440),
    }
}

/// Translate `BTC-USD` into Kraken's `XBTUSD`.
///
/// Only the base leg is remapped, and only where Kraken's ticker diverges. The
/// quote is passed through — Kraken's request endpoint accepts the common
/// aliases even though its *response* keys the data under a canonical name like
/// `XXBTZUSD`, which is why `parse_ohlc` reads the value by position, not by
/// looking for a key it computed here.
fn to_kraken_pair(symbol: &Symbol) -> String {
    let s = symbol.as_str();
    let (base, quote) = s.split_once('-').unwrap_or((s, ""));
    format!("{}{quote}", kraken_base(base))
}

/// Map the engine's base-asset ticker onto Kraken's vocabulary.
///
/// The one divergence is Bitcoin: Kraken predates the `BTC` ticker and never
/// switched, so `BTC` becomes `XBT`; every other base passes through. Shared with
/// the live websocket adapter ([`super::kraken_ws`]) so the REST and streaming
/// paths translate the base leg identically instead of each keeping its own copy.
pub(crate) fn kraken_base(base: &str) -> &str {
    match base {
        "BTC" => "XBT",
        other => other,
    }
}

/// Parse a Kraken OHLC response body.
///
/// Pulled out of the async path so the venue's quirks — the error envelope, the
/// unpredictable result key, the string-encoded prices, the OHLC column order —
/// are all tested without a network.
fn parse_ohlc(body: &Value, symbol: &Symbol, tf: Timeframe) -> Result<(Vec<Bar>, Option<i64>)> {
    // THE error check that a status-code-only port would skip. Kraken reports
    // "Unknown asset pair" or "Rate limit exceeded" here, with HTTP 200.
    if let Some(errors) = body.get("error").and_then(|e| e.as_array()) {
        if !errors.is_empty() {
            let msg = errors
                .iter()
                .filter_map(|e| e.as_str())
                .collect::<Vec<_>>()
                .join("; ");
            if msg.contains("Rate limit") {
                return Err(Error::VenueRateLimited);
            }
            return Err(Error::VenueRejected {
                status: 200,
                body: msg,
            });
        }
    }

    let result = body
        .get("result")
        .and_then(|r| r.as_object())
        .ok_or_else(|| Error::VenueUnavailable("OHLC response has no result object".into()))?;

    // `result` holds one pair key plus a `last` cursor. Read the candle array
    // by finding the non-`last` entry rather than by the key we sent — the
    // venue answers under a canonical name we did not compute.
    let candles = result
        .iter()
        .find(|(k, _)| k.as_str() != "last")
        .and_then(|(_, v)| v.as_array());

    let last = result.get("last").and_then(|v| v.as_i64());

    let Some(candles) = candles else {
        // A valid, empty page — no data for this window, not an error.
        return Ok((Vec::new(), last));
    };

    let bars = candles
        .iter()
        .filter_map(|row| row.as_array().and_then(|r| row_to_bar(symbol, tf, r)))
        .collect();
    Ok((bars, last))
}

/// One Kraken candle row into a [`Bar`], or `None` if malformed.
///
/// Row shape is `[time, open, high, low, close, vwap, volume, count]` — OHLC,
/// where Coinbase is LHOC. Prices arrive as JSON *strings*, parsed exactly
/// through `Decimal` so no `f64` ever touches the money path.
fn row_to_bar(symbol: &Symbol, tf: Timeframe, row: &[Value]) -> Option<Bar> {
    if row.len() < 7 {
        return None;
    }
    let ts = row[0].as_i64()?;
    // Kraken encodes prices as strings; parse straight to Decimal, never via f64.
    let dec = |i: usize| -> Option<Decimal> { row.get(i)?.as_str()?.parse::<Decimal>().ok() };

    let ts_open = Utc.timestamp_opt(ts, 0).single()?;
    let bar = Bar::new(
        Venue::Kraken,
        symbol.clone(),
        tf,
        ts_open,
        Price(dec(1)?),    // open
        Price(dec(2)?),    // high
        Price(dec(3)?),    // low
        Price(dec(4)?),    // close
        Quantity(dec(6)?), // volume (index 5 is vwap, skipped)
    );
    bar.is_well_formed().then_some(bar)
}

#[cfg(test)]
mod tests {
    // The wrapper is what implements the port; the trait must be in scope to
    // call it.
    use crate::plugins::ingress::data_source::source::DataSource;

    /// Build the adapter EXACTLY as production does — wrapped by the SDK — so
    /// these tests exercise the same retry/contract/instrumentation path the
    /// engine uses, not a bare inner struct nothing runs.
    fn kraken_at(uri: String) -> crate::plugins::sdk::managed::Managed<Kraken> {
        crate::plugins::sdk::managed::Managed::new(
            Kraken::new().with_base(uri),
            crate::net::Profile::Venue,
        )
        // No waiting in unit tests: a transient failure should surface at once.
        .with_retry(crate::plugins::sdk::managed::Retry {
            attempts: 0,
            base: std::time::Duration::from_millis(1),
            max: std::time::Duration::from_millis(1),
        })
    }

    use super::*;
    use rust_decimal_macros::dec;
    use serde_json::json;

    fn sym() -> Symbol {
        Symbol::new("BTC-USD").unwrap()
    }

    #[test]
    fn btc_is_translated_to_kraken_xbt() {
        assert_eq!(to_kraken_pair(&sym()), "XBTUSD");
        assert_eq!(
            to_kraken_pair(&Symbol::new("ETH-USD").unwrap()),
            "ETHUSD",
            "only the diverging base is remapped"
        );
    }

    #[test]
    fn kraken_does_not_offer_a_six_hour_candle() {
        assert_eq!(interval_minutes(Timeframe::H6), None);
        assert_eq!(interval_minutes(Timeframe::H1), Some(60));
        assert_eq!(interval_minutes(Timeframe::D1), Some(1440));
    }

    /// Kraken's row is OHLC — the opposite of Coinbase's LHOC. This pins it.
    #[test]
    fn row_order_is_ohlc_not_coinbase_lhoc() {
        // [time, open, high, low, close, vwap, volume, count]
        let row = vec![
            json!(1_704_117_600i64),
            json!("2.0"), // open
            json!("9.0"), // high
            json!("1.0"), // low
            json!("8.0"), // close
            json!("5.0"), // vwap (ignored)
            json!("3.5"), // volume
            json!(42),    // count
        ];
        let bar = row_to_bar(&sym(), Timeframe::H1, &row).unwrap();
        assert_eq!(bar.open, Price(dec!(2)));
        assert_eq!(bar.high, Price(dec!(9)));
        assert_eq!(bar.low, Price(dec!(1)));
        assert_eq!(bar.close, Price(dec!(8)));
        assert_eq!(bar.volume, Quantity(dec!(3.5)));
    }

    #[test]
    fn row_carries_both_timestamps_and_the_kraken_venue() {
        let row = vec![
            json!(1_704_117_600i64),
            json!("100"),
            json!("110"),
            json!("90"),
            json!("105"),
            json!("100"),
            json!("1"),
            json!(1),
        ];
        let bar = row_to_bar(&sym(), Timeframe::H1, &row).unwrap();
        assert_eq!(bar.venue, Venue::Kraken);
        assert_eq!(bar.ts_open.timestamp(), 1_704_117_600);
        assert_eq!(bar.ts_close.timestamp(), 1_704_117_600 + 3_600);
    }

    #[test]
    fn a_full_response_parses_into_bars_and_a_cursor() {
        let body = json!({
            "error": [],
            "result": {
                "XXBTZUSD": [
                    [1_704_117_600i64, "100", "110", "90", "105", "100", "1.0", 5],
                    [1_704_121_200i64, "105", "115", "95", "110", "105", "2.0", 7],
                ],
                "last": 1_704_121_200i64
            }
        });
        let (bars, last) = parse_ohlc(&body, &sym(), Timeframe::H1).unwrap();
        assert_eq!(bars.len(), 2);
        assert_eq!(bars[0].close, Price(dec!(105)));
        assert_eq!(last, Some(1_704_121_200));
    }

    /// THE difference from Coinbase: an error delivered under HTTP 200.
    #[test]
    fn a_populated_error_array_is_an_error_despite_http_200() {
        let body = json!({
            "error": ["EQuery:Unknown asset pair"],
            "result": {}
        });
        let err = parse_ohlc(&body, &sym(), Timeframe::H1).expect_err("must be an error");
        assert_eq!(err.code(), "VENUE.REJECTED");
        assert!(err.to_string().contains("Unknown asset pair"), "{err}");
    }

    #[test]
    fn a_rate_limit_error_maps_to_the_retryable_variant() {
        let body = json!({
            "error": ["EAPI:Rate limit exceeded"],
            "result": {}
        });
        let err = parse_ohlc(&body, &sym(), Timeframe::H1).unwrap_err();
        assert_eq!(err.code(), "VENUE.RATE_LIMITED");
        assert!(err.retryable(), "a rate limit is worth retrying");
    }

    #[test]
    fn an_empty_result_is_a_valid_empty_page() {
        let body = json!({ "error": [], "result": { "last": 1_704_117_600i64 } });
        let (bars, last) = parse_ohlc(&body, &sym(), Timeframe::H1).unwrap();
        assert!(bars.is_empty());
        assert_eq!(last, Some(1_704_117_600));
    }

    #[test]
    fn a_malformed_candle_row_is_dropped() {
        // high (1) below low (9) — structurally impossible.
        let body = json!({
            "error": [],
            "result": {
                "XXBTZUSD": [[1_704_117_600i64, "2", "1", "9", "8", "5", "1", 1]],
                "last": 1_704_117_600i64
            }
        });
        let (bars, _) = parse_ohlc(&body, &sym(), Timeframe::H1).unwrap();
        assert!(
            bars.is_empty(),
            "the impossible bar is dropped at the boundary"
        );
    }

    #[test]
    fn a_row_with_a_non_numeric_price_is_dropped() {
        let row = vec![
            json!(1_704_117_600i64),
            json!("not_a_number"),
            json!("110"),
            json!("90"),
            json!("105"),
            json!("100"),
            json!("1"),
            json!(1),
        ];
        assert!(row_to_bar(&sym(), Timeframe::H1, &row).is_none());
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

    /// The documented `/0/public/OHLC` body is `{"error":[],"result":{"<pair>":
    /// [[time,o,h,l,c,vwap,volume,count],...],"last":...}}`. `candles` must parse
    /// it under the canonical result key, order oldest-first, and clamp to range.
    #[tokio::test]
    async fn candles_parses_a_documented_ohlc_response_oldest_first() {
        let server = MockServer::start().await;
        let t0 = 1_704_117_600i64;
        let step = Timeframe::H1.seconds();
        let body = json!({
            "error": [],
            "result": {
                "XXBTZUSD": [
                    [t0, "100", "110", "90", "105", "100", "1.0", 5],
                    [t0 + step, "105", "115", "95", "110", "105", "2.0", 7],
                ],
                // `last` at/after the requested end stops the walk after one page.
                "last": t0 + 2 * step
            }
        });
        Mock::given(method("GET"))
            .and(path("/0/public/OHLC"))
            .and(query_param("pair", "XBTUSD"))
            .and(query_param("interval", "60"))
            .respond_with(ResponseTemplate::new(200).set_body_json(&body))
            .mount(&server)
            .await;

        let k = kraken_at(server.uri());
        let bars = k
            .candles(&sym(), Timeframe::H1, range(t0, t0 + 2 * step))
            .await
            .unwrap();
        assert_eq!(bars.len(), 2);
        assert_eq!(bars[0].ts_open.timestamp(), t0, "oldest first");
        assert_eq!(bars[1].ts_open.timestamp(), t0 + step);
        assert_eq!(bars[0].close, Price(dec!(105)));
        assert_eq!(bars[0].volume, Quantity(dec!(1.0)));
    }

    /// Kraken paginates by an opaque `since` cursor: each page returns a `last`
    /// to feed the next request. The walk advances until `last` fails to move.
    #[tokio::test]
    async fn candles_walks_the_since_cursor_across_pages() {
        let server = MockServer::start().await;
        let t0 = 1_704_117_600i64;
        let step = Timeframe::H1.seconds();
        let s2 = t0 + 2 * step;

        // Page 1: since=t0 → two bars, cursor advances to s2 (still before end).
        Mock::given(method("GET"))
            .and(path("/0/public/OHLC"))
            .and(query_param("since", t0.to_string()))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "error": [],
                "result": {
                    "XXBTZUSD": [
                        [t0, "100", "110", "90", "105", "100", "1.0", 5],
                        [t0 + step, "105", "115", "95", "110", "105", "2.0", 7],
                    ],
                    "last": s2
                }
            })))
            .mount(&server)
            .await;
        // Page 2: since=s2 → one bar, and `last` does NOT advance, ending the walk.
        Mock::given(method("GET"))
            .and(path("/0/public/OHLC"))
            .and(query_param("since", s2.to_string()))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "error": [],
                "result": {
                    "XXBTZUSD": [
                        [s2, "110", "120", "100", "115", "110", "3.0", 9],
                    ],
                    "last": s2
                }
            })))
            .mount(&server)
            .await;

        let k = kraken_at(server.uri());
        let bars = k
            .candles(&sym(), Timeframe::H1, range(t0, t0 + 4 * step))
            .await
            .unwrap();
        assert_eq!(bars.len(), 3, "both pages, de-duplicated");
        assert_eq!(bars[0].ts_open.timestamp(), t0);
        assert_eq!(bars[2].ts_open.timestamp(), s2);
    }

    /// THE Kraken quirk end-to-end: a populated `error` array is a failure even
    /// though the HTTP status is 200. A status-only port would read it as empty.
    #[tokio::test]
    async fn candles_surfaces_an_http_200_error_envelope() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "error": ["EQuery:Unknown asset pair"],
                "result": {}
            })))
            .mount(&server)
            .await;
        let k = kraken_at(server.uri());
        let t0 = 1_704_117_600i64;
        let err = k
            .candles(&sym(), Timeframe::H1, range(t0, t0 + 3600))
            .await
            .unwrap_err();
        assert_eq!(err.code(), "VENUE.REJECTED");
        assert!(err.to_string().contains("Unknown asset pair"), "{err}");
    }

    /// A transport/gateway 429 still arrives as an HTTP status; it maps to the
    /// retryable rate-limit error.
    #[tokio::test]
    async fn candles_maps_a_429_status_to_rate_limited() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(429))
            .mount(&server)
            .await;
        let k = kraken_at(server.uri());
        let t0 = 1_704_117_600i64;
        let err = k
            .candles(&sym(), Timeframe::H1, range(t0, t0 + 3600))
            .await
            .unwrap_err();
        assert!(matches!(err, Error::VenueRateLimited), "got {err:?}");
    }

    /// A non-2xx transport status carries the venue's body as a rejection.
    #[tokio::test]
    async fn candles_maps_a_5xx_status_to_a_rejection_with_body() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(502).set_body_string("bad gateway"))
            .mount(&server)
            .await;
        let k = kraken_at(server.uri());
        let t0 = 1_704_117_600i64;
        let err = k
            .candles(&sym(), Timeframe::H1, range(t0, t0 + 3600))
            .await
            .unwrap_err();
        match err {
            Error::VenueRejected { status, body } => {
                assert_eq!(status, 502);
                assert!(body.contains("bad gateway"), "body carried: {body}");
            }
            other => panic!("expected VenueRejected, got {other:?}"),
        }
    }

    /// Unparseable JSON is an error, never a silent empty page.
    #[tokio::test]
    async fn candles_rejects_malformed_json() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_string("<html>not json</html>"))
            .mount(&server)
            .await;
        let k = kraken_at(server.uri());
        let t0 = 1_704_117_600i64;
        assert!(k
            .candles(&sym(), Timeframe::H1, range(t0, t0 + 3600))
            .await
            .is_err());
    }
}
