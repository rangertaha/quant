//! Resilient, resumable historical backfill — shared by the CLI `backfill` and
//! the `/jobs` backfill so both drive the SAME fetch logic (the CLI-parity
//! invariant). Previously only the CLI had retry + chunking; the server job
//! fetched each range in one all-or-nothing `candles()` call, so a single
//! transient 429 mid-fetch failed the whole 24/7 backfill — less robust than the
//! one-shot CLI it claimed parity with.

use crate::core::{Bar, Result, Symbol, TimeRange, Timeframe, Venue};
use crate::data::Catalog;
use crate::plugins::ingress::data_source::DataSource;

/// Bars per fetch-and-write chunk. A missing range is subdivided into windows of
/// this many bars so progress is persisted incrementally. Large enough that the
/// per-write overhead is negligible, small enough that an interruption loses at
/// most one chunk's worth of re-fetching.
pub const BACKFILL_CHUNK_BARS: i64 = 5_000;

/// Fetch one range's candles, retrying a *retryable* venue error (429, transient
/// network) with capped exponential backoff.
///
/// The streaming feed reconnects on these same errors, but a historical fetch
/// with no retry makes a single 429 fatal — and a multi-year backfill is dozens
/// of paginated requests, so hitting a rate limit is likely, not exotic. After
/// the attempt budget the error propagates; the caller has already persisted
/// every prior chunk, so a re-run resumes rather than restarts.
pub async fn fetch_candles_resilient(
    source: &dyn DataSource,
    symbol: &Symbol,
    tf: Timeframe,
    range: TimeRange,
) -> Result<Vec<Bar>> {
    const MAX_ATTEMPTS: u32 = 5;
    let mut backoff = 1u64;
    let mut attempt = 1u32;
    loop {
        match source.candles(symbol, tf, range).await {
            Ok(bars) => return Ok(bars),
            Err(e) if e.retryable() && attempt < MAX_ATTEMPTS => {
                tracing::warn!("{e} — backfill retry {attempt}/{MAX_ATTEMPTS} in {backoff}s");
                tokio::time::sleep(std::time::Duration::from_secs(backoff)).await;
                backoff = (backoff * 2).min(60);
                attempt += 1;
            }
            Err(e) => return Err(e),
        }
    }
}

/// The sub-range of `range` to run a *completeness* check over: the requested
/// range, clamped to exclude the still-forming current bucket.
///
/// Only CLOSED bars are ever stored, so a range ending at `now` always has an
/// open trailing bucket that a `missing_ranges` gap check would report as a
/// fillable hole — flagging every fully-caught-up backfill-to-now as PARTIAL.
/// Clamp the end to the last closed bucket boundary (`bucket_start(now)` is the
/// first instant of the forming bucket = the end of the last closed one).
/// `None` when the whole requested range lies within the forming bucket — there
/// is nothing closed to complete, so the backfill is trivially done.
pub fn completeness_range(
    range: TimeRange,
    tf: Timeframe,
    now: chrono::DateTime<chrono::Utc>,
) -> Option<TimeRange> {
    let closed_end = range.end.min(tf.bucket_start(now));
    if closed_end <= range.start {
        return None;
    }
    TimeRange::new(range.start, closed_end).ok()
}

/// Fetch every missing bar in `range` and persist it in resilient, resumable
/// chunks: subdivide each missing range into [`BACKFILL_CHUNK_BARS`] windows,
/// fetch each with [`fetch_candles_resilient`], and **write per chunk** so an
/// interruption keeps the chunks already stored and a re-run's `missing_ranges`
/// resumes where it stopped instead of restarting. Returns the number of bars
/// written.
///
/// `progress(fraction, message)` is called before each chunk (and once when the
/// range is already complete) so the CLI can print and a job can report — the one
/// place the two callers differ.
pub async fn backfill_range(
    catalog: &Catalog,
    source: &dyn DataSource,
    venue: Venue,
    symbol: &Symbol,
    tf: Timeframe,
    range: TimeRange,
    mut progress: impl FnMut(f64, String),
) -> Result<usize> {
    let missing = catalog.missing_ranges(venue, symbol, tf, range).await?;
    if missing.is_empty() {
        progress(1.0, "already complete".to_string());
        return Ok(0);
    }

    let chunk = chrono::Duration::seconds(tf.seconds() * BACKFILL_CHUNK_BARS);
    // Total chunks across all missing ranges, for a real progress fraction.
    let chunks_in = |r: &TimeRange| -> i64 {
        let span = (r.end - r.start).num_seconds().max(0);
        let per = chunk.num_seconds().max(1);
        ((span + per - 1) / per).max(1)
    };
    let total_chunks: i64 = missing.iter().map(chunks_in).sum();

    let mut written = 0usize;
    let mut done = 0i64;
    for r in &missing {
        let mut start = r.start;
        while start < r.end {
            let end = (start + chunk).min(r.end);
            let bars =
                fetch_candles_resilient(source, symbol, tf, TimeRange::new(start, end)?).await?;
            if !bars.is_empty() {
                written += bars.len();
                catalog.write(&bars).await?;
            }
            done += 1;
            progress(
                done as f64 / total_chunks as f64,
                format!(
                    "{} .. {}  {} bars",
                    start.format("%Y-%m-%d %H:%M"),
                    end.format("%Y-%m-%d %H:%M"),
                    bars.len()
                ),
            );
            start = end;
        }
    }
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{Error, Price, Quantity};
    use chrono::{TimeZone, Utc};
    use std::sync::atomic::{AtomicU32, Ordering};

    /// The completeness check must exclude the still-forming current bucket, so a
    /// caught-up backfill-to-now is not flagged PARTIAL by its own open trailing
    /// bucket. A range fully in a closed past is unchanged; one fully inside the
    /// forming bucket has nothing closed to check.
    #[test]
    fn completeness_range_excludes_the_forming_bucket() {
        let t = |secs: i64| Utc.timestamp_opt(secs, 0).unwrap();
        let h = 3600i64;
        let base = 1_704_117_600; // hour-aligned
        let range = TimeRange::new(t(base), t(base + 10 * h)).unwrap();

        // `now` inside the bucket at base+5h → clamp the check end to base+5h.
        let got = completeness_range(range, Timeframe::H1, t(base + 5 * h + 1800)).unwrap();
        assert_eq!(got.start, t(base));
        assert_eq!(got.end, t(base + 5 * h), "the forming bucket is excluded");

        // `now` far past the range → the whole requested range is closed; unchanged.
        let got = completeness_range(range, Timeframe::H1, t(base + 100 * h)).unwrap();
        assert_eq!(got.end, t(base + 10 * h));

        // A range entirely within the forming bucket → nothing closed to complete.
        let tiny = TimeRange::new(t(base + 5 * h), t(base + 5 * h + 600)).unwrap();
        assert!(completeness_range(tiny, Timeframe::H1, t(base + 5 * h + 300)).is_none());
    }

    /// A data source that fails with a retryable error the first `fail_n` calls,
    /// then returns a single bar — so a test can prove `fetch_candles_resilient`
    /// retries through a transient 429 and eventually succeeds, and gives up
    /// after the attempt budget.
    struct FlakySource {
        calls: AtomicU32,
        fail_n: u32,
    }

    #[async_trait::async_trait]
    impl DataSource for FlakySource {
        fn venue(&self) -> Venue {
            Venue::Coinbase
        }
        fn supported_timeframes(&self) -> &'static [Timeframe] {
            &[Timeframe::H1]
        }
        async fn candles(
            &self,
            symbol: &Symbol,
            tf: Timeframe,
            range: TimeRange,
        ) -> Result<Vec<Bar>> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            if n < self.fail_n {
                return Err(Error::VenueRateLimited);
            }
            let one = Price(rust_decimal::Decimal::from(1));
            Ok(vec![Bar::new(
                self.venue(),
                symbol.clone(),
                tf,
                range.start,
                one,
                one,
                one,
                one,
                Quantity(rust_decimal::Decimal::from(1)),
            )])
        }
    }

    fn one_hour_range() -> TimeRange {
        let start = Utc::now();
        TimeRange::new(start, start + chrono::Duration::hours(1)).unwrap()
    }

    #[tokio::test(start_paused = true)]
    async fn fetch_retries_through_a_transient_rate_limit() {
        // Fails twice (429), succeeds on the third attempt — within the budget.
        let src = FlakySource {
            calls: AtomicU32::new(0),
            fail_n: 2,
        };
        let sym = Symbol::new("BTC-USD").unwrap();
        let bars = fetch_candles_resilient(&src, &sym, Timeframe::H1, one_hour_range())
            .await
            .expect("recovers after retries");
        assert_eq!(bars.len(), 1);
        assert_eq!(
            src.calls.load(Ordering::SeqCst),
            3,
            "two failures then success"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn fetch_gives_up_after_the_attempt_budget() {
        // Always fails: propagates the error after MAX_ATTEMPTS rather than
        // looping forever, so the caller keeps the chunks already persisted.
        let src = FlakySource {
            calls: AtomicU32::new(0),
            fail_n: u32::MAX,
        };
        let sym = Symbol::new("BTC-USD").unwrap();
        let err = fetch_candles_resilient(&src, &sym, Timeframe::H1, one_hour_range()).await;
        assert!(err.is_err(), "a persistent failure propagates");
        assert_eq!(
            src.calls.load(Ordering::SeqCst),
            5,
            "bounded by MAX_ATTEMPTS"
        );
    }

    /// A non-retryable error (bad timeframe, etc.) must NOT be retried — fail fast.
    #[tokio::test]
    async fn fetch_does_not_retry_a_non_retryable_error() {
        struct HardFail(AtomicU32);
        #[async_trait::async_trait]
        impl DataSource for HardFail {
            fn venue(&self) -> Venue {
                Venue::Coinbase
            }
            fn supported_timeframes(&self) -> &'static [Timeframe] {
                &[Timeframe::H1]
            }
            async fn candles(&self, _: &Symbol, _: Timeframe, _: TimeRange) -> Result<Vec<Bar>> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Err(Error::UnsupportedTimeframe {
                    venue: "coinbase".into(),
                    timeframe: "1h".into(),
                })
            }
        }
        let src = HardFail(AtomicU32::new(0));
        let sym = Symbol::new("BTC-USD").unwrap();
        let err = fetch_candles_resilient(&src, &sym, Timeframe::H1, one_hour_range()).await;
        assert!(err.is_err());
        assert_eq!(src.0.load(Ordering::SeqCst), 1, "no retry on a hard error");
    }
}
