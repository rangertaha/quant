//! The compute jobs: `backtest` and `sweep`.
//!
//! Both replay stored bars through the very `backtest::run` the CLI drives, so
//! `POST /jobs {"type":"backtest"}` and `quant backtest` cannot diverge — the
//! CLI-parity invariant, one engine behind both surfaces. `sweep` runs that
//! engine across a grid of moving-average periods and ranks what comes back, so
//! searching for a parameter set is a tracked background job with progress and
//! a fetchable result, not a shell loop that reports nothing until it is done.
//!
//! Neither returns `PARTIAL`: a replay over stored bars is complete or it
//! errors. `JOB.NO_DATA` when nothing is stored for the window, `JOB.BAD_PARAMS`
//! for an unrunnable request (a bad date, or `fast >= slow`, which the built-in
//! strategy forbids) — caught here, before a task is spawned to panic on it.

use std::path::PathBuf;

use async_trait::async_trait;
use rust_decimal::Decimal;
use serde_json::{json, Value};

use crate::backtest::{run as run_backtest, BacktestConfig, Metrics};
use crate::core::{Bar, Error, Result, Symbol, Timeframe, Venue};
use crate::data::{Catalog, Storage};
use crate::engine::{FillConfig, GateLimits, SizerConfig};
use crate::plugins::process::strategy::SmaCross;
use crate::server::jobs::data::{
    from_field, parse_symbol, parse_timeframe, parse_venue, required_str, symbol_field,
    timeframe_field, to_field, venue_field,
};
use crate::server::jobs::{param, Job, JobCtx, JobOutcome};
use crate::server::plugins::{FieldKind, FieldSpec};

/// The most `(fast, slow)` pairs one sweep may run.
///
/// Bounds both the memory to hold the grid and the CPU to replay it. Each combo
/// is a full backtest over the whole bar set, so this is a real work bound, not
/// just an allocation one — a grid an operator can wait for.
const MAX_SWEEP_COMBOS: usize = 10_000;
use crate::server::runs::{RunArtifact, RunStore};

// -- shared: bars, config, and the built-in strategy ------------------------

/// Read stored bars for the requested market, filtered to the window.
///
/// Mirrors the CLI's `backtest` exactly: the window is applied when EITHER bound
/// is present — an absent `from` opens at the epoch, an absent `to` closes at now
/// — via the same [`resolve_window`](crate::cli::resolve_window) the CLI uses, so
/// the same input yields the same run whichever surface asked for it. Keying only
/// off `from` (ignoring a `to`-only request) was the bug that made a `to`-alone
/// run over the whole catalogue; routing through `resolve_window` closes it here
/// too. An empty result is `JOB.NO_DATA`, not an empty backtest, so a caller does
/// not read a flat equity curve as a strategy that never traded.
async fn load_bars(
    catalog: &Catalog,
    venue: Venue,
    symbol: &Symbol,
    tf: Timeframe,
    params: &Value,
) -> Result<Vec<Bar>> {
    let mut bars = catalog.read(venue, symbol, tf).await?;
    let from = params.get("from").and_then(|v| v.as_str());
    let to = params.get("to").and_then(|v| v.as_str());
    if let Some(range) = crate::cli::resolve_window(from, to, chrono::Utc::now())? {
        bars.retain(|b| range.contains(b.ts_open));
    }
    if bars.is_empty() {
        return Err(Error::Other(anyhow::anyhow!(
            "JOB.NO_DATA: no bars stored for {} {} — run a backfill first",
            symbol.as_str(),
            tf.as_str()
        )));
    }
    Ok(bars)
}

/// Build the run config from the request, falling back to the CLI's defaults.
///
/// `cash` is validated through the SAME `backtest::validate_cash` the CLI uses,
/// so `POST /jobs {"type":"backtest","cash":X}` rejects exactly the inputs
/// `quant backtest --cash X` does — a negative, out-of-range, or rounds-to-zero
/// value is a `JOB.BAD_PARAMS`, not a silent 10,000 default or a negative
/// balance fed to the engine. Only the CLI-parity invariant makes a fetched
/// job result trustworthy as "what the CLI would have produced."
fn build_config(params: &Value) -> Result<BacktestConfig> {
    let cash = params
        .get("cash")
        .and_then(|v| v.as_f64())
        .unwrap_or(10_000.0);
    let starting_cash = crate::backtest::validate_cash(cash)
        .map_err(|e| Error::Other(anyhow::anyhow!("JOB.BAD_PARAMS: {e}")))?;
    let fee_bps = params.get("fee_bps").and_then(|v| v.as_u64()).unwrap_or(60) as u32;
    let slippage_bps = params
        .get("slippage_bps")
        .and_then(|v| v.as_u64())
        .unwrap_or(5) as u32;
    Ok(BacktestConfig {
        starting_cash,
        fill: FillConfig {
            fee_bps,
            slippage_bps,
        },
        sizer: SizerConfig::default(),
        // The same gate live uses; single-strategy limits, matching the CLI.
        enforce_risk: true,
        limits: GateLimits::single_strategy(),
    })
}

/// Construct the built-in strategy, refusing the periods it would panic on.
///
/// The shared upper bound for any user-supplied indicator period — see
/// [`crate::data::indicators::MAX_INDICATOR_PERIOD`]. The same clamp guards the
/// HTTP `/indicators` route and the SQL UDWFs.
use crate::data::indicators::MAX_INDICATOR_PERIOD;

/// `SmaCross::new` asserts `fast < slow`. A job runs on a spawned task, so an
/// assertion there is an un-catchable panic that would strand the record in
/// `RUNNING` forever — the parameters are validated to a clean `JOB.BAD_PARAMS`
/// here instead.
fn make_sma(fast: usize, slow: usize) -> Result<SmaCross> {
    // Also bound the upper end: a period feeds `VecDeque::with_capacity(period)`,
    // so a fat-finger `slow: 4000000000` requests ~32 GB up front — an allocation
    // failure is a hard `abort` (uncatchable), taking the whole trading process
    // down. Reject it as a clean JOB.BAD_PARAMS like every other bad param.
    if fast == 0 || fast >= slow || slow > MAX_INDICATOR_PERIOD {
        return Err(Error::Other(anyhow::anyhow!(
            "JOB.BAD_PARAMS: moving-average periods must satisfy 0 < fast < slow <= {MAX_INDICATOR_PERIOD} \
             (got fast={fast}, slow={slow})"
        )));
    }
    Ok(SmaCross::new(fast, slow))
}

fn u64_field(params: &Value, key: &str, default: u64) -> usize {
    params.get(key).and_then(|v| v.as_u64()).unwrap_or(default) as usize
}

/// The metrics a caller reads back — the same figures the CLI prints.
fn metrics_json(m: &Metrics) -> Value {
    json!({
        "bars": m.bars,
        "trades": m.trades,
        "total_return": m.total_return,
        "sharpe": m.sharpe,
        "max_drawdown": m.max_drawdown,
        "ending_equity": m.ending_equity,
        "win_rate": m.win_rate,
        "fees": m.fees,
        "time_in_market": m.time_in_market,
    })
}

// -- backtest ---------------------------------------------------------------

/// Replay one strategy over one market's stored bars.
///
/// A `bot` field carries inline Rhai source; without it the built-in
/// `sma_cross` runs with `fast`/`slow` periods, exactly as `quant backtest`
/// does with and without `--bot`.
pub struct BacktestJob {
    pub data_dir: PathBuf,
    pub storage: Storage,
}

#[async_trait]
impl Job for BacktestJob {
    fn kind(&self) -> &str {
        "backtest"
    }

    fn params(&self) -> Vec<FieldSpec> {
        vec![
            symbol_field(),
            timeframe_field(),
            venue_field(),
            from_field(false),
            to_field(),
            param(
                "bot",
                FieldKind::Text,
                false,
                None,
                "Rhai bot source [default: the built-in sma_cross]",
            ),
            param(
                "fast",
                FieldKind::Integer,
                false,
                Some(json!(20)),
                "Fast MA period (built-in strategy)",
            ),
            param(
                "slow",
                FieldKind::Integer,
                false,
                Some(json!(50)),
                "Slow MA period (built-in strategy)",
            ),
            param(
                "cash",
                FieldKind::Float,
                false,
                Some(json!(10_000.0)),
                "Starting cash, in quote currency",
            ),
            param(
                "fee_bps",
                FieldKind::Integer,
                false,
                Some(json!(60)),
                "Taker fee, in basis points",
            ),
            param(
                "slippage_bps",
                FieldKind::Integer,
                false,
                Some(json!(5)),
                "Slippage assumption, in basis points",
            ),
        ]
    }

    async fn run(&self, params: Value, ctx: JobCtx) -> Result<JobOutcome> {
        let symbol = parse_symbol(&params)?;
        let tf = parse_timeframe(&params)?;
        let venue = parse_venue(&params)?;

        ctx.progress(0.1, "reading catalogue");
        let catalog = Catalog::with_storage(&self.storage);
        let bars = load_bars(&catalog, venue, &symbol, tf, &params).await?;
        let config = build_config(&params)?;

        // Validate the strategy HERE so a bad script or bad periods fail as
        // JOB.BAD_PARAMS rather than mid-replay; it is rebuilt inside the
        // blocking task below (a compile is trivial next to a replay, and the
        // Rhai bot is not Send).
        let bot_src: Option<String> = params
            .get("bot")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let fast = u64_field(&params, "fast", 20);
        let slow = u64_field(&params, "slow", 50);
        match &bot_src {
            Some(src) => {
                crate::script::RhaiBot::compile("bot", src)?;
            }
            None => {
                make_sma(fast, slow)?;
            }
        }

        ctx.progress(0.4, format!("replaying {} bars", bars.len()));
        // Replay on a BLOCKING thread, like the sweep beside it. `run_backtest`
        // is CPU-bound (millions of bars, up to MAX_OPS of script per bar); run
        // on a runtime worker it starves every other task on that runtime —
        // including the live loop's `rx.recv()` and, critically, the `kill`
        // command, which becomes unreachable exactly when it is needed.
        let (result, label, bars) = tokio::task::spawn_blocking(move || {
            let out = match &bot_src {
                Some(src) => {
                    let mut bot = crate::script::RhaiBot::compile("bot", src)?;
                    (run_backtest(&bars, &mut bot, &config)?, "bot".to_string())
                }
                None => {
                    let mut sma = make_sma(fast, slow)?;
                    (
                        run_backtest(&bars, &mut sma, &config)?,
                        format!("sma_cross({fast},{slow})"),
                    )
                }
            };
            Ok::<_, Error>((out.0, out.1, bars))
        })
        .await
        .map_err(|e| Error::Other(anyhow::anyhow!("JOB.PANIC: replay task failed: {e}")))??;

        // Persist the run as an artifact so the dashboard renders it exactly as
        // it renders a paper or live run (docs/planning/ui.md) — same shape, keyed by id.
        // The store holds no clock: this caller stamps `created` and mints the
        // id, the intended usage (see server::runs).
        ctx.progress(0.9, "recording run");
        let run_id = format!("bt_{}", uuid::Uuid::new_v4());
        let artifact = RunArtifact::from_backtest(
            run_id.clone(),
            symbol.as_str(),
            tf.as_str(),
            chrono::Utc::now(),
            &bars,
            &result,
        );
        RunStore::new(&self.data_dir).write(&artifact)?;
        ctx.progress(1.0, "done");

        let first = bars.first().expect("load_bars rejects an empty catalogue");
        let last = bars.last().expect("load_bars rejects an empty catalogue");
        Ok(JobOutcome::done(json!({
            // The run id a caller fetches from GET /runs/:id to see the equity
            // curve, fills, and decision trace this backtest produced.
            "run": run_id,
            "venue": venue.as_str(),
            "symbol": symbol.as_str(),
            "timeframe": tf.as_str(),
            "strategy": label,
            "from": first.ts_open.to_rfc3339(),
            "to": last.ts_close.to_rfc3339(),
            "metrics": metrics_json(&result.metrics),
            // The gate refused these orders — a run that hid them would overstate
            // what the strategy can actually do (see BacktestResult::rejections).
            "rejections": result.rejections.len(),
        })))
    }
}

// -- sweep ------------------------------------------------------------------

/// A grid search over the built-in strategy's `fast`/`slow` periods.
///
/// Every `(fast, slow)` with `fast < slow` is replayed over the same bars and
/// the same costs, then ranked by Sharpe. The point is a *fair* comparison:
/// one catalogue read, one config, so the only thing that varies between rows
/// is the parameter pair.
pub struct SweepJob {
    pub data_dir: PathBuf,
    pub storage: Storage,
}

/// A grid axis is a list of periods (`[5, 10, 20]`) or a single period (`10`).
fn parse_grid(params: &Value, key: &str) -> Result<Vec<usize>> {
    let bad = || {
        Error::Other(anyhow::anyhow!(
            "JOB.BAD_PARAMS: '{key}' must be a positive integer or an array of them, e.g. [5, 10, 20]"
        ))
    };
    let out = match params.get(key) {
        Some(Value::Array(arr)) => arr
            .iter()
            .map(|v| {
                v.as_u64()
                    .filter(|&n| n <= MAX_INDICATOR_PERIOD as u64)
                    .map(|n| n as usize)
                    .ok_or_else(bad)
            })
            .collect::<Result<Vec<_>>>()?,
        Some(Value::Number(n)) => vec![n
            .as_u64()
            .filter(|&x| x <= MAX_INDICATOR_PERIOD as u64)
            .ok_or_else(bad)? as usize],
        _ => return Err(bad()),
    };
    if out.is_empty() {
        return Err(bad());
    }
    Ok(out)
}

#[async_trait]
impl Job for SweepJob {
    fn kind(&self) -> &str {
        "sweep"
    }

    fn params(&self) -> Vec<FieldSpec> {
        vec![
            symbol_field(),
            timeframe_field(),
            venue_field(),
            from_field(false),
            to_field(),
            param(
                "fast",
                FieldKind::Integer,
                true,
                None,
                "Fast MA period — or a JSON array like [5, 10, 20] to sweep a grid",
            ),
            param(
                "slow",
                FieldKind::Integer,
                true,
                None,
                "Slow MA period — or a JSON array like [30, 50, 100] to sweep a grid",
            ),
        ]
    }

    async fn run(&self, params: Value, ctx: JobCtx) -> Result<JobOutcome> {
        let symbol = parse_symbol(&params)?;
        let tf = parse_timeframe(&params)?;
        let venue = parse_venue(&params)?;

        ctx.progress(0.05, "reading catalogue");
        let catalog = Catalog::with_storage(&self.storage);
        let bars = load_bars(&catalog, venue, &symbol, tf, &params).await?;
        let config = build_config(&params)?;

        let fasts = parse_grid(&params, "fast")?;
        let slows = parse_grid(&params, "slow")?;
        // Bound the CROSS-PRODUCT before building it. `parse_grid` bounds each
        // element but not the array length, and the pairs are materialized
        // before any total is known: two 100k-element arrays (a ~1.4 MB body,
        // well under the request limit) are ~5e9 pairs ≈ 80 GB. An allocation
        // failure is an uncatchable `abort`, so it would take the whole serve
        // process down — the live loop and any open position with it. This is
        // the same hazard `make_sma` guards per-period; the pairing was missed.
        let pairs = fasts.len().saturating_mul(slows.len());
        if pairs > MAX_SWEEP_COMBOS {
            return Err(Error::Other(anyhow::anyhow!(
                "JOB.BAD_PARAMS: the grid is {pairs} combinations ({} × {}), over the \
                 limit of {MAX_SWEEP_COMBOS} — narrow the ranges",
                fasts.len(),
                slows.len(),
            )));
        }
        // Only valid pairs — `fast >= slow` is not a strategy, and pre-filtering
        // keeps the grid honest rather than counting combinations it will skip.
        let combos: Vec<(usize, usize)> = fasts
            .iter()
            .flat_map(|&f| slows.iter().filter(move |&&s| f < s).map(move |&s| (f, s)))
            .collect();
        if combos.is_empty() {
            return Err(Error::Other(anyhow::anyhow!(
                "JOB.BAD_PARAMS: the grid has no valid (fast < slow) pair"
            )));
        }

        let total = combos.len();
        // The combos are INDEPENDENT — each runs its own strategy over the same
        // shared, read-only `bars`/`config` — so the grid search is embarrassingly
        // parallel. Run it with rayon inside `spawn_blocking`, so the CPU-bound
        // sweep uses every core WITHOUT blocking the async runtime that serves
        // other requests. `par_iter().collect()` preserves combo order (results are
        // deterministic per combo), so the ranking below is unaffected.
        let ctx_sweep = ctx.clone();
        let mut rows: Vec<Value> = tokio::task::spawn_blocking(move || -> Result<Vec<Value>> {
            use rayon::prelude::*;
            let done = std::sync::atomic::AtomicUsize::new(0);
            combos
                .par_iter()
                .map(|&(fast, slow)| {
                    let mut strat = make_sma(fast, slow)?;
                    let result = run_backtest(&bars, &mut strat, &config)?;
                    let m = &result.metrics;
                    let row = json!({
                        "fast": fast,
                        "slow": slow,
                        "sharpe": m.sharpe,
                        "total_return": m.total_return,
                        "max_drawdown": m.max_drawdown,
                        "trades": m.trades,
                        "ending_equity": m.ending_equity,
                    });
                    let n = done.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                    ctx_sweep.progress(n as f64 / total as f64, format!("evaluated {n}/{total}"));
                    Ok(row)
                })
                .collect()
        })
        .await
        .map_err(|e| Error::Other(anyhow::anyhow!("JOB.SWEEP_PANICKED: {e}")))??;

        // Rank by Sharpe, best first. A NaN Sharpe (a run that never traded)
        // sorts last rather than poisoning the comparison.
        rows.sort_by(|a, b| {
            let sa = a["sharpe"].as_f64().unwrap_or(f64::NEG_INFINITY);
            let sb = b["sharpe"].as_f64().unwrap_or(f64::NEG_INFINITY);
            sb.partial_cmp(&sa).unwrap_or(std::cmp::Ordering::Equal)
        });
        ctx.progress(1.0, "done");

        Ok(JobOutcome::done(json!({
            "venue": venue.as_str(),
            "symbol": symbol.as_str(),
            "timeframe": tf.as_str(),
            "evaluated": total,
            "best": rows.first().cloned(),
            "results": rows,
        })))
    }
}

// -- compare ----------------------------------------------------------------

/// Compare two stored runs' outcomes over the API — the job face of
/// `quant compare`.
///
/// Loads two run artifacts and diffs them: metric deltas plus fill-level
/// execution slippage of B against A. Always `SUCCEEDED` — slippage past the
/// tolerance is a finding (`within_tolerance: false`), not a failed job, the
/// same stance `verify` and `reconcile` take. A missing run id is
/// `JOB.BAD_PARAMS`.
pub struct CompareJob {
    pub data_dir: PathBuf,
}

#[async_trait]
impl Job for CompareJob {
    fn kind(&self) -> &str {
        "compare"
    }

    fn params(&self) -> Vec<FieldSpec> {
        vec![
            param(
                "a",
                FieldKind::String,
                true,
                None,
                "Baseline run id (e.g. the backtest)",
            ),
            param(
                "b",
                FieldKind::String,
                true,
                None,
                "Candidate run id (e.g. the paper session)",
            ),
            param(
                "tolerance_bps",
                FieldKind::Float,
                false,
                Some(json!(10.0)),
                "Flag if mean execution slippage exceeds this, in basis points",
            ),
        ]
    }

    async fn run(&self, params: Value, ctx: JobCtx) -> Result<JobOutcome> {
        let a_id = required_str(&params, "a")?;
        let b_id = required_str(&params, "b")?;
        let tolerance_bps = params
            .get("tolerance_bps")
            .and_then(|v| v.as_f64())
            .unwrap_or(10.0);

        ctx.progress(0.3, "loading runs");
        let store = RunStore::new(&self.data_dir);
        let a = load_run(&store, a_id)?;
        let b = load_run(&store, b_id)?;

        ctx.progress(0.8, "comparing");
        let cmp = a.compare(&b);
        ctx.progress(1.0, "compared");

        Ok(JobOutcome::done(comparison_json(&cmp, tolerance_bps)))
    }
}

/// Load a run by id, or fail with `JOB.BAD_PARAMS` naming it.
fn load_run(store: &RunStore, id: &str) -> Result<RunArtifact> {
    store
        .get(id)?
        .ok_or_else(|| Error::Other(anyhow::anyhow!("JOB.BAD_PARAMS: no run '{id}'")))
}

/// A `RunComparison` as a job result: the metric deltas and the fill-level
/// slippage, plus whether the mean slippage cleared the tolerance.
fn comparison_json(cmp: &crate::server::runs::RunComparison, tolerance_bps: f64) -> Value {
    use crate::server::runs::FillComparison;

    let metrics: Vec<_> = cmp
        .metrics
        .iter()
        .map(|m| json!({ "key": m.key, "a": m.a, "b": m.b, "delta": m.delta() }))
        .collect();

    let (fills, within_tolerance) = match &cmp.fills {
        FillComparison::Aligned(s) => (
            json!({
                "aligned": true,
                "pairs": s.pairs,
                "mean_bps": s.mean_bps,
                "worst_bps": s.worst_bps,
                "notional": s.notional,
                "fee_diff": s.fee_diff,
            }),
            s.mean_bps.abs() <= tolerance_bps,
        ),
        FillComparison::Diverged {
            a_fills,
            b_fills,
            at,
        } => (
            json!({ "aligned": false, "a_fills": a_fills, "b_fills": b_fills, "at": at }),
            false,
        ),
    };

    json!({
        "a": cmp.a_id,
        "b": cmp.b_id,
        "tolerance_bps": tolerance_bps,
        "metrics": metrics,
        "fills": fills,
        "within_tolerance": within_tolerance,
    })
}

// -- parity -----------------------------------------------------------------

/// Verify a recorded run against a replay of its ticks — the API face of the
/// M4 parity gate, and `RunArtifact::verify_replay`'s caller.
///
/// Where `compare` measures outcomes, this measures *decisions*: replay the
/// recorded ticks through the bot and diff the resulting target sequence
/// against the one the run actually made. A divergence means the paper/live
/// path and the backtest path decided differently on the same bars — the
/// failure "same code, three modes" must not have. Always `SUCCEEDED` — a
/// divergence is a finding in the result, not a failed job.
///
/// The ticks and the bot source come in the request (as `quant paper --record`
/// wrote them); the recorded decisions come from the stored run. A missing run,
/// or no usable ticks, is `JOB.BAD_PARAMS`.
pub struct ParityJob {
    pub data_dir: PathBuf,
}

#[async_trait]
impl Job for ParityJob {
    fn kind(&self) -> &str {
        "parity"
    }

    fn params(&self) -> Vec<FieldSpec> {
        vec![
            param(
                "run",
                FieldKind::String,
                true,
                None,
                "Recorded run id to verify",
            ),
            param(
                "bot",
                FieldKind::Text,
                true,
                None,
                "Rhai bot source that produced the run",
            ),
            param(
                "ticks",
                FieldKind::Text,
                true,
                None,
                "JSON array of recorded ticks (from quant paper --record)",
            ),
        ]
    }

    async fn run(&self, params: Value, ctx: JobCtx) -> Result<JobOutcome> {
        let run_id = required_str(&params, "run")?;
        let source = required_str(&params, "bot")?;

        ctx.progress(0.2, "loading run");
        let store = RunStore::new(&self.data_dir);
        let run = load_run(&store, run_id)?;
        let symbol = Symbol::new(&run.summary.symbol)?;
        let tf: Timeframe = run.summary.timeframe.parse()?;

        let rows = params
            .get("ticks")
            .and_then(|v| v.as_array())
            .ok_or_else(|| {
                Error::Other(anyhow::anyhow!(
                    "JOB.BAD_PARAMS: 'ticks' must be an array of recorded ticks"
                ))
            })?;
        let ticks = parse_tick_rows(rows, &symbol);
        if ticks.is_empty() {
            return Err(Error::Other(anyhow::anyhow!(
                "JOB.BAD_PARAMS: no usable ticks to replay"
            )));
        }

        ctx.progress(0.5, "replaying");
        // The venue is Coinbase, matching `quant paper` and the aggregator the
        // run itself used — the point-in-time split lives in `ts_close`.
        let end = ticks.last().expect("non-empty").ts;
        let bars = crate::data::aggregate::aggregate(&ticks, tf, Venue::Coinbase, end);
        let mut bot = crate::script::RhaiBot::compile("replay", source)?;
        let replay = run_backtest(&bars, &mut bot, &BacktestConfig::default())?;

        ctx.progress(0.9, "diffing decisions");
        let report = run.verify_replay(&replay.decisions);
        ctx.progress(1.0, "done");

        let divergences: Vec<_> = report.divergences.iter().map(divergence_json).collect();
        Ok(JobOutcome::done(json!({
            "run": run.summary.id,
            "identical": report.is_identical(),
            "decisions": report.decisions,
            "replayed_bars": bars.len(),
            "divergences": divergences,
        })))
    }
}

/// Parse recorded tick rows — as `quant paper --record` writes them, with
/// `price`/`size` as decimal strings — into `Tick`s. A row missing or with an
/// unparseable field is skipped rather than aborting the replay.
fn parse_tick_rows(rows: &[Value], symbol: &Symbol) -> Vec<crate::core::event::Tick> {
    use crate::core::{Price, Quantity};
    rows.iter()
        .filter_map(|r| {
            Some(crate::core::event::Tick {
                ts: r.get("ts")?.as_str()?.parse().ok()?,
                symbol: symbol.clone(),
                price: Price(r.get("price")?.as_str()?.parse::<Decimal>().ok()?),
                size: Quantity(r.get("size")?.as_str()?.parse::<Decimal>().ok()?),
            })
        })
        .collect()
}

/// One decision-trace divergence as a JSON row. `recorded` is the run's target
/// (what happened), `replay` the fresh replay's (what the code says should have).
fn divergence_json(d: &crate::backtest::parity::Divergence) -> Value {
    json!({
        "index": d.index,
        "at": d.at.map(|t| t.to_rfc3339()),
        "recorded": d.live,
        "replay": d.replay,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{Price, Quantity};
    use crate::server::jobs::{build_job, JobState, Jobs};
    use crate::server::runs::DecisionPoint;
    use chrono::{TimeZone, Utc};
    use rust_decimal_macros::dec;
    use std::time::Duration;

    /// A bad `cash` on the HTTP job path must be a clean JOB.BAD_PARAMS,
    /// matching the CLI — not a silent 10,000 default or a negative balance.
    #[test]
    fn a_bad_cash_param_is_rejected_like_the_cli() {
        for bad in [json!(-5_000.0), json!(0), json!(1e40)] {
            let params = json!({ "cash": bad });
            let err = build_config(&params)
                .err()
                .map(|e| e.to_string())
                .unwrap_or_default();
            assert!(
                err.contains("JOB.BAD_PARAMS"),
                "clean job error for {bad}: {err}"
            );
        }
        // A valid cash builds a config with that exact starting balance.
        let ok = build_config(&json!({ "cash": 25_000.0 })).unwrap();
        assert_eq!(ok.starting_cash, dec!(25000));
        // Absent cash falls back to the shared 10,000 default.
        assert_eq!(build_config(&json!({})).unwrap().starting_cash, dec!(10000));
    }

    /// An absurd period must be a clean JOB.BAD_PARAMS, not a process abort from a
    /// failed `VecDeque::with_capacity(4e9)` allocation.
    #[test]
    fn an_absurd_period_is_rejected_not_aborted() {
        assert!(make_sma(1, 4_000_000_000).is_err(), "huge slow period");
        assert!(
            make_sma(1, MAX_INDICATOR_PERIOD + 1).is_err(),
            "just over the cap"
        );
        assert!(make_sma(2, 50).is_ok(), "a normal pair is fine");
    }

    fn sym() -> Symbol {
        Symbol::new("BTC-USD").unwrap()
    }

    /// A bar at `secs` with a distinct open and close, so a real trade moves
    /// equity rather than round-tripping at one price.
    fn bar_at(secs: i64, close: f64) -> Bar {
        let c = Decimal::try_from(close).unwrap();
        Bar::new(
            Venue::Coinbase,
            sym(),
            Timeframe::H1,
            Utc.timestamp_opt(secs, 0).unwrap(),
            Price(c - dec!(1)),
            Price(c + dec!(1)),
            Price(c - dec!(2)),
            Price(c),
            Quantity(dec!(1)),
        )
    }

    /// A catalogue with a sine-wave price so the SMA cross actually trades.
    async fn seeded_catalog() -> (tempfile::TempDir, Catalog) {
        let dir = tempfile::tempdir().unwrap();
        let catalog = Catalog::new(dir.path());
        let start = Utc
            .with_ymd_and_hms(2024, 1, 1, 0, 0, 0)
            .unwrap()
            .timestamp();
        let bars: Vec<Bar> = (0..300)
            .map(|i| bar_at(start + i * 3600, 100.0 + (i as f64 / 8.0).sin() * 20.0))
            .collect();
        catalog.write(&bars).await.unwrap();
        (dir, catalog)
    }

    async fn wait(jobs: &Jobs, id: &str) -> crate::server::jobs::JobRecord {
        for _ in 0..400 {
            let rec = jobs.get(id).unwrap();
            if rec.state.is_terminal() {
                return rec;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("job never finished");
    }

    #[tokio::test]
    async fn a_to_only_window_scopes_the_backtest_bars() {
        // Regression: a `to` with no `from` must scope the replay (open at the
        // epoch, close at `to`) exactly as the CLI's resolve_window does — NOT run
        // over the whole catalogue, which the old `if let Some(from)` did.
        let (_dir, catalog) = seeded_catalog().await;
        let all = load_bars(&catalog, Venue::Coinbase, &sym(), Timeframe::H1, &json!({}))
            .await
            .unwrap();
        assert_eq!(all.len(), 300, "the full catalogue is 300 bars");

        // The bars are hourly from 2024-01-01; cut at 2024-01-06 (~120h in).
        let scoped = load_bars(
            &catalog,
            Venue::Coinbase,
            &sym(),
            Timeframe::H1,
            &json!({ "to": "2024-01-06" }),
        )
        .await
        .unwrap();
        assert!(
            scoped.len() < all.len(),
            "a to-only window must exclude later bars, got {} of {}",
            scoped.len(),
            all.len()
        );
        let cutoff = Utc.with_ymd_and_hms(2024, 1, 6, 0, 0, 0).unwrap();
        assert!(
            scoped.iter().all(|b| b.ts_open < cutoff),
            "every returned bar is before the `to` cutoff"
        );
    }

    #[test]
    fn build_job_maps_the_compute_kinds() {
        assert!(build_job(
            "backtest",
            PathBuf::from("/tmp"),
            Storage::local(std::path::Path::new("/tmp")).unwrap()
        )
        .is_some());
        assert!(build_job(
            "sweep",
            PathBuf::from("/tmp"),
            Storage::local(std::path::Path::new("/tmp")).unwrap()
        )
        .is_some());
        assert!(build_job(
            "compare",
            PathBuf::from("/tmp"),
            Storage::local(std::path::Path::new("/tmp")).unwrap()
        )
        .is_some());
    }

    /// A minimal stored run with a single buy fill at `price` — enough to drive
    /// the compare job.
    fn run_with(id: &str, price: f64) -> RunArtifact {
        use crate::server::runs::{RunFill, RunKind, RunSummary};
        RunArtifact {
            summary: RunSummary {
                id: id.into(),
                kind: RunKind::Backtest,
                symbol: "BTC-USD".into(),
                timeframe: "1h".into(),
                created: Utc.timestamp_opt(1_000, 0).unwrap(),
                ending_equity: 10_500.0,
                total_return: 0.05,
            },
            metrics: json!({ "total_return": 0.05, "sharpe": 1.2 }),
            equity: vec![],
            fills: vec![RunFill {
                ts: Utc.timestamp_opt(1_500, 0).unwrap(),
                side: "buy".into(),
                qty: 0.1,
                price,
                fee: 2.5,
            }],
            decisions: vec![],
            rejections: vec![],
        }
    }

    /// **The compare job over two stored runs** — fully offline: compare reads
    /// artifacts, it does not fetch. B bought 50 bps worse, over a 10 bps
    /// tolerance, so it is a finding, not a failure.
    #[tokio::test]
    async fn compare_job_diffs_two_stored_runs() {
        let dir = tempfile::tempdir().unwrap();
        let store = RunStore::new(dir.path());
        store.write(&run_with("a", 42_000.0)).unwrap();
        store.write(&run_with("b", 42_210.0)).unwrap(); // +50 bps on the buy

        let jobs = Jobs::new();
        let job = build_job(
            "compare",
            dir.path().to_path_buf(),
            Storage::local(dir.path()).unwrap(),
        )
        .unwrap();
        let id = jobs.submit(
            job,
            json!({ "a": "a", "b": "b", "tolerance_bps": 10.0 }),
            "c1",
        );

        let rec = wait(&jobs, &id).await;
        assert_eq!(rec.state, JobState::Succeeded, "{:?}", rec.error);
        let r = rec.result.unwrap();
        assert_eq!(r["a"], "a");
        assert_eq!(r["fills"]["aligned"], true);
        assert_eq!(r["fills"]["pairs"], 1);
        assert_eq!(r["within_tolerance"], false, "50 bps > 10 bps tolerance");
        let mean = r["fills"]["mean_bps"].as_f64().unwrap();
        assert!((mean - 50.0).abs() < 0.5, "≈50 bps, got {mean}");
    }

    #[tokio::test]
    async fn compare_job_rejects_a_missing_run() {
        let dir = tempfile::tempdir().unwrap();
        let jobs = Jobs::new();
        let job = build_job(
            "compare",
            dir.path().to_path_buf(),
            Storage::local(dir.path()).unwrap(),
        )
        .unwrap();
        let id = jobs.submit(job, json!({ "a": "nope", "b": "nope" }), "c2");

        let rec = wait(&jobs, &id).await;
        assert_eq!(rec.state, JobState::Failed);
        assert!(rec.error.unwrap().contains("JOB.BAD_PARAMS"));
    }

    // -- parity job ---------------------------------------------------------

    /// A run carrying `decisions`, otherwise minimal.
    fn run_with_decisions(id: &str, decisions: Vec<DecisionPoint>) -> RunArtifact {
        use crate::server::runs::{RunKind, RunSummary};
        RunArtifact {
            summary: RunSummary {
                id: id.into(),
                kind: RunKind::Paper,
                symbol: "BTC-USD".into(),
                timeframe: "1h".into(),
                created: Utc.timestamp_opt(1_000, 0).unwrap(),
                ending_equity: 10_000.0,
                total_return: 0.0,
            },
            metrics: json!({}),
            equity: vec![],
            fills: vec![],
            decisions,
            rejections: vec![],
        }
    }

    /// Two ticks straddling an hour boundary, so the first `1h` bucket closes
    /// (its `ts_close` is 2024-01-01T01:00:00Z) and the second is withheld.
    fn tick_rows() -> Value {
        let t1 = Utc.timestamp_opt(1_704_067_210, 0).unwrap().to_rfc3339(); // 00:00:10
        let t2 = Utc.timestamp_opt(1_704_070_810, 0).unwrap().to_rfc3339(); // 01:00:10
        json!([
            { "ts": t1, "price": "100", "size": "1" },
            { "ts": t2, "price": "101", "size": "1" },
        ])
    }

    /// The bar close of that single closed bucket.
    fn bar_close() -> DecisionPoint {
        DecisionPoint {
            ts: Utc.timestamp_opt(1_704_070_800, 0).unwrap(),
            target: 0.5,
        }
    }

    /// **The parity job when the replay matches** — a run whose recorded
    /// decision equals what replaying its ticks through the bot produces
    /// reconciles: no divergences.
    #[tokio::test]
    async fn parity_job_reports_identical_when_the_replay_matches() {
        let dir = tempfile::tempdir().unwrap();
        RunStore::new(dir.path())
            .write(&run_with_decisions("r1", vec![bar_close()]))
            .unwrap();

        let jobs = Jobs::new();
        let job = build_job(
            "parity",
            dir.path().to_path_buf(),
            Storage::local(dir.path()).unwrap(),
        )
        .unwrap();
        let id = jobs.submit(
            job,
            json!({ "run": "r1", "bot": "fn config() { #{ instrument: \"BTC-USD\", timeframe: \"1h\" } } fn on_bar(ctx) { 0.5 }", "ticks": tick_rows() }),
            "p1",
        );

        let rec = wait(&jobs, &id).await;
        assert_eq!(rec.state, JobState::Succeeded, "{:?}", rec.error);
        let r = rec.result.unwrap();
        assert_eq!(r["identical"], true, "{r}");
        assert_eq!(r["decisions"], 1);
        assert_eq!(r["divergences"].as_array().unwrap().len(), 0);
    }

    /// **A divergence is flagged** — the run recorded a flat target where the
    /// replay goes long, so the traces disagree at that bar.
    #[tokio::test]
    async fn parity_job_flags_a_divergence() {
        let dir = tempfile::tempdir().unwrap();
        let mut flat = bar_close();
        flat.target = 0.0; // the run stayed flat…
        RunStore::new(dir.path())
            .write(&run_with_decisions("r2", vec![flat]))
            .unwrap();

        let jobs = Jobs::new();
        let job = build_job(
            "parity",
            dir.path().to_path_buf(),
            Storage::local(dir.path()).unwrap(),
        )
        .unwrap();
        let id = jobs.submit(
            job,
            // …but replaying the ticks through this bot goes long.
            json!({ "run": "r2", "bot": "fn config() { #{ instrument: \"BTC-USD\", timeframe: \"1h\" } } fn on_bar(ctx) { 0.5 }", "ticks": tick_rows() }),
            "p2",
        );

        let rec = wait(&jobs, &id).await;
        assert_eq!(rec.state, JobState::Succeeded, "{:?}", rec.error);
        let r = rec.result.unwrap();
        assert_eq!(r["identical"], false);
        let divs = r["divergences"].as_array().unwrap();
        assert_eq!(divs.len(), 1);
        assert_eq!(divs[0]["recorded"], 0.0);
        assert_eq!(divs[0]["replay"], 0.5);
    }

    #[tokio::test]
    async fn parity_job_rejects_a_missing_run() {
        let dir = tempfile::tempdir().unwrap();
        let jobs = Jobs::new();
        let job = build_job(
            "parity",
            dir.path().to_path_buf(),
            Storage::local(dir.path()).unwrap(),
        )
        .unwrap();
        let id = jobs.submit(
            job,
            json!({ "run": "nope", "bot": "fn on_bar(ctx){0.0}", "ticks": tick_rows() }),
            "p3",
        );

        let rec = wait(&jobs, &id).await;
        assert_eq!(rec.state, JobState::Failed);
        assert!(rec.error.unwrap().contains("JOB.BAD_PARAMS"));
    }

    #[tokio::test]
    async fn parity_job_rejects_empty_ticks() {
        let dir = tempfile::tempdir().unwrap();
        RunStore::new(dir.path())
            .write(&run_with_decisions("r3", vec![]))
            .unwrap();

        let jobs = Jobs::new();
        let job = build_job(
            "parity",
            dir.path().to_path_buf(),
            Storage::local(dir.path()).unwrap(),
        )
        .unwrap();
        let id = jobs.submit(
            job,
            json!({ "run": "r3", "bot": "fn on_bar(ctx){0.0}", "ticks": [] }),
            "p4",
        );

        let rec = wait(&jobs, &id).await;
        assert_eq!(rec.state, JobState::Failed);
        assert!(rec.error.unwrap().contains("JOB.BAD_PARAMS"));
    }

    /// **The backtest job over a real catalogue** — fully offline: the built-in
    /// strategy replays stored bars and reports its metrics.
    #[tokio::test]
    async fn backtest_job_runs_the_builtin_strategy() {
        let (dir, _) = seeded_catalog().await;
        let jobs = Jobs::new();
        let job = build_job(
            "backtest",
            dir.path().to_path_buf(),
            Storage::local(dir.path()).unwrap(),
        )
        .unwrap();
        let id = jobs.submit(
            job,
            json!({ "symbol": "BTC-USD", "timeframe": "1h", "fast": 5, "slow": 20 }),
            "bt1",
        );

        let rec = wait(&jobs, &id).await;
        assert_eq!(rec.state, JobState::Succeeded);
        let result = rec.result.unwrap();
        assert_eq!(result["strategy"], "sma_cross(5,20)");
        assert_eq!(result["metrics"]["bars"], 300);
        assert!(result["metrics"]["trades"].as_u64().unwrap() > 0);

        // The run is persisted as an artifact the dashboard can read back.
        let run_id = result["run"].as_str().expect("a run id");
        let store = RunStore::new(dir.path());
        let artifact = store.get(run_id).unwrap().expect("run was written");
        assert_eq!(artifact.summary.symbol, "BTC-USD");
        assert_eq!(artifact.equity.len(), 300, "one equity point per bar");
        assert_eq!(store.list().unwrap().len(), 1);
    }

    /// A Rhai bot runs through the same path as the built-in — inline source,
    /// no file needed.
    #[tokio::test]
    async fn backtest_job_runs_an_inline_bot() {
        let (dir, _) = seeded_catalog().await;
        let jobs = Jobs::new();
        let job = build_job(
            "backtest",
            dir.path().to_path_buf(),
            Storage::local(dir.path()).unwrap(),
        )
        .unwrap();
        // Minimal always-flat bot: valid source, deterministic.
        let bot =
            r#"fn config() { #{ instrument: "BTC-USD", timeframe: "1h" } } fn on_bar(ctx) { 0.0 }"#;
        let id = jobs.submit(job, json!({ "symbol": "BTC-USD", "bot": bot }), "bt2");

        let rec = wait(&jobs, &id).await;
        assert_eq!(rec.state, JobState::Succeeded, "{:?}", rec.error);
        assert_eq!(rec.result.unwrap()["strategy"], "bot");
    }

    /// `fast >= slow` would panic `SmaCross::new` on a spawned task; the job
    /// must reject it cleanly as a failure, not strand itself in RUNNING.
    #[tokio::test]
    async fn backtest_job_rejects_fast_not_less_than_slow() {
        let (dir, _) = seeded_catalog().await;
        let jobs = Jobs::new();
        let job = build_job(
            "backtest",
            dir.path().to_path_buf(),
            Storage::local(dir.path()).unwrap(),
        )
        .unwrap();
        let id = jobs.submit(
            job,
            json!({ "symbol": "BTC-USD", "fast": 50, "slow": 20 }),
            "bt3",
        );

        let rec = wait(&jobs, &id).await;
        assert_eq!(rec.state, JobState::Failed);
        assert!(rec.error.unwrap().contains("JOB.BAD_PARAMS"));
    }

    /// An empty catalogue is `JOB.NO_DATA`, never a flat backtest.
    #[tokio::test]
    async fn backtest_job_reports_no_data_for_an_empty_catalogue() {
        let dir = tempfile::tempdir().unwrap();
        let jobs = Jobs::new();
        let job = build_job(
            "backtest",
            dir.path().to_path_buf(),
            Storage::local(dir.path()).unwrap(),
        )
        .unwrap();
        let id = jobs.submit(job, json!({ "symbol": "BTC-USD" }), "bt4");

        let rec = wait(&jobs, &id).await;
        assert_eq!(rec.state, JobState::Failed);
        assert!(rec.error.unwrap().contains("JOB.NO_DATA"));
    }

    /// **The sweep job** ranks a grid by Sharpe, best first, evaluating only the
    /// valid `fast < slow` pairs.
    #[tokio::test]
    async fn sweep_job_ranks_the_grid_best_first() {
        let (dir, _) = seeded_catalog().await;
        let jobs = Jobs::new();
        let job = build_job(
            "sweep",
            dir.path().to_path_buf(),
            Storage::local(dir.path()).unwrap(),
        )
        .unwrap();
        let id = jobs.submit(
            job,
            json!({ "symbol": "BTC-USD", "fast": [5, 10], "slow": [20, 30] }),
            "sw1",
        );

        let rec = wait(&jobs, &id).await;
        assert_eq!(rec.state, JobState::Succeeded);
        let result = rec.result.unwrap();
        // Four combinations, all with fast < slow.
        assert_eq!(result["evaluated"], 4);
        let rows = result["results"].as_array().unwrap();
        assert_eq!(rows.len(), 4);
        // Ranked by Sharpe descending.
        let sharpes: Vec<f64> = rows.iter().map(|r| r["sharpe"].as_f64().unwrap()).collect();
        assert!(
            sharpes.windows(2).all(|w| w[0] >= w[1]),
            "results must be sorted by Sharpe descending: {sharpes:?}"
        );
        assert_eq!(result["best"], rows[0]);
    }

    /// The sweep runs the combos in PARALLEL (rayon), so it must stay
    /// deterministic: two runs of the same grid produce byte-identical, identically
    /// ordered results — `par_iter().collect()` preserves combo order and each
    /// backtest is pure over the shared bars, so parallelism cannot reorder or
    /// perturb the ranking.
    #[tokio::test]
    async fn sweep_is_deterministic_across_parallel_runs() {
        let params = json!({ "symbol": "BTC-USD", "fast": [3, 5, 8], "slow": [13, 21, 34] });
        let run_once = || async {
            let (dir, _) = seeded_catalog().await;
            let jobs = Jobs::new();
            let job = build_job(
                "sweep",
                dir.path().to_path_buf(),
                Storage::local(dir.path()).unwrap(),
            )
            .unwrap();
            let id = jobs.submit(job, params.clone(), "det");
            let rec = wait(&jobs, &id).await;
            assert_eq!(rec.state, JobState::Succeeded);
            rec.result.unwrap()
        };
        let a = run_once().await;
        let b = run_once().await;
        assert_eq!(
            a["results"], b["results"],
            "the parallel sweep must be deterministic across runs"
        );
        // And it evaluated every valid pair (all 9 have fast < slow).
        assert_eq!(a["evaluated"], 9);
    }

    /// A grid whose every pair has `fast >= slow` has nothing to evaluate.
    #[tokio::test]
    async fn sweep_job_rejects_a_grid_with_no_valid_pair() {
        let (dir, _) = seeded_catalog().await;
        let jobs = Jobs::new();
        let job = build_job(
            "sweep",
            dir.path().to_path_buf(),
            Storage::local(dir.path()).unwrap(),
        )
        .unwrap();
        let id = jobs.submit(
            job,
            json!({ "symbol": "BTC-USD", "fast": [50], "slow": [20] }),
            "sw2",
        );

        let rec = wait(&jobs, &id).await;
        assert_eq!(rec.state, JobState::Failed);
        assert!(rec.error.unwrap().contains("JOB.BAD_PARAMS"));
    }

    #[test]
    fn parse_grid_takes_a_scalar_or_a_list() {
        assert_eq!(parse_grid(&json!({ "fast": 7 }), "fast").unwrap(), vec![7]);
        assert_eq!(
            parse_grid(&json!({ "fast": [1, 2, 3] }), "fast").unwrap(),
            vec![1, 2, 3]
        );
        assert!(parse_grid(&json!({}), "fast").is_err());
        assert!(parse_grid(&json!({ "fast": [] }), "fast").is_err());
        assert!(parse_grid(&json!({ "fast": "nope" }), "fast").is_err());
    }
}
