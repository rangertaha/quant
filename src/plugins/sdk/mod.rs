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

/// Map a venue's HTTP response onto the engine's error taxonomy, or hand it
/// back for parsing.
///
/// Every adapter used to re-implement this, and the small differences mattered:
/// a status the engine should treat as *transient* (and therefore retry) versus
/// one it must not. Doing it once means [`managed::is_transient`] classifies
/// every venue consistently.
///
/// - **429**, and **418** (some venues' "you are banned for now") → `VenueRateLimited`
/// - **401/403** → a named `VENUE.AUTH_FAILED`, which is permanent, not retryable
/// - any other non-2xx → `VenueRejected` carrying the venue's own body, which is
///   usually the only explanation of what was wrong with the request
/// - 2xx → the response, unread, for the caller to parse
pub async fn ok_or_venue_error(resp: reqwest::Response) -> Result<reqwest::Response> {
    let status = resp.status().as_u16();
    if status == 429 || status == 418 {
        return Err(crate::core::Error::VenueRateLimited);
    }
    // Massive already classified these; folding it in here upgrades every
    // adapter. An auth failure is permanent — naming it stops it being read as
    // a generic rejection and keeps `is_transient` correct.
    if status == 401 || status == 403 {
        return Err(crate::core::Error::Other(anyhow::anyhow!(
            "VENUE.AUTH_FAILED: venue rejected the credentials (HTTP {status})"
        )));
    }
    if !resp.status().is_success() {
        // The body is the venue's explanation; losing it turns a fixable
        // request error into a bare status code.
        let body = resp.text().await.unwrap_or_default();
        return Err(crate::core::Error::VenueRejected { status, body });
    }
    Ok(resp)
}

/// Read a JSON body, reporting a parse failure as a named venue error.
///
/// `what` names the payload (`"candle JSON"`), so a malformed response says
/// which one — a bare serde message does not.
pub async fn json_body<T: serde::de::DeserializeOwned>(
    resp: reqwest::Response,
    what: &str,
) -> Result<T> {
    resp.json::<T>()
        .await
        .map_err(|e| crate::core::Error::VenueUnavailable(format!("malformed {what}: {e}")))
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

/// One page of a venue walk: the rows it yielded and where to continue.
pub struct Page<C> {
    pub rows: Vec<Bar>,
    /// The next cursor, or `None` when the venue has no more data.
    pub next: Option<C>,
}

/// How many pages a single walk may fetch before stopping.
///
/// Kraken's `since` walk had no cap at all: a venue that keeps handing back an
/// advancing cursor would loop until the process died. A bound turns that into
/// a reported truncation.
pub const MAX_PAGES: usize = 10_000;

/// Drive a cursor-paginated venue walk.
///
/// Every adapter hand-rolled this loop, and each carried its own version of the
/// same two guards — "stop if the cursor did not advance" (or refetch the same
/// page forever) and "stop once past the requested end". One of them also
/// forgot the page cap entirely.
///
/// `keep` filters rows AS THEY ARRIVE rather than accumulating everything and
/// filtering at the end: on a long backfill that is the difference between
/// holding one page and holding the whole range, and it lets the walk stop as
/// soon as a page runs past what was asked for.
///
/// Stops when: the venue reports no next cursor, the cursor fails to advance,
/// a page yields nothing, `stop_after` says the walk has passed the range, or
/// [`MAX_PAGES`] is reached (logged — a truncated backfill must never look
/// like a complete one).
pub async fn paginate<C, F, Fut, K, S>(
    venue: &str,
    start: C,
    mut fetch: F,
    keep: K,
    stop_after: S,
) -> Result<Vec<Bar>>
where
    C: Copy + PartialOrd + std::fmt::Debug,
    F: FnMut(C) -> Fut,
    Fut: std::future::Future<Output = Result<Page<C>>>,
    K: Fn(&Bar) -> bool,
    S: Fn(C) -> bool,
{
    let mut cursor = start;
    let mut out: Vec<Bar> = Vec::new();
    for page_no in 0..MAX_PAGES {
        let page = fetch(cursor).await?;
        let empty = page.rows.is_empty();
        // Filter during the walk, not after it.
        out.extend(page.rows.into_iter().filter(&keep));
        match page.next {
            // The cursor MUST advance; otherwise the same page repeats forever.
            Some(next) if next > cursor && !empty => {
                cursor = next;
                if stop_after(next) {
                    return Ok(out);
                }
            }
            _ => return Ok(out),
        }
        if page_no + 1 == MAX_PAGES {
            tracing::warn!(
                venue,
                pages = MAX_PAGES,
                ?cursor,
                "PLUGIN.PAGE_CAP: stopped at the page cap — the result is TRUNCATED"
            );
        }
    }
    Ok(out)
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

    /// One mapping for every venue: the status classes an adapter used to
    /// re-implement, including the auth case only ONE adapter had.
    #[tokio::test]
    async fn the_shared_mapping_classifies_every_status_class() {
        use crate::core::Error;
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        async fn hit(status: u16, body: &str) -> Result<reqwest::Response> {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .respond_with(ResponseTemplate::new(status).set_body_string(body))
                .mount(&server)
                .await;
            let resp = crate::net::http_client(Profile::Venue)
                .get(server.uri())
                .send()
                .await
                .unwrap();
            ok_or_venue_error(resp).await
        }

        // Rate limits are TRANSIENT — the wrapper retries these.
        assert!(matches!(hit(429, "").await, Err(Error::VenueRateLimited)));
        assert!(
            matches!(hit(418, "").await, Err(Error::VenueRateLimited)),
            "418 is a venue ban-for-now, not a teapot"
        );
        // Auth is PERMANENT and named, so it is never retried.
        match hit(401, "").await {
            Err(Error::Other(e)) => assert!(e.to_string().contains("VENUE.AUTH_FAILED")),
            other => panic!("expected a named auth failure, got {other:?}"),
        }
        // Any other non-2xx carries the venue's own explanation.
        match hit(400, "bad granularity").await {
            Err(Error::VenueRejected { status, body }) => {
                assert_eq!(status, 400);
                assert!(body.contains("granularity"), "the venue's words survive");
            }
            other => panic!("expected a rejection, got {other:?}"),
        }
        // 2xx passes through unread for the caller to parse.
        assert!(hit(200, "{}").await.is_ok());
        // And the transient/permanent split matches what the wrapper retries.
        assert!(managed::is_transient(&Error::VenueRateLimited));
        assert!(!managed::is_transient(&Error::VenueRejected {
            status: 400,
            body: String::new()
        }));
    }

    /// The walk's guards are the point: a cursor that does not advance must not
    /// loop forever, rows are filtered AS THEY ARRIVE, and the walk stops as
    /// soon as it passes what was asked for.
    #[tokio::test]
    async fn the_paginator_advances_filters_and_stops() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        // 1. A normal walk: three pages, filtered to the requested range.
        let calls = AtomicUsize::new(0);
        let out = paginate(
            "test",
            0i64,
            |cursor| {
                calls.fetch_add(1, Ordering::SeqCst);
                async move {
                    Ok(Page {
                        rows: vec![bar(cursor * 1_000 + 1_000, dec!(90))],
                        next: Some(cursor + 1),
                    })
                }
            },
            |b| b.ts_open.timestamp() <= 2_000, // the filter
            |c| c >= 3,                         // stop once past the range
        )
        .await
        .unwrap();
        assert_eq!(
            calls.load(Ordering::SeqCst),
            3,
            "stopped as soon as it passed"
        );
        assert_eq!(
            out.iter()
                .map(|b| b.ts_open.timestamp())
                .collect::<Vec<_>>(),
            vec![1_000, 2_000],
            "the third page's row was filtered out during the walk"
        );

        // 2. A cursor that does NOT advance must terminate, not spin forever.
        let calls = AtomicUsize::new(0);
        let out = paginate(
            "stuck",
            0i64,
            |_| {
                calls.fetch_add(1, Ordering::SeqCst);
                async move {
                    Ok(Page {
                        rows: vec![bar(1_000, dec!(90))],
                        next: Some(0), // same cursor — a venue bug
                    })
                }
            },
            |_| true,
            |_| false,
        )
        .await
        .unwrap();
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "refused to refetch the same page"
        );
        assert_eq!(out.len(), 1, "kept what that page did yield");

        // 3. An empty page ends the walk (the venue has no more data).
        let out = paginate(
            "empty",
            0i64,
            |_| async move {
                Ok(Page {
                    rows: Vec::new(),
                    next: Some(1),
                })
            },
            |_| true,
            |_| false,
        )
        .await
        .unwrap();
        assert!(out.is_empty());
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
