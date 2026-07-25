//! **Wrapped ports** — the framework owns the hard parts.
//!
//! A plugin author implements the small, venue-specific trait in this module;
//! the wrapper implements the real port. Everything an author previously had to
//! remember — supported-timeframe rejection, retry with backoff on *transient*
//! failures only, the bar boundary contract, malformed-row visibility, latency
//! and outcome metrics — happens in the wrapper, so it cannot be skipped by
//! omission.
//!
//! ```no_run
//! # use quant::plugins::sdk::{Context, managed::{CandleSource, Managed, SourceMeta}};
//! # use quant::core::{Bar, Result, Symbol, TimeRange, Timeframe, Venue};
//! # use quant::net::Profile;
//! struct MyVenue;
//!
//! #[async_trait::async_trait]
//! impl CandleSource for MyVenue {
//!     fn meta(&self) -> SourceMeta {
//!         SourceMeta { venue: Venue::Coinbase, name: "myvenue",
//!                      timeframes: &[Timeframe::H1] }
//!     }
//!     // Return RAW rows. No sorting, no dedup, no validation, no retry,
//!     // no instrumentation — all of that is the wrapper's job.
//!     async fn fetch(&self, _cx: &Context, _s: &Symbol, _tf: Timeframe, _r: TimeRange)
//!         -> Result<Vec<Bar>> { Ok(Vec::new()) }
//! }
//!
//! // ...and it is a full DataSource, correctly:
//! let source = Managed::new(MyVenue, Profile::Venue);
//! ```

use async_trait::async_trait;

use super::{finalize_bars_reporting, Context};
use crate::core::{Bar, Error, MarketDataLevel, Result, Symbol, TimeRange, Timeframe, Venue};
use crate::net::Profile;
use crate::plugins::ingress::data_source::source::DataSource;

/// What a source declares about itself.
#[derive(Debug, Clone)]
pub struct SourceMeta {
    /// The venue its bars carry.
    pub venue: Venue,
    /// A stable, low-cardinality label for metrics and logs.
    pub name: &'static str,
    /// The timeframes this venue actually offers. The wrapper rejects anything
    /// else BEFORE a request goes out.
    pub timeframes: &'static [Timeframe],
}

/// The author-facing half of a market-data plugin: fetch raw rows.
///
/// Deliberately minimal. Everything a correct `DataSource` must also do is
/// supplied by [`Managed`], so the only way to get it wrong is to parse wrongly
/// — which is the one part that genuinely varies per venue.
#[async_trait]
pub trait CandleSource: Send + Sync {
    fn meta(&self) -> SourceMeta;

    /// Fetch the rows for `range`, paginating as the venue requires.
    ///
    /// Return them RAW: unsorted, unfiltered, duplicates and malformed rows
    /// included. The wrapper sorts, dedupes, clamps, drops malformed rows and
    /// reports how many — doing any of that here is redundant, and doing *some*
    /// of it is how adapters used to diverge.
    async fn fetch(
        &self,
        cx: &Context,
        symbol: &Symbol,
        tf: Timeframe,
        range: TimeRange,
    ) -> Result<Vec<Bar>>;

    /// Live depth levels this venue streams. Default none.
    fn levels(&self) -> &'static [MarketDataLevel] {
        &[]
    }
}

/// How the wrapper retries a *transient* failure.
#[derive(Debug, Clone, Copy)]
pub struct Retry {
    /// Attempts after the first. Zero disables retrying.
    pub attempts: u32,
    /// Delay before the first retry; doubles each attempt, capped at `max`.
    pub base: std::time::Duration,
    pub max: std::time::Duration,
}

impl Default for Retry {
    fn default() -> Self {
        Retry {
            attempts: 3,
            base: std::time::Duration::from_millis(250),
            max: std::time::Duration::from_secs(5),
        }
    }
}

/// Whether an error is worth retrying.
///
/// The distinction is the point: a rate limit or a transport blip clears on its
/// own, while a rejected request, an unsupported timeframe, or an auth failure
/// will fail identically forever — retrying those wastes the window and hammers
/// a venue that is already saying no.
pub fn is_transient(e: &Error) -> bool {
    match e {
        Error::VenueRateLimited => true,
        Error::VenueUnavailable(_) => true,
        // A 5xx is the venue's problem and usually passes; a 4xx is ours.
        Error::VenueRejected { status, .. } => *status >= 500,
        // Auth failures are reported as `Other` with a named code; never retry.
        _ => false,
    }
}

/// Wraps a [`CandleSource`] into a full, correct [`DataSource`].
pub struct Managed<S> {
    inner: S,
    cx: Context,
    retry: Retry,
}

impl<S: CandleSource> Managed<S> {
    /// Wrap `inner`, giving it a context under its own name.
    pub fn new(inner: S, profile: Profile) -> Managed<S> {
        let name = inner.meta().name;
        Managed {
            inner,
            cx: Context::new(name, profile),
            retry: Retry::default(),
        }
    }

    /// Override the retry policy (tests use zero attempts to stay fast).
    pub fn with_retry(mut self, retry: Retry) -> Managed<S> {
        self.retry = retry;
        self
    }

    /// The context handed to the inner source — exposed so a plugin's other
    /// entry points (a websocket feed) share one client and one label.
    pub fn context(&self) -> &Context {
        &self.cx
    }
}

#[async_trait]
impl<S: CandleSource> DataSource for Managed<S> {
    fn venue(&self) -> Venue {
        self.inner.meta().venue
    }

    fn supported_timeframes(&self) -> &'static [Timeframe] {
        self.inner.meta().timeframes
    }

    fn supported_levels(&self) -> &'static [MarketDataLevel] {
        self.inner.levels()
    }

    async fn candles(&self, symbol: &Symbol, tf: Timeframe, range: TimeRange) -> Result<Vec<Bar>> {
        // 1. Refuse a timeframe the venue does not serve, before any request.
        self.ensure_supported(tf)?;

        // 2. Fetch, retrying ONLY what can succeed on a retry.
        let meta = self.inner.meta();
        let mut delay = self.retry.base;
        let mut attempt = 0;
        let raw = loop {
            match self
                .cx
                .timed("candles", self.inner.fetch(&self.cx, symbol, tf, range))
                .await
            {
                Ok(rows) => break rows,
                Err(e) if attempt < self.retry.attempts && is_transient(&e) => {
                    tracing::warn!(
                        venue = meta.name,
                        attempt = attempt + 1,
                        delay_ms = delay.as_millis() as u64,
                        "PLUGIN.RETRY: transient venue failure: {e}"
                    );
                    tokio::time::sleep(delay).await;
                    delay = (delay * 2).min(self.retry.max);
                    attempt += 1;
                }
                // Permanent, or out of attempts: report it as-is.
                Err(e) => return Err(e),
            }
        };

        // 3. The boundary contract, and make thinning VISIBLE rather than silent.
        let (bars, malformed) = finalize_bars_reporting(raw, range);
        if malformed > 0 {
            tracing::warn!(
                venue = meta.name,
                malformed,
                "PLUGIN.MALFORMED_ROWS: venue rows failed validation and were dropped"
            );
        }
        Ok(bars)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{Price, Quantity};
    use chrono::{DateTime, Utc};
    use rust_decimal_macros::dec;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::Arc;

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

    /// A source that returns whatever the test scripts, counting its calls.
    struct Scripted {
        calls: Arc<AtomicU32>,
        /// Errors to return before finally succeeding.
        fail_with: Vec<Error>,
        rows: Vec<Bar>,
    }

    #[async_trait]
    impl CandleSource for Scripted {
        fn meta(&self) -> SourceMeta {
            SourceMeta {
                venue: Venue::Coinbase,
                name: "scripted",
                timeframes: &[Timeframe::H1],
            }
        }
        async fn fetch(
            &self,
            _: &Context,
            _: &Symbol,
            _: Timeframe,
            _: TimeRange,
        ) -> Result<Vec<Bar>> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst) as usize;
            if let Some(e) = self.fail_with.get(n) {
                return Err(clone_err(e));
            }
            Ok(self.rows.clone())
        }
    }

    fn clone_err(e: &Error) -> Error {
        match e {
            Error::VenueRateLimited => Error::VenueRateLimited,
            Error::VenueUnavailable(m) => Error::VenueUnavailable(m.clone()),
            Error::VenueRejected { status, body } => Error::VenueRejected {
                status: *status,
                body: body.clone(),
            },
            other => Error::VenueUnavailable(other.to_string()),
        }
    }

    fn managed(fail_with: Vec<Error>, rows: Vec<Bar>) -> (Managed<Scripted>, Arc<AtomicU32>) {
        let calls = Arc::new(AtomicU32::new(0));
        let m = Managed::new(
            Scripted {
                calls: calls.clone(),
                fail_with,
                rows,
            },
            Profile::Venue,
        )
        .with_retry(Retry {
            attempts: 3,
            base: std::time::Duration::from_millis(1),
            max: std::time::Duration::from_millis(2),
        });
        (m, calls)
    }

    /// The wrapper applies the contract the author never wrote: the malformed
    /// row is dropped, the rest sorted/deduped/clamped.
    #[tokio::test]
    async fn the_wrapper_enforces_the_bar_contract_for_the_author() {
        let rows = vec![
            bar(3_000, dec!(90)),
            bar(1_000, dec!(90)),
            bar(1_000, dec!(90)), // duplicate
            bar(2_000, dec!(0)),  // malformed
            bar(9_000, dec!(90)), // out of range
        ];
        let (m, _) = managed(vec![], rows);
        let out = m
            .candles(
                &Symbol::new("BTC-USD").unwrap(),
                Timeframe::H1,
                range(1_000, 5_000),
            )
            .await
            .unwrap();
        let ts: Vec<i64> = out.iter().map(|b| b.ts_open.timestamp()).collect();
        assert_eq!(ts, vec![1_000, 3_000]);
        super::super::testkit::assert_bar_contract(&out, range(1_000, 5_000));
    }

    /// A TRANSIENT failure is retried and can succeed.
    #[tokio::test]
    async fn a_transient_failure_is_retried() {
        let (m, calls) = managed(
            vec![
                Error::VenueRateLimited,
                Error::VenueUnavailable("blip".into()),
            ],
            vec![bar(1_000, dec!(90))],
        );
        let out = m
            .candles(
                &Symbol::new("BTC-USD").unwrap(),
                Timeframe::H1,
                range(0, 5_000),
            )
            .await
            .unwrap();
        assert_eq!(out.len(), 1, "recovered after retrying");
        assert_eq!(
            calls.load(Ordering::SeqCst),
            3,
            "two failures, then success"
        );
    }

    /// A PERMANENT failure is not retried — retrying a 4xx just hammers a venue
    /// that is already saying no, and burns the window.
    #[tokio::test]
    async fn a_permanent_failure_is_not_retried() {
        let (m, calls) = managed(
            vec![Error::VenueRejected {
                status: 400,
                body: "bad symbol".into(),
            }],
            vec![],
        );
        let err = m
            .candles(
                &Symbol::new("BTC-USD").unwrap(),
                Timeframe::H1,
                range(0, 5_000),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, Error::VenueRejected { status: 400, .. }));
        assert_eq!(calls.load(Ordering::SeqCst), 1, "tried exactly once");
    }

    /// Retries are finite: a permanently-transient failure gives up and reports.
    #[tokio::test]
    async fn retries_are_bounded() {
        let fails: Vec<Error> = (0..10).map(|_| Error::VenueRateLimited).collect();
        let (m, calls) = managed(fails, vec![]);
        let err = m
            .candles(
                &Symbol::new("BTC-USD").unwrap(),
                Timeframe::H1,
                range(0, 5_000),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, Error::VenueRateLimited));
        assert_eq!(
            calls.load(Ordering::SeqCst),
            4,
            "1 attempt + 3 retries, then stop"
        );
    }

    /// An unsupported timeframe fails BEFORE any request — the author writes no
    /// check for it.
    #[tokio::test]
    async fn an_unsupported_timeframe_never_reaches_the_venue() {
        let (m, calls) = managed(vec![], vec![]);
        let err = m
            .candles(
                &Symbol::new("BTC-USD").unwrap(),
                Timeframe::D1,
                range(0, 5_000),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, Error::UnsupportedTimeframe { .. }));
        assert_eq!(calls.load(Ordering::SeqCst), 0, "no request went out");
    }

    #[test]
    fn transient_classification_matches_the_documented_rule() {
        assert!(is_transient(&Error::VenueRateLimited));
        assert!(is_transient(&Error::VenueUnavailable("x".into())));
        assert!(is_transient(&Error::VenueRejected {
            status: 503,
            body: String::new()
        }));
        assert!(!is_transient(&Error::VenueRejected {
            status: 400,
            body: String::new()
        }));
        assert!(!is_transient(&Error::UnsupportedTimeframe {
            venue: "v".into(),
            timeframe: "1d".into()
        }));
    }
}
