//! The data jobs: `verify` and `backfill`.
//!
//! Both wrap the catalogue operations the CLI already exposes, so `POST /jobs`
//! and `quant backfill` drive the same code — the CLI-parity invariant means a
//! job cannot become a second, divergent path to the same work.

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use chrono::Utc;
use serde_json::{json, Value};

use crate::core::{Error, Result, Symbol, TimeRange, Timeframe, Venue};
use crate::data::{Catalog, Storage};
use crate::server::jobs::{param, Job, JobCtx, JobOutcome};
use crate::server::plugins::{FieldKind, FieldSpec};

/// Map a job type string to its implementation.
///
/// The one place a kind becomes a job — a new job is wired in here and is then
/// reachable over HTTP and the CLI with no route to add. An unknown kind is
/// `None`, which the HTTP layer turns into `JOB.UNKNOWN_TYPE`.
pub fn build_job(kind: &str, data_dir: PathBuf, storage: Storage) -> Option<Arc<dyn Job>> {
    use crate::server::jobs::{BacktestJob, CompareJob, ParityJob, SweepJob};
    match kind {
        // Catalogue jobs read/write bars through the configured [storage]
        // backend, so a serve backfill lands where serve's reads look (no split
        // brain). `data_dir` stays for the LOCAL run-result store (RunStore).
        "verify" => Some(Arc::new(VerifyJob { storage })),
        "reconcile" => Some(Arc::new(ReconcileJob { storage })),
        "backfill" => Some(Arc::new(BackfillJob { storage })),
        "backtest" => Some(Arc::new(BacktestJob { data_dir, storage })),
        "sweep" => Some(Arc::new(SweepJob { data_dir, storage })),
        // Compare/parity work on stored runs / recorded ticks, not the catalogue.
        "compare" => Some(Arc::new(CompareJob { data_dir })),
        "parity" => Some(Arc::new(ParityJob { data_dir })),
        _ => None,
    }
}

// -- shared param parsing ---------------------------------------------------

pub(super) fn required_str<'a>(params: &'a Value, key: &str) -> Result<&'a str> {
    params.get(key).and_then(|v| v.as_str()).ok_or_else(|| {
        Error::Other(anyhow::anyhow!(
            "JOB.BAD_PARAMS: missing string field '{key}'"
        ))
    })
}

pub(super) fn parse_symbol(params: &Value) -> Result<Symbol> {
    Symbol::new(required_str(params, "symbol")?)
}

pub(super) fn parse_timeframe(params: &Value) -> Result<Timeframe> {
    // Default to 1h, matching the CLI.
    params
        .get("timeframe")
        .and_then(|v| v.as_str())
        .unwrap_or("1h")
        .parse()
}

pub(super) fn parse_venue(params: &Value) -> Result<Venue> {
    params
        .get("venue")
        .and_then(|v| v.as_str())
        .unwrap_or("coinbase")
        .parse()
}

pub(super) fn parse_date(s: &str) -> Result<chrono::DateTime<Utc>> {
    use chrono::TimeZone;
    let d = chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d")
        .map_err(|e| Error::Other(anyhow::anyhow!("JOB.BAD_PARAMS: bad date '{s}': {e}")))?;
    Ok(Utc.from_utc_datetime(&d.and_hms_opt(0, 0, 0).expect("midnight is valid")))
}

// -- shared param schemas ---------------------------------------------------

/// The instrument field — every data job needs one.
pub(super) fn symbol_field() -> FieldSpec {
    param(
        "symbol",
        FieldKind::String,
        true,
        None,
        "Instrument, e.g. BTC-USD",
    )
}

/// Bar interval, as a dropdown defaulting to 1h.
pub(super) fn timeframe_field() -> FieldSpec {
    param(
        "timeframe",
        FieldKind::Enum(vec!["1m", "5m", "15m", "1h", "6h", "1d"]),
        false,
        Some(json!("1h")),
        "Bar interval",
    )
}

/// Data source, as a dropdown defaulting to coinbase.
pub(super) fn venue_field() -> FieldSpec {
    param(
        "venue",
        FieldKind::Enum(vec!["coinbase", "kraken", "binance", "massive"]),
        false,
        Some(json!("coinbase")),
        "Data source",
    )
}

/// Inclusive start date; `required` differs by job.
pub(super) fn from_field(required: bool) -> FieldSpec {
    param(
        "from",
        FieldKind::String,
        required,
        None,
        "Inclusive start, YYYY-MM-DD",
    )
}

/// Exclusive end date, defaulting to now when omitted.
pub(super) fn to_field() -> FieldSpec {
    param(
        "to",
        FieldKind::String,
        false,
        None,
        "Exclusive end, YYYY-MM-DD [default: now]",
    )
}

// -- verify -----------------------------------------------------------------

/// Check stored bars for gaps, duplicates, and malformed rows.
///
/// Always `SUCCEEDED`, never `PARTIAL`: the job's task is to *report* on the
/// catalogue, and it completes that whether or not the data is clean. The gaps
/// live in the result, where a caller inspects them — a dirty catalogue is a
/// finding, not a failed verification.
pub struct VerifyJob {
    pub storage: Storage,
}

#[async_trait]
impl Job for VerifyJob {
    fn kind(&self) -> &str {
        "verify"
    }

    fn params(&self) -> Vec<FieldSpec> {
        vec![symbol_field(), timeframe_field(), venue_field()]
    }

    async fn run(&self, params: Value, ctx: JobCtx) -> Result<JobOutcome> {
        let symbol = parse_symbol(&params)?;
        let tf = parse_timeframe(&params)?;
        let venue = parse_venue(&params)?;

        ctx.progress(0.1, "reading catalogue");
        let catalog = Catalog::with_storage(&self.storage);
        let report = catalog.verify(venue, &symbol, tf).await?;
        ctx.progress(1.0, "verified");

        Ok(JobOutcome::done(json!({
            "venue": venue.as_str(),
            "symbol": symbol.as_str(),
            "timeframe": tf.as_str(),
            "bars": report.bars,
            "gaps": report.gaps.len(),
            "duplicates": report.duplicates,
            "malformed": report.malformed,
            "clean": report.is_clean(),
        })))
    }
}

// -- backfill ---------------------------------------------------------------

/// Fetch candles into the catalogue, filling only what is missing.
///
/// Returns `PARTIAL` when the venue could not supply the whole requested range
/// — a gap remaining after the fetch means the data simply does not exist
/// upstream, and a caller must know before backtesting over it.
pub struct BackfillJob {
    pub storage: Storage,
}

#[async_trait]
impl Job for BackfillJob {
    fn kind(&self) -> &str {
        "backfill"
    }

    fn params(&self) -> Vec<FieldSpec> {
        vec![
            symbol_field(),
            timeframe_field(),
            venue_field(),
            from_field(true),
            to_field(),
        ]
    }

    async fn run(&self, params: Value, ctx: JobCtx) -> Result<JobOutcome> {
        let symbol = parse_symbol(&params)?;
        let tf = parse_timeframe(&params)?;
        let venue = parse_venue(&params)?;
        let from = parse_date(required_str(&params, "from")?)?;
        let to = match params.get("to").and_then(|v| v.as_str()) {
            Some(s) => parse_date(s)?,
            None => Utc::now(),
        };
        let range = TimeRange::new(from, to)?;

        let catalog = Catalog::with_storage(&self.storage);
        let source = crate::plugins::ingress::data_source::for_venue(venue)?;
        // The SAME resilient chunked fetch the CLI `backfill` uses (retry with
        // backoff on a transient 429, persist per chunk so an interruption
        // resumes) — so the 24/7 job is as robust as the one-shot CLI, honoring
        // the parity invariant in this module's doc.
        let fetched = crate::server::backfill::backfill_range(
            &catalog,
            &*source,
            venue,
            &symbol,
            tf,
            range,
            |frac, msg| ctx.progress(frac * 0.95, &msg),
        )
        .await?;
        ctx.progress(0.95, "verifying");
        // Scope the completeness check to the REQUESTED range, minus the still-
        // forming current bucket. `missing_ranges` (range-aware) reports only gaps
        // open in the checked range after the fetch — so, unlike a whole-series
        // `verify`, a pre-existing gap elsewhere (an old venue outage the caller
        // never asked about) does NOT flag this backfill PARTIAL. And clamping the
        // end past the last closed bucket (`completeness_range`) keeps the open
        // trailing bucket of a `to = now` backfill from being reported as a gap,
        // which would flag every caught-up run PARTIAL. `verify.bars` stays as the
        // informational stored total.
        let remaining = match crate::server::backfill::completeness_range(range, tf, Utc::now()) {
            Some(check) => catalog.missing_ranges(venue, &symbol, tf, check).await?,
            None => Vec::new(),
        };
        let report = catalog.verify(venue, &symbol, tf).await?;
        let value = json!({
            "venue": venue.as_str(),
            "symbol": symbol.as_str(),
            "timeframe": tf.as_str(),
            "fetched": fetched,
            "stored": report.bars,
            "gaps_remaining": remaining.len(),
        });

        // A gap in the REQUESTED range the venue could not fill means it is not
        // fully available upstream — PARTIAL, so the caller does not backtest a
        // hole. (fetched == 0 with no remaining gaps = already stored = done.)
        Ok(if remaining.is_empty() {
            JobOutcome::done(value)
        } else {
            JobOutcome::partial(value)
        })
    }
}

// -- reconcile --------------------------------------------------------------

/// Re-fetch a stored series from the venue and reconcile it against the
/// catalogue, surfacing `DATA.BAR_MISMATCH`.
///
/// `verify` checks the catalogue against *itself* — gaps, duplicates, malformed
/// OHLC. This checks it against the *venue*: a stored bar that no longer matches
/// the official candle (an upstream revision, a bad backfill, silent corruption)
/// passes verify but is caught here. Always `SUCCEEDED` — a disagreement is a
/// finding in the result, not a failed job, the same stance `verify` takes.
pub struct ReconcileJob {
    pub storage: Storage,
}

/// Whether a venue candle should be compared against the catalogue.
///
/// Two conditions, both needed to keep the comparison symmetric with the
/// range-filtered stored side: the bar's bucket start is inside the requested
/// window, AND its bucket has already closed (`ts_close <= now`). The catalogue
/// only ever holds CLOSED bars, so including the venue's still-forming candle —
/// which it returns for the bucket containing "now" — would flag a spurious
/// `MissingLocal` on every open-ended reconcile.
fn is_reconcilable(bar: &crate::core::Bar, range: &TimeRange, now: chrono::DateTime<Utc>) -> bool {
    range.contains(bar.ts_open) && bar.ts_close <= now
}

#[async_trait]
impl Job for ReconcileJob {
    fn kind(&self) -> &str {
        "reconcile"
    }

    fn params(&self) -> Vec<FieldSpec> {
        vec![
            symbol_field(),
            timeframe_field(),
            venue_field(),
            from_field(true),
            to_field(),
            param(
                "tolerance_bps",
                FieldKind::Float,
                false,
                Some(json!(5.0)),
                "Max OHLC deviation before a bar is flagged, in basis points",
            ),
        ]
    }

    async fn run(&self, params: Value, ctx: JobCtx) -> Result<JobOutcome> {
        let symbol = parse_symbol(&params)?;
        let tf = parse_timeframe(&params)?;
        let venue = parse_venue(&params)?;
        let from = parse_date(required_str(&params, "from")?)?;
        let to = match params.get("to").and_then(|v| v.as_str()) {
            Some(s) => parse_date(s)?,
            None => Utc::now(),
        };
        let range = TimeRange::new(from, to)?;
        // A few bps absorbs venue rounding; overridable for a stricter check.
        let tolerance_bps = params
            .get("tolerance_bps")
            .and_then(|v| v.as_f64())
            .unwrap_or(5.0);

        ctx.progress(0.1, "reading catalogue");
        let catalog = Catalog::with_storage(&self.storage);
        let mut stored = catalog.read(venue, &symbol, tf).await?;
        stored.retain(|b| range.contains(b.ts_open));
        // Capture the closed-bucket cutoff HERE, before the venue fetch — the same
        // instant `stored` was snapshotted at. Capturing it after the round-trip
        // would let a fetch that straddles a bucket boundary re-admit a bucket that
        // closed *during* the fetch: `stored` (read pre-fetch) lacks it, so it
        // would resurface as a spurious MissingLocal — the very false positive
        // this guard removes.
        let now = Utc::now();

        ctx.progress(0.4, "re-fetching from venue");
        // Retry a transient 429 like the backfill path, so a rate limit does not
        // fail an otherwise-healthy reconcile.
        let source = crate::plugins::ingress::data_source::for_venue(venue)?;
        let mut fresh =
            crate::server::backfill::fetch_candles_resilient(&*source, &symbol, tf, range).await?;
        // Filter `fresh` the SAME way as `stored` (same range window) and drop the
        // still-forming bucket. The catalogue only ever stores CLOSED bars, but a
        // venue's `candles` returns the in-progress candle for the bucket
        // containing "now"; with the default open-ended `to = now`, that bucket
        // exists only on the venue side and `reconcile` would flag it as a
        // spurious `MissingLocal` (a DATA.BAR_MISMATCH) on essentially every run.
        // A bar is closed iff its `ts_close` has passed — mirror the aggregator's
        // rule so both sides compare the identical set of closed buckets.
        fresh.retain(|b| is_reconcilable(b, &range, now));

        ctx.progress(0.9, "reconciling");
        // Stored is the local side, the freshly-fetched candle the official one:
        // a field mismatch means the stored bar disagrees with what the venue
        // now reports.
        let mismatches = crate::data::reconcile(&stored, &fresh, tolerance_bps);
        ctx.progress(1.0, "reconciled");

        let sample: Vec<_> = mismatches.iter().take(20).map(mismatch_json).collect();
        Ok(JobOutcome::done(json!({
            "venue": venue.as_str(),
            "symbol": symbol.as_str(),
            "timeframe": tf.as_str(),
            "stored": stored.len(),
            "fetched": fresh.len(),
            "tolerance_bps": tolerance_bps,
            "mismatches": mismatches.len(),
            "reconciled": mismatches.is_empty(),
            "sample": sample,
        })))
    }
}

/// One reconciliation discrepancy as a JSON row for a job result.
fn mismatch_json(m: &crate::data::BarMismatch) -> Value {
    use crate::data::MismatchKind;
    let ts = m.ts_open.to_rfc3339();
    match &m.kind {
        MismatchKind::MissingOfficial => json!({ "ts": ts, "kind": "missing_official" }),
        MismatchKind::MissingLocal => json!({ "ts": ts, "kind": "missing_local" }),
        MismatchKind::FieldDiverged {
            field,
            local,
            official,
            bps,
        } => json!({
            "ts": ts,
            "kind": "field_diverged",
            "field": field.as_str(),
            "stored": local.to_string(),
            "venue": official.to_string(),
            "bps": bps,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{Price, Quantity};
    use crate::server::jobs::{JobState, Jobs};
    use chrono::TimeZone;
    use rust_decimal_macros::dec;
    use std::time::Duration;

    fn sym() -> Symbol {
        Symbol::new("BTC-USD").unwrap()
    }

    fn bar_at(secs: i64) -> crate::core::Bar {
        crate::core::Bar::new(
            Venue::Coinbase,
            sym(),
            Timeframe::H1,
            Utc.timestamp_opt(secs, 0).unwrap(),
            Price(dec!(100)),
            Price(dec!(110)),
            Price(dec!(90)),
            Price(dec!(105)),
            Quantity(dec!(1)),
        )
    }

    async fn wait(jobs: &Jobs, id: &str) -> crate::server::jobs::JobRecord {
        for _ in 0..200 {
            let rec = jobs.get(id).unwrap();
            if rec.state.is_terminal() {
                return rec;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("job never finished");
    }

    #[test]
    fn build_job_maps_known_kinds_and_rejects_the_rest() {
        assert!(build_job(
            "verify",
            PathBuf::from("/tmp"),
            Storage::local(std::path::Path::new("/tmp")).unwrap()
        )
        .is_some());
        assert!(build_job(
            "reconcile",
            PathBuf::from("/tmp"),
            Storage::local(std::path::Path::new("/tmp")).unwrap()
        )
        .is_some());
        assert!(build_job(
            "backfill",
            PathBuf::from("/tmp"),
            Storage::local(std::path::Path::new("/tmp")).unwrap()
        )
        .is_some());
        assert!(build_job(
            "nonsense",
            PathBuf::from("/tmp"),
            Storage::local(std::path::Path::new("/tmp")).unwrap()
        )
        .is_none());
    }

    /// `JOB_KINDS` and `build_job` stay in step, and every job declares a
    /// non-empty param schema (so `GET /jobs/schema` never lists an empty form).
    #[test]
    fn every_declared_job_kind_builds_and_has_a_schema() {
        use crate::server::jobs::JOB_KINDS;
        for kind in JOB_KINDS {
            let job = build_job(
                kind,
                PathBuf::from("/tmp"),
                Storage::local(std::path::Path::new("/tmp")).unwrap(),
            )
            .unwrap_or_else(|| panic!("JOB_KINDS lists '{kind}' but build_job does not build it"));
            let fields = job.params();
            assert!(!fields.is_empty(), "{kind} declares no params");
            // A required field with a default is contradictory.
            for f in &fields {
                assert!(
                    !(f.required && f.default.is_some()),
                    "{kind}.{} is required yet has a default",
                    f.key
                );
            }
        }
    }

    /// The still-forming bucket the venue returns for "now" must be excluded from
    /// a reconcile, or it flags a spurious `MissingLocal` on every open-ended run
    /// (the catalogue only stores CLOSED bars). Also excludes out-of-range bars,
    /// keeping the venue side symmetric with the range-filtered stored side.
    #[test]
    fn is_reconcilable_excludes_the_forming_bucket_and_out_of_range_bars() {
        let base = 1_704_117_600i64; // hour-aligned
        let from = Utc.timestamp_opt(base, 0).unwrap();
        // "now" is 90 minutes into bucket 3, so buckets 0,1,2 are closed.
        let now = Utc.timestamp_opt(base + 3 * 3600 + 1800, 0).unwrap();
        let range = TimeRange::new(from, now).unwrap();

        for i in 0..3 {
            assert!(
                is_reconcilable(&bar_at(base + i * 3600), &range, now),
                "closed, in-range bucket {i} is reconcilable"
            );
        }
        // Bucket 3: ts_open is in range and before now, but ts_close is in the
        // future — the in-progress candle the venue returns. Excluded.
        assert!(
            !is_reconcilable(&bar_at(base + 3 * 3600), &range, now),
            "the still-forming bucket is excluded"
        );
        // A bar before the window start is excluded.
        assert!(
            !is_reconcilable(&bar_at(base - 3600), &range, now),
            "a bar before the range is excluded"
        );
    }

    /// The reconcile job's result rows carry the mismatch kind and, for a
    /// diverged field, the stored vs venue values. (The fetch itself is
    /// network; the comparison is covered by `data::reconcile`'s own tests.)
    #[test]
    fn mismatch_rows_render_each_kind() {
        use crate::data::{BarField, BarMismatch, MismatchKind};
        let ts = Utc.timestamp_opt(1_704_117_600, 0).unwrap();

        let diverged = mismatch_json(&BarMismatch {
            ts_open: ts,
            kind: MismatchKind::FieldDiverged {
                field: BarField::Close,
                local: dec!(105.5),
                official: dec!(105),
                bps: 47.6,
            },
        });
        assert_eq!(diverged["kind"], "field_diverged");
        assert_eq!(diverged["field"], "close");
        assert_eq!(diverged["stored"], "105.5");
        assert_eq!(diverged["venue"], "105");

        let missing = mismatch_json(&BarMismatch {
            ts_open: ts,
            kind: MismatchKind::MissingLocal,
        });
        assert_eq!(missing["kind"], "missing_local");
    }

    /// **The verify job over a real catalogue** — fully offline.
    #[tokio::test]
    async fn verify_job_reports_a_clean_catalogue() {
        let dir = tempfile::tempdir().unwrap();
        let catalog = Catalog::new(dir.path());
        let bars: Vec<_> = (0..24).map(|i| bar_at(1_704_117_600 + i * 3600)).collect();
        catalog.write(&bars).await.unwrap();

        let jobs = Jobs::new();
        let job = build_job(
            "verify",
            dir.path().to_path_buf(),
            Storage::local(dir.path()).unwrap(),
        )
        .unwrap();
        let id = jobs.submit(job, json!({ "symbol": "BTC-USD", "timeframe": "1h" }), "v1");

        let rec = wait(&jobs, &id).await;
        assert_eq!(rec.state, JobState::Succeeded);
        let result = rec.result.unwrap();
        assert_eq!(result["bars"], 24);
        assert_eq!(result["clean"], true);
    }

    #[tokio::test]
    async fn verify_job_reports_gaps_as_a_finding_not_a_failure() {
        let dir = tempfile::tempdir().unwrap();
        let catalog = Catalog::new(dir.path());
        // 0, 1, then a hole, then 4.
        catalog
            .write(
                &[0, 1, 4]
                    .iter()
                    .map(|i| bar_at(1_704_117_600 + i * 3600))
                    .collect::<Vec<_>>(),
            )
            .await
            .unwrap();

        let jobs = Jobs::new();
        let job = build_job(
            "verify",
            dir.path().to_path_buf(),
            Storage::local(dir.path()).unwrap(),
        )
        .unwrap();
        let id = jobs.submit(job, json!({ "symbol": "BTC-USD" }), "v2");

        let rec = wait(&jobs, &id).await;
        assert_eq!(
            rec.state,
            JobState::Succeeded,
            "verify completes even on a dirty catalogue"
        );
        assert_eq!(rec.result.unwrap()["gaps"], 1);
    }

    #[tokio::test]
    async fn verify_job_rejects_a_missing_symbol() {
        let dir = tempfile::tempdir().unwrap();
        let jobs = Jobs::new();
        let job = build_job(
            "verify",
            dir.path().to_path_buf(),
            Storage::local(dir.path()).unwrap(),
        )
        .unwrap();
        let id = jobs.submit(job, json!({ "timeframe": "1h" }), "v3");

        let rec = wait(&jobs, &id).await;
        assert_eq!(rec.state, JobState::Failed);
        assert!(rec.error.unwrap().contains("JOB.BAD_PARAMS"));
    }

    /// **The backfill job over an already-complete range** — no network: nothing
    /// is missing, so it succeeds having fetched zero.
    #[tokio::test]
    async fn backfill_job_over_a_stored_range_fetches_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let catalog = Catalog::new(dir.path());
        // Store every hourly bar of 2024-01-01, so the whole day is contiguous.
        let start = Utc
            .with_ymd_and_hms(2024, 1, 1, 0, 0, 0)
            .unwrap()
            .timestamp();
        let bars: Vec<_> = (0..24).map(|i| bar_at(start + i * 3600)).collect();
        catalog.write(&bars).await.unwrap();

        let jobs = Jobs::new();
        let job = build_job(
            "backfill",
            dir.path().to_path_buf(),
            Storage::local(dir.path()).unwrap(),
        )
        .unwrap();
        let id = jobs.submit(
            job,
            json!({ "symbol": "BTC-USD", "timeframe": "1h",
                    "from": "2024-01-01", "to": "2024-01-02" }),
            "b1",
        );

        // The requested day is fully stored, so nothing is missing — the job
        // completes offline having fetched zero.
        let rec = wait(&jobs, &id).await;
        assert_eq!(rec.state, JobState::Succeeded);
        assert_eq!(rec.result.unwrap()["fetched"], 0);
    }

    #[tokio::test]
    async fn backfill_job_rejects_a_bad_date() {
        let dir = tempfile::tempdir().unwrap();
        let jobs = Jobs::new();
        let job = build_job(
            "backfill",
            dir.path().to_path_buf(),
            Storage::local(dir.path()).unwrap(),
        )
        .unwrap();
        let id = jobs.submit(
            job,
            json!({ "symbol": "BTC-USD", "from": "not-a-date" }),
            "b2",
        );

        let rec = wait(&jobs, &id).await;
        assert_eq!(rec.state, JobState::Failed);
        assert!(rec.error.unwrap().contains("JOB.BAD_PARAMS"));
    }
}
