//! Polymarket — CLOB prediction-market adapter (keyless, read-only).
//!
//! **Candle-serving, unlike Kalshi.** Polymarket's public CLOB exposes a
//! historical *price series* per market token — a single probability price
//! (0..1) per timestamp — via `prices-history`. That is genuinely a candle
//! source, so this adapter implements [`DataSource::candles`] rather than
//! refusing them the way the book-first [`super::kalshi::Kalshi`] does.
//!
//! A probability series has no OHLC spread: each point is one price, so it maps
//! to a *degenerate* bar with `open == high == low == close` and zero volume —
//! the honest mapping, rather than inventing a spread the venue never reported.
//!
//! One adapter serves both Polymarket entities ([`Venue::PolymarketUs`] and
//! [`Venue::PolymarketIntl`]); the venue is stored and reported back on every
//! bar. Keyless: the public CLOB read endpoints take no auth headers.
//!
//! See docs/planning/prediction-markets.md.

use async_trait::async_trait;
use chrono::{TimeZone, Utc};
use rust_decimal::prelude::FromPrimitive;
use rust_decimal::Decimal;
use serde::Deserialize;

use crate::core::{
    Bar, Error, MarketDataLevel, Price, Quantity, Result, Symbol, TimeRange, Timeframe, Venue,
};
use crate::plugins::sdk::managed::{CandleSource, SourceMeta};
use crate::plugins::sdk::Context;

const BASE: &str = "https://clob.polymarket.com";

/// One `{ "t": <unix secs>, "p": <price 0..1> }` point from `prices-history`.
#[derive(Debug, Clone, Deserialize)]
struct HistPoint {
    /// Unix seconds — the bucket start.
    t: i64,
    /// Probability price in `0..1`.
    p: f64,
}

/// The documented `prices-history` envelope: `{ "history": [ ... ] }`.
#[derive(Debug, Clone, Deserialize)]
struct HistResponse {
    history: Vec<HistPoint>,
}

/// The Polymarket CLOB adapter, for either Polymarket entity.
pub struct Polymarket {
    http: reqwest::Client,
    base: String,
    venue: Venue,
}

impl Default for Polymarket {
    /// Defaults to the US entity — callers that care pass a venue via [`new`].
    ///
    /// [`new`]: Polymarket::new
    fn default() -> Self {
        Self::new(Venue::PolymarketUs)
    }
}

impl Polymarket {
    pub fn new(venue: Venue) -> Self {
        let http = crate::net::http_client(crate::net::Profile::Venue);
        Polymarket {
            http,
            base: BASE.to_string(),
            venue,
        }
    }

    /// Point at a mock server, for tests.
    pub fn with_base(mut self, base: impl Into<String>) -> Self {
        self.base = base.into();
        self
    }
}

#[async_trait]
impl CandleSource for Polymarket {
    /// Polymarket's `fidelity` is a bucket size in minutes, so only whole-minute
    /// timeframes are offered — minute, hour, and day.
    fn meta(&self) -> SourceMeta {
        SourceMeta {
            // Dynamic: one adapter serves both the US and International entities.
            venue: self.venue,
            name: "polymarket",
            timeframes: &[Timeframe::M1, Timeframe::H1, Timeframe::D1],
        }
    }

    /// L1 + L2: the public CLOB market websocket streams a live order book (see
    /// [`super::polymarket_ws`]), from which top-of-book (L1) collapses.
    fn levels(&self) -> &'static [MarketDataLevel] {
        &[MarketDataLevel::L1, MarketDataLevel::L2]
    }

    /// Fetch the probability series for `symbol` over `range`.
    ///
    /// `prices-history` takes the whole `[startTs, endTs]` window in one request
    /// (no venue-side page cap to work around), returns points oldest-first, and
    /// each `{t,p}` becomes a degenerate single-price bar. The result is sorted
    /// oldest-first, de-duplicated by `ts_open`, clamped to `range`, and stripped
    /// of malformed bars — the same post-conditions every adapter honours.
    async fn fetch(
        &self,
        _cx: &Context,
        symbol: &Symbol,
        tf: Timeframe,
        range: TimeRange,
    ) -> Result<Vec<Bar>> {
        let token = token_id(symbol)?;

        let url = format!(
            "{}/prices-history?market={}&startTs={}&endTs={}&fidelity={}",
            self.base,
            token,
            range.start.timestamp(),
            range.end.timestamp(),
            tf.seconds() / 60,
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

        let parsed: HistResponse = resp
            .json()
            .await
            .map_err(|e| Error::VenueUnavailable(format!("malformed prices-history JSON: {e}")))?;

        let mut out = history_to_bars(self.venue, symbol, tf, &parsed.history);
        out.retain(|b| range.contains(b.ts_open));
        Ok(out)
    }
}

/// Extract the Polymarket token_id from a `PM-<token_id>` [`Symbol`].
///
/// The token_id is everything after the first `-` (token_ids are long decimal
/// strings and never contain a `-`). A symbol with no `-` or an empty token part
/// is [`Error::VenueUnavailable`], naming the expected form.
pub(super) fn token_id(symbol: &Symbol) -> Result<&str> {
    match symbol.as_str().split_once('-') {
        Some((_, token)) if !token.is_empty() => Ok(token),
        _ => Err(Error::VenueUnavailable(format!(
            "{}: expected a Polymarket symbol of the form PM-<token_id>",
            symbol.as_str()
        ))),
    }
}

/// Map a `prices-history` series into bars: oldest-first, de-duplicated by
/// `ts_open`, malformed rows dropped. Pure — no network, no range clamp.
fn history_to_bars(venue: Venue, symbol: &Symbol, tf: Timeframe, rows: &[HistPoint]) -> Vec<Bar> {
    let mut bars: Vec<Bar> = rows
        .iter()
        .filter_map(|pt| point_to_bar(venue, symbol, tf, pt))
        .collect();
    bars.sort_by_key(|b| b.ts_open);
    bars.dedup_by_key(|b| b.ts_open);
    bars
}

/// Convert one `{t, p}` point into a degenerate single-price [`Bar`], or `None`
/// if malformed. A Polymarket price is a probability in `(0, 1]`; a value `> 1`
/// (or `<= 0`, caught by `Bar::is_well_formed`'s `low > 0`) is a venue glitch or
/// a mis-parsed field and is dropped, not marked at an impossible probability.
fn point_to_bar(venue: Venue, symbol: &Symbol, tf: Timeframe, pt: &HistPoint) -> Option<Bar> {
    let ts_open = Utc.timestamp_opt(pt.t, 0).single()?;
    if pt.p > 1.0 {
        return None;
    }
    // A probability series has no spread: one price is open = high = low = close,
    // and there is no traded volume in a price snapshot.
    let price = Price(Decimal::from_f64(pt.p)?);

    let bar = Bar::new(
        venue,
        symbol.clone(),
        tf,
        ts_open,
        price,
        price,
        price,
        price,
        Quantity(Decimal::ZERO),
    );

    // Drop malformed rows at the boundary — a p <= 0 point violates `low > 0`.
    bar.is_well_formed().then_some(bar)
}

#[cfg(test)]
mod tests {
    // The wrapper implements the port; the trait must be in scope to call it.
    use crate::plugins::ingress::data_source::source::DataSource;

    /// Build the adapter EXACTLY as production does — wrapped by the SDK.
    fn polymarket_at(uri: String) -> crate::plugins::sdk::managed::Managed<Polymarket> {
        crate::plugins::sdk::managed::Managed::new(
            Polymarket::new(Venue::PolymarketUs).with_base(uri),
            crate::net::Profile::Venue,
        )
        .with_retry(crate::plugins::sdk::managed::Retry {
            attempts: 0,
            base: std::time::Duration::from_millis(1),
            max: std::time::Duration::from_millis(1),
        })
    }

    use super::*;

    /// A realistic long-decimal Polymarket token_id.
    const TOKEN: &str =
        "71321045679252212594626385532706912750332728571942532289631379312455583992563";

    fn sym() -> Symbol {
        Symbol::new(format!("PM-{TOKEN}")).unwrap()
    }

    fn range(from: i64, to: i64) -> TimeRange {
        TimeRange::new(
            Utc.timestamp_opt(from, 0).unwrap(),
            Utc.timestamp_opt(to, 0).unwrap(),
        )
        .unwrap()
    }

    // -- pure: token_id extraction ------------------------------------------

    #[test]
    fn token_id_is_everything_after_the_first_dash() {
        let s = Symbol::new("PM-123").unwrap();
        assert_eq!(token_id(&s).unwrap(), "123");
    }

    #[test]
    fn token_id_preserves_a_long_decimal_id() {
        assert_eq!(token_id(&sym()).unwrap(), TOKEN);
    }

    /// A symbol with no token part is refused, naming the expected `PM-<token_id>`
    /// form. `Symbol::new` forbids an empty side, so the guard is exercised on a
    /// hand-built value that reaches the function without a usable token.
    #[test]
    fn token_id_rejects_a_symbol_with_no_token() {
        // `Symbol` is a validated newtype; round-trip a `PM-x` symbol through
        // serde to fabricate the degenerate `NODASH` identifier the guard must
        // reject — proving the error path fires rather than panicking.
        let no_dash: Symbol = serde_json::from_str("\"NODASH\"").unwrap();
        let err = token_id(&no_dash).unwrap_err();
        assert_eq!(err.code(), "VENUE.UNAVAILABLE");
        assert!(
            err.to_string().contains("PM-<token_id>"),
            "names the expected form: {err}"
        );
    }

    // -- pure: point/history mapping ----------------------------------------

    #[test]
    fn a_point_becomes_a_degenerate_single_price_bar() {
        let pt = HistPoint {
            t: 1_704_117_600,
            p: 0.62,
        };
        let bar = point_to_bar(Venue::PolymarketUs, &sym(), Timeframe::H1, &pt).unwrap();

        assert_eq!(bar.venue, Venue::PolymarketUs);
        assert_eq!(bar.ts_open.timestamp(), 1_704_117_600);
        assert_eq!(bar.ts_close.timestamp(), 1_704_117_600 + 3_600);
        // open = high = low = close = p, volume = 0 — no spread in a probability.
        let p = Price(Decimal::from_f64(0.62).unwrap());
        assert_eq!(bar.open, p);
        assert_eq!(bar.high, p);
        assert_eq!(bar.low, p);
        assert_eq!(bar.close, p);
        assert_eq!(bar.volume, Quantity(Decimal::ZERO));
    }

    #[test]
    fn history_to_bars_orders_oldest_first_and_drops_non_positive_prices() {
        let t0 = 1_704_117_600;
        let step = Timeframe::H1.seconds();
        // Newest-first, with a p <= 0 point that must be dropped.
        let rows = vec![
            HistPoint {
                t: t0 + step,
                p: 0.70,
            },
            HistPoint { t: t0, p: 0.65 },
            HistPoint {
                t: t0 + 2 * step,
                p: 0.0,
            }, // malformed: p <= 0
        ];
        let bars = history_to_bars(Venue::PolymarketIntl, &sym(), Timeframe::H1, &rows);

        assert_eq!(bars.len(), 2, "the p<=0 point is dropped");
        assert_eq!(bars[0].ts_open.timestamp(), t0, "oldest first");
        assert_eq!(bars[1].ts_open.timestamp(), t0 + step);
        assert_eq!(bars[0].venue, Venue::PolymarketIntl);
    }

    #[test]
    fn a_probability_above_one_is_dropped() {
        // Prices are probabilities in (0, 1]; a p > 1 (venue glitch) must not be
        // marked at an impossible probability.
        let rows = vec![
            HistPoint {
                t: 1_704_117_600,
                p: 0.5,
            },
            HistPoint {
                t: 1_704_121_200,
                p: 1.5,
            }, // out of range
        ];
        let bars = history_to_bars(Venue::PolymarketUs, &sym(), Timeframe::H1, &rows);
        assert_eq!(bars.len(), 1, "the p>1 point is dropped");
        assert_eq!(bars[0].close, Price(Decimal::from_f64(0.5).unwrap()));
    }

    // -- ensure_supported ----------------------------------------------------

    #[tokio::test]
    async fn candles_reject_an_unsupported_timeframe() {
        // The guard lives in the wrapper now — assert it through the same path.
        let pm = polymarket_at("http://127.0.0.1:1".into());
        // M5 is not in the minute/hour/day menu.
        let err = pm
            .candles(
                &sym(),
                Timeframe::M5,
                range(1_704_117_600, 1_704_117_600 + 3_600),
            )
            .await
            .unwrap_err();
        assert_eq!(err.code(), "VALIDATION.UNSUPPORTED_TIMEFRAME");
        assert!(
            err.to_string().contains("polymarket_us"),
            "names the venue: {err}"
        );
    }

    // -- networked paths, against an API-doc-shaped mock (wiremock) ----------
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    /// The documented `prices-history` response is `{"history":[{t,p},...]}`,
    /// oldest-first. `candles` must parse it into degenerate bars, keep them
    /// oldest-first, and clamp to the requested range.
    #[tokio::test]
    async fn candles_parses_a_documented_response_oldest_first_and_clamps() {
        let server = MockServer::start().await;
        let t0 = 1_704_117_600;
        let step = Timeframe::H1.seconds();
        let body = serde_json::json!({
            "history": [
                { "t": t0, "p": 0.61 },
                { "t": t0 + step, "p": 0.64 },
                // Outside the [t0, t0 + 2*step) range — must be clamped away.
                { "t": t0 + 2 * step, "p": 0.66 },
            ]
        });
        Mock::given(method("GET"))
            .and(path("/prices-history"))
            .and(query_param("fidelity", "60"))
            .respond_with(ResponseTemplate::new(200).set_body_json(&body))
            .mount(&server)
            .await;

        let pm = polymarket_at(server.uri());
        let bars = pm
            .candles(&sym(), Timeframe::H1, range(t0, t0 + 2 * step))
            .await
            .unwrap();

        assert_eq!(bars.len(), 2, "the out-of-range point is clamped");
        assert_eq!(bars[0].ts_open.timestamp(), t0, "oldest first");
        assert_eq!(bars[1].ts_open.timestamp(), t0 + step);
        assert_eq!(bars[0].close, Price(Decimal::from_f64(0.61).unwrap()));
        assert_eq!(bars[0].venue, Venue::PolymarketUs);
    }

    /// HTTP 429 maps to the dedicated rate-limit error.
    #[tokio::test]
    async fn candles_map_429_to_rate_limited() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(429))
            .mount(&server)
            .await;

        let pm = crate::plugins::sdk::managed::Managed::new(
            Polymarket::new(Venue::PolymarketIntl).with_base(server.uri()),
            crate::net::Profile::Venue,
        );
        let t0 = 1_704_117_600;
        let err = pm
            .candles(&sym(), Timeframe::H1, range(t0, t0 + 3_600))
            .await
            .unwrap_err();
        assert!(matches!(err, Error::VenueRateLimited), "got {err:?}");
    }

    /// A non-success, non-429 status is a rejection carrying the venue's body.
    #[tokio::test]
    async fn candles_map_4xx_to_a_rejection_with_body() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(400).set_body_string("unknown market"))
            .mount(&server)
            .await;

        let pm = polymarket_at(server.uri());
        let t0 = 1_704_117_600;
        let err = pm
            .candles(&sym(), Timeframe::H1, range(t0, t0 + 3_600))
            .await
            .unwrap_err();
        match err {
            Error::VenueRejected { status, body } => {
                assert_eq!(status, 400);
                assert!(body.contains("unknown market"), "body carried: {body}");
            }
            other => panic!("expected VenueRejected, got {other:?}"),
        }
    }

    /// Malformed JSON (not the documented envelope) is surfaced as an error,
    /// never silently treated as an empty result.
    #[tokio::test]
    async fn candles_reject_malformed_json() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_string("[\"not an object\"]"))
            .mount(&server)
            .await;

        let pm = polymarket_at(server.uri());
        let t0 = 1_704_117_600;
        assert!(pm
            .candles(&sym(), Timeframe::H1, range(t0, t0 + 3_600))
            .await
            .is_err());
    }
}
