//! **The plugin SDK** — write a plugin, not boilerplate.
//!
//! Every plugin needs the same non-obvious things: a bounded HTTP client, a
//! bounded websocket connect, latency/outcome metrics, a log span, and the
//! boundary rules its port contract promises. Before this module each adapter
//! provided them itself, so the system's guarantees were only as good as each
//! author's memory — and the audits found the predictable result: three clients
//! with no timeout, nine websocket connects with no handshake bound, and two
//! candle parsers that skipped the malformed-bar filter their own trait
//! documents as mandatory.
//!
//! The SDK moves those from *convention* to *structure*:
//!
//! | Concern | Without the SDK | With it |
//! |---|---|---|
//! | Timeouts | remember `.timeout()` per client | [`Context::http`] — unbounded is unconstructable |
//! | WS handshake | bare `connect_async`, no bound | [`Context::ws_connect`] |
//! | Latency + outcome metrics | hand-rolled per call | [`Context::timed`] |
//! | Auth vs retryable failure | per-adapter classification | done in the connector |
//! | Bar boundary contract | copy-pasted sort/dedup/clamp, filter often missing | [`finalize_bars`] |
//! | Testing resilience | mock a venue by hand | [`testkit`] |
//!
//! An author implements only what is genuinely venue-specific: build a request,
//! parse a response. Everything else is inherited.
//!
//! ```no_run
//! # use quant::plugins::sdk::{Context, finalize_bars};
//! # use quant::core::{Result, Symbol, Timeframe, TimeRange, Venue, Bar};
//! # async fn example(cx: &Context, symbol: &Symbol, tf: Timeframe, range: TimeRange)
//! # -> Result<Vec<Bar>> {
//! // Bounded client, instrumented call, contract-enforced output.
//! let body: serde_json::Value = cx
//!     .timed("candles", cx.http().get("https://api.example.com/candles").send())
//!     .await?
//!     .json()
//!     .await
//!     .map_err(quant::core::Error::from_reqwest)?;
//! let raw: Vec<Bar> = parse(body);
//! Ok(finalize_bars(raw, range))
//! # }
//! # fn parse(_v: serde_json::Value) -> Vec<Bar> { Vec::new() }
//! ```

pub mod managed;
pub mod testkit;

use crate::core::{Bar, Result, TimeRange};
use crate::net::Profile;

/// What a plugin is handed: everything cross-cutting, pre-wired.
///
/// Cheap to clone (the HTTP client is internally reference-counted), so a
/// plugin can keep one per connection or share one.
#[derive(Clone)]
pub struct Context {
    /// A stable, low-cardinality name for this plugin — the label on its
    /// metrics and the field on its log lines.
    name: &'static str,
    http: reqwest::Client,
}

impl Context {
    /// Build a context for a plugin, with the connection profile its work
    /// implies (a venue REST adapter is [`Profile::Venue`], a notifier
    /// [`Profile::Egress`], and so on).
    pub fn new(name: &'static str, profile: Profile) -> Context {
        Context {
            name,
            http: crate::net::http_client(profile),
        }
    }

    /// This plugin's name (its metric/log label).
    pub fn name(&self) -> &'static str {
        self.name
    }

    /// A bounded, instrumented HTTP client. There is no unbounded alternative
    /// reachable from here.
    pub fn http(&self) -> &reqwest::Client {
        &self.http
    }

    /// Connect a websocket with a bounded handshake, reported under this
    /// plugin's name. A 401/403 is classified as a non-retryable auth failure
    /// rather than a retryable outage.
    pub async fn ws_connect<R>(
        &self,
        request: R,
    ) -> Result<
        tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
    >
    where
        R: tokio_tungstenite::tungstenite::client::IntoClientRequest + Unpin,
    {
        crate::net::ws_connect(request, self.name).await
    }

    /// Run one outbound call with latency + outcome recorded and a slow call
    /// logged. `op` is a short, bounded label (`candles`, `book`, `notify`).
    ///
    /// This is the whole instrumentation story for a plugin: wrap the request
    /// future and the metrics, the timeout classification, and the slow-call
    /// warning all follow.
    pub async fn timed<T, E, F>(&self, op: &'static str, fut: F) -> std::result::Result<T, E>
    where
        F: std::future::Future<Output = std::result::Result<T, E>>,
        E: std::fmt::Display,
    {
        crate::observability::timed_call(self.name, op, fut).await
    }

    /// A log span carrying this plugin's identity, so every line a plugin emits
    /// inside it is attributable without repeating the name.
    pub fn span(&self) -> tracing::Span {
        tracing::info_span!("plugin", name = self.name)
    }
}

/// Apply the **bar boundary contract** every [`DataSource`] promises but each
/// used to re-implement: oldest-first, de-duplicated by `ts_open`, clamped to
/// the requested range, and — the step adapters kept forgetting — malformed
/// bars dropped.
///
/// [`DataSource`]: crate::plugins::ingress::data_source::DataSource
///
/// Dropping malformed bars is not tidiness: `Bar::is_well_formed` rejects
/// non-positive prices and impossible high/low ordering, and a `low = 0` bar
/// that reaches the catalogue will later mark a position at zero. Two shipped
/// adapters skipped that filter; routing every adapter through this function
/// makes skipping it impossible.
///
/// Returns the count of dropped rows via [`finalize_bars_reporting`] when a
/// caller wants to log or count them.
pub fn finalize_bars(raw: Vec<Bar>, range: TimeRange) -> Vec<Bar> {
    finalize_bars_reporting(raw, range).0
}

/// [`finalize_bars`], also reporting how many rows were dropped as malformed —
/// so an adapter can surface a venue that is returning garbage instead of
/// silently thinning the series.
pub fn finalize_bars_reporting(mut raw: Vec<Bar>, range: TimeRange) -> (Vec<Bar>, usize) {
    let before = raw.len();
    // Malformed first: a bad row must never survive to be deduped against a
    // good one with the same timestamp.
    raw.retain(|b| b.is_well_formed());
    let malformed = before - raw.len();
    raw.sort_by_key(|b| b.ts_open);
    raw.dedup_by_key(|b| b.ts_open);
    raw.retain(|b| range.contains(b.ts_open));
    (raw, malformed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{Price, Quantity, Symbol, Timeframe, Venue};
    use chrono::{DateTime, Utc};
    use rust_decimal_macros::dec;

    fn at(ts: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(ts, 0).unwrap()
    }

    fn bar(ts: i64, low: rust_decimal::Decimal) -> Bar {
        Bar {
            ts_open: at(ts),
            ts_close: at(ts + 3600),
            open: Price(dec!(100)),
            high: Price(dec!(110)),
            low: Price(low),
            close: Price(dec!(105)),
            volume: Quantity(dec!(1)),
            symbol: Symbol::new("BTC-USD").unwrap(),
            venue: Venue::Coinbase,
            timeframe: Timeframe::H1,
        }
    }

    fn range(a: i64, b: i64) -> TimeRange {
        TimeRange::new(at(a), at(b)).unwrap()
    }

    /// The contract in one place: malformed dropped, oldest-first, deduped,
    /// clamped. Each clause used to be re-implemented per adapter — and the
    /// malformed clause was the one that got skipped.
    #[test]
    fn finalize_applies_the_whole_bar_contract() {
        let raw = vec![
            bar(3_000, dec!(90)), // in range, later
            bar(1_000, dec!(90)), // in range, earlier
            bar(1_000, dec!(90)), // duplicate ts_open
            bar(2_000, dec!(0)),  // MALFORMED: low = 0 would mark a position at zero
            bar(9_000, dec!(90)), // outside the range
        ];
        let (out, malformed) = finalize_bars_reporting(raw, range(1_000, 5_000));
        let ts: Vec<i64> = out.iter().map(|b| b.ts_open.timestamp()).collect();
        assert_eq!(ts, vec![1_000, 3_000], "sorted, deduped, clamped");
        assert_eq!(malformed, 1, "the zero-low bar was reported, not hidden");
        assert!(out.iter().all(|b| b.is_well_formed()));
    }

    /// A malformed row must not survive by being deduped against a good one at
    /// the same timestamp — hence filtering BEFORE dedup.
    #[test]
    fn a_malformed_duplicate_cannot_displace_a_good_bar() {
        let raw = vec![bar(1_000, dec!(0)), bar(1_000, dec!(90))];
        let out = finalize_bars(raw, range(0, 5_000));
        assert_eq!(out.len(), 1);
        assert!(
            out[0].is_well_formed(),
            "the good bar survived, not the bad one"
        );
    }

    #[test]
    fn a_context_is_bounded_and_labelled() {
        let cx = Context::new("test-venue", Profile::Venue);
        assert_eq!(cx.name(), "test-venue");
        // The client came from the shared factory, so it carries the bounds;
        // there is no constructor here that could produce an unbounded one.
        let _ = cx.http();
    }
}
