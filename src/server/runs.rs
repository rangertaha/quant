//! Run artifacts: the identically-shaped record every mode writes.
//!
//! A backtest, a paper session, and a live session each produce the same thing
//! — metrics, an equity curve, fills, a decision trace — keyed by a run id.
//! That sameness is the whole reason **one dashboard renders all three modes**
//! (docs/planning/ui.md): reviewing a backtest and watching live trading are the same
//! screen pointed at a different run.
//!
//! Artifacts are written under `<data_dir>/runs/<id>/`:
//!
//! ```text
//! runs/bt_2024.../meta.json           # the summary, read by the run list
//! runs/bt_2024.../run.json            # the header: summary + metrics (arrays empty)
//! runs/bt_2024.../equity.ndjson       # the growing rows, one JSON object per line
//! runs/bt_2024.../fills.ndjson
//! runs/bt_2024.../decisions.ndjson
//! runs/bt_2024.../rejections.ndjson
//! ```
//!
//! `meta.json` is split out so listing every run does not deserialize every
//! equity curve — the list view stays cheap no matter how many runs accrue.
//!
//! **Append-only rows.** The growing arrays (equity/fills/decisions/rejections)
//! live in per-type NDJSON sidecars so a LIVE recorder appends only the new rows
//! each bar — O(new) — instead of rewriting the whole growing artifact every bar
//! (O(bars) per bar → O(bars²) over a session). Only the small `run.json` header
//! (summary + metrics) is rewritten. [`RunStore::get`] reconstructs the full
//! artifact from the header + sidecars, and is BACKWARD-COMPATIBLE: an old
//! `run.json` that still carries the full arrays (and has no sidecars) reads
//! exactly as before.
//!
//! The store holds no clock: a caller stamps `created` and mints the id. Keeping
//! ambient time out of here is what lets it be tested deterministically.

use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::core::{Error, Result};

/// Which mode produced a run. The dashboard renders all three identically; only
/// a live run also subscribes to the event stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RunKind {
    Backtest,
    Paper,
    Live,
}

impl RunKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            RunKind::Backtest => "backtest",
            RunKind::Paper => "paper",
            RunKind::Live => "live",
        }
    }
}

/// The cheap summary shown in the run list. A superset of it lives in the full
/// artifact, but this is what `meta.json` holds so a list never loads a curve.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunSummary {
    pub id: String,
    pub kind: RunKind,
    pub symbol: String,
    pub timeframe: String,
    pub created: DateTime<Utc>,
    /// Where equity ended, for an at-a-glance list.
    pub ending_equity: f64,
    pub total_return: f64,
}

/// One point on the equity curve. Timestamped, so the dashboard can align it
/// with the price chart's time scale rather than plotting against a bare index.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EquityPoint {
    pub ts: DateTime<Utc>,
    pub equity: f64,
}

/// A fill, in the shape the chart marks it with — a buy or sell arrow at a
/// price and time. Decoupled from the engine's `Fill` so the artifact format
/// does not move every time the internal type does.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunFill {
    pub ts: DateTime<Utc>,
    /// "buy" or "sell".
    pub side: String,
    pub qty: f64,
    pub price: f64,
    pub fee: f64,
}

/// One decision: the target a bot emitted at a bar close. The overlay that lets
/// you see *why* a fill happened.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DecisionPoint {
    pub ts: DateTime<Utc>,
    pub target: f64,
}

/// The complete run artifact.
///
/// `metrics` is a free-form JSON object rather than the engine's `Metrics`
/// struct, deliberately: the dashboard reads it as a bag of labelled numbers,
/// and pinning the artifact schema to an internal type would break stored runs
/// every time that type gains a field.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunArtifact {
    #[serde(flatten)]
    pub summary: RunSummary,
    pub metrics: serde_json::Value,
    pub equity: Vec<EquityPoint>,
    pub fills: Vec<RunFill>,
    pub decisions: Vec<DecisionPoint>,
    /// Orders the risk gate refused, by code — surfaced so a flat backtest is
    /// distinguishable from a blocked one.
    #[serde(default)]
    pub rejections: Vec<RejectionPoint>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RejectionPoint {
    pub ts: DateTime<Utc>,
    pub code: String,
}

impl RunArtifact {
    /// Build an artifact from a backtest's result.
    ///
    /// The one place the engine's result shape is mapped into the dashboard's:
    /// equity is timestamped by zipping it with the bars it was measured over,
    /// fills and decisions are flattened to plain numbers, and metrics are
    /// spread into a labelled object by hand (the engine `Metrics` type is not
    /// `Serialize`, and pinning the artifact to it would be the coupling this
    /// module exists to avoid). The paper and live paths will grow their own
    /// builders producing the SAME shape — that sameness is the point.
    pub fn from_backtest(
        id: impl Into<String>,
        symbol: impl Into<String>,
        timeframe: impl Into<String>,
        created: DateTime<Utc>,
        bars: &[crate::core::Bar],
        result: &crate::backtest::BacktestResult,
    ) -> Self {
        use rust_decimal::prelude::ToPrimitive;

        let metrics = metrics_json(&result.metrics);

        // Equity is one value per bar; timestamp each by the bar it closed on.
        let equity = bars
            .iter()
            .zip(result.equity.iter())
            .map(|(bar, eq)| EquityPoint {
                ts: bar.ts_close,
                equity: eq.to_f64().unwrap_or(0.0),
            })
            .collect();

        let fills = result
            .fills
            .iter()
            .map(|f| RunFill {
                ts: f.ts,
                side: match f.side {
                    crate::core::event::Side::Buy => "buy".into(),
                    crate::core::event::Side::Sell => "sell".into(),
                },
                qty: f.qty.0.to_f64().unwrap_or(0.0),
                price: f.price.0.to_f64().unwrap_or(0.0),
                fee: f.fee.0.to_f64().unwrap_or(0.0),
            })
            .collect();

        let decisions = result
            .decisions
            .iter()
            .map(|d| DecisionPoint {
                ts: d.bar_close,
                target: d.target,
            })
            .collect();

        let rejections = result
            .rejections
            .iter()
            .map(|(ts, code)| RejectionPoint {
                ts: *ts,
                code: (*code).to_string(),
            })
            .collect();

        let m = &result.metrics;
        RunArtifact {
            summary: RunSummary {
                id: id.into(),
                kind: RunKind::Backtest,
                symbol: symbol.into(),
                timeframe: timeframe.into(),
                created,
                ending_equity: m.ending_equity,
                total_return: m.total_return,
            },
            metrics,
            equity,
            fills,
            decisions,
            rejections,
        }
    }

    /// Build an artifact from a live *session* — paper or live — that has
    /// already accumulated its equity curve, fills, and decisions.
    ///
    /// This is the counterpart to `from_backtest` the module docs promised: a
    /// paper session and a live session produce the SAME shape as a backtest,
    /// which is exactly why one dashboard renders all three. Metrics are the
    /// same `Metrics::compute` the backtest uses, so a paper run's Sharpe and
    /// drawdown are computed identically to a backtest's — not a parallel,
    /// drifting implementation.
    #[allow(clippy::too_many_arguments)]
    pub fn from_session(
        id: impl Into<String>,
        kind: RunKind,
        symbol: impl Into<String>,
        timeframe: impl Into<String>,
        created: DateTime<Utc>,
        equity: Vec<EquityPoint>,
        fills: Vec<RunFill>,
        decisions: Vec<DecisionPoint>,
        metrics: &crate::backtest::Metrics,
    ) -> Self {
        RunArtifact {
            summary: RunSummary {
                id: id.into(),
                kind,
                symbol: symbol.into(),
                timeframe: timeframe.into(),
                created,
                ending_equity: metrics.ending_equity,
                total_return: metrics.total_return,
            },
            metrics: metrics_json(metrics),
            equity,
            fills,
            decisions,
            rejections: Vec::new(),
        }
    }
}

/// Metrics compared by `quant compare`, in the order they are shown. A curated
/// subset of the metrics object — the outcome numbers that decide whether a
/// paper run tracks its backtest closely enough to promote.
const COMPARED_METRICS: &[&str] = &[
    "total_return",
    "ending_equity",
    "sharpe",
    "max_drawdown",
    "win_rate",
    "gross_pnl",
    "fees",
    "cost_ratio",
    "trades",
    "round_trips",
];

/// The outcome comparison between two runs — the core of `quant compare`.
///
/// Where [`crate::backtest::compare_parity`] asks "did the two make the same
/// *decisions*?", this asks "given what they did, how different were the
/// *outcomes*?" — the P&L-and-slippage view that gates a paper run against its
/// backtest. Run A is the baseline (typically the backtest); B is measured
/// against it.
#[derive(Debug, Clone, PartialEq)]
pub struct RunComparison {
    pub a_id: String,
    pub b_id: String,
    /// Labelled-metric deltas, in `COMPARED_METRICS` order, skipping any a run
    /// does not carry.
    pub metrics: Vec<MetricDelta>,
    /// Fill-level alignment and execution slippage — or a note that the fill
    /// sequences diverged, in which case slippage is undefined.
    pub fills: FillComparison,
}

/// One metric, side by side. `delta` is B − A.
#[derive(Debug, Clone, PartialEq)]
pub struct MetricDelta {
    pub key: String,
    pub a: f64,
    pub b: f64,
}

impl MetricDelta {
    pub fn delta(&self) -> f64 {
        self.b - self.a
    }
}

/// Fills paired one-to-one and measured, or found not to line up.
#[derive(Debug, Clone, PartialEq)]
pub enum FillComparison {
    /// The fill sequences matched in count and side; slippage was measured.
    Aligned(Slippage),
    /// The fill sequences differ — a different count, or a different side at
    /// index `at`. Outcomes are not comparable at the fill level because the
    /// runs took different actions; `verify-parity` is the tool for that.
    Diverged {
        a_fills: usize,
        b_fills: usize,
        at: Option<usize>,
    },
}

/// Execution slippage of B relative to A, over paired fills. "Worse" means B
/// paid more on a buy or received less on a sell, and is the positive
/// direction throughout.
#[derive(Debug, Clone, PartialEq)]
pub struct Slippage {
    pub pairs: usize,
    /// Mean per-fill slippage, in basis points of A's fill price.
    pub mean_bps: f64,
    /// The single largest slippage by magnitude, signed.
    pub worst_bps: f64,
    /// Summed cost difference, `per_unit × qty`, in quote units (A's quantity
    /// as the reference).
    pub notional: f64,
    /// Total fee difference, B − A, in quote units.
    pub fee_diff: f64,
}

impl RunArtifact {
    /// Compare this run (the baseline, A) against a candidate (B).
    ///
    /// Outcome comparison — metric deltas plus fill-level execution slippage of
    /// B versus A. Fills are paired in order; if their count or sides differ the
    /// runs diverged and slippage is left undefined (that is a *decision*
    /// difference, which `verify-parity` measures).
    pub fn compare(&self, other: &RunArtifact) -> RunComparison {
        let metrics = COMPARED_METRICS
            .iter()
            .filter_map(|&key| {
                let a = self.metrics.get(key).and_then(|v| v.as_f64())?;
                let b = other.metrics.get(key).and_then(|v| v.as_f64())?;
                Some(MetricDelta {
                    key: key.to_string(),
                    a,
                    b,
                })
            })
            .collect();

        RunComparison {
            a_id: self.summary.id.clone(),
            b_id: other.summary.id.clone(),
            metrics,
            fills: compare_fills(&self.fills, &other.fills),
        }
    }

    /// This run's recorded decisions, in the shape the parity check diffs.
    ///
    /// A run stores decisions as `DecisionPoint { ts, target }`; the parity
    /// check speaks `backtest::Decision { bar_close, target }`. Same trace, and
    /// `ts` *is* the bar close (that is when a decision is emitted), so the map
    /// is a rename, not a reinterpretation.
    pub fn decision_trace(&self) -> Vec<crate::backtest::Decision> {
        self.decisions
            .iter()
            .map(|d| crate::backtest::Decision {
                bar_close: d.ts,
                target: d.target,
            })
            .collect()
    }

    /// Verify this recorded run against a fresh replay's decision trace.
    ///
    /// The stronger form of the parity gate. `verify-parity` today replays a
    /// script against *itself* — it catches nondeterminism in the replay path,
    /// but not the failure that actually matters: a live or paper run that
    /// decided differently than a backtest would on the same bars. Diffing a
    /// *recorded* run's trace against a replay of its ticks closes that gap —
    /// the run is A (what happened), the replay is B (what the code says should
    /// have). Equality is exact, as in [`crate::backtest::compare_parity`]: the
    /// two targets come from identical arithmetic, so any difference is real.
    pub fn verify_replay(
        &self,
        replay: &[crate::backtest::Decision],
    ) -> crate::backtest::ParityReport {
        crate::backtest::compare_parity(&self.decision_trace(), replay)
    }
}

/// Pair two fill sequences and measure B's slippage against A. A count or side
/// mismatch is a divergence, not a slippage — the runs did different things.
fn compare_fills(a: &[RunFill], b: &[RunFill]) -> FillComparison {
    if a.len() != b.len() {
        return FillComparison::Diverged {
            a_fills: a.len(),
            b_fills: b.len(),
            at: None,
        };
    }
    let (mut sum_bps, mut worst, mut notional, mut fee_diff) = (0.0, 0.0f64, 0.0, 0.0);
    for (i, (fa, fb)) in a.iter().zip(b.iter()).enumerate() {
        if fa.side != fb.side {
            return FillComparison::Diverged {
                a_fills: a.len(),
                b_fills: b.len(),
                at: Some(i),
            };
        }
        // Per-unit cost B bears over A. On a sell, receiving less is worse; on a
        // buy, paying more is worse — both positive.
        let per_unit = if fa.side == "sell" {
            fa.price - fb.price
        } else {
            fb.price - fa.price
        };
        let bps = if fa.price != 0.0 {
            per_unit / fa.price * 10_000.0
        } else {
            0.0
        };
        sum_bps += bps;
        if bps.abs() > worst.abs() {
            worst = bps;
        }
        notional += per_unit * fa.qty;
        fee_diff += fb.fee - fa.fee;
    }
    let pairs = a.len();
    FillComparison::Aligned(Slippage {
        pairs,
        mean_bps: if pairs > 0 {
            sum_bps / pairs as f64
        } else {
            0.0
        },
        worst_bps: worst,
        notional,
        fee_diff,
    })
}

/// Spread an engine `Metrics` into the dashboard's labelled-number object.
///
/// One mapping, shared by every run kind, so a backtest and a paper session
/// present metrics under the same keys. The engine type is not `Serialize` on
/// purpose — pinning the artifact schema to it would break stored runs whenever
/// it gains a field — so the mapping is explicit here.
fn metrics_json(m: &crate::backtest::Metrics) -> serde_json::Value {
    serde_json::json!({
        "bars": m.bars,
        "trades": m.trades,
        "round_trips": m.round_trips,
        "starting_equity": m.starting_equity,
        "ending_equity": m.ending_equity,
        "total_return": m.total_return,
        "max_drawdown": m.max_drawdown,
        "sharpe": m.sharpe,
        "fees": m.fees,
        "gross_pnl": m.gross_pnl,
        "cost_ratio": m.cost_ratio,
        "win_rate": m.win_rate,
        "time_in_market": m.time_in_market,
    })
}

/// Persists and reads run artifacts under `<data_dir>/runs/`.
pub struct RunStore {
    root: PathBuf,
}

impl RunStore {
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        RunStore {
            root: data_dir.into().join("runs"),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn dir(&self, id: &str) -> PathBuf {
        self.root.join(id)
    }
}

/// Whether `id` is a single, safe path component — the guard against directory
/// traversal.
///
/// A run id arrives straight off the wire on the **public** `GET /runs/{id}`
/// route, and axum percent-decodes the captured segment *after* routing, so a
/// request like `/runs/..%2F..%2Fetc` would otherwise reach `root.join("../../etc")`
/// and escape the runs directory. An id is safe iff it is exactly one `Normal`
/// path component (no `/` or `\`, not `.`/`..`, non-empty) — anything else is
/// treated as unknown, never opened.
fn is_safe_id(id: &str) -> bool {
    let mut comps = std::path::Path::new(id).components();
    matches!(
        (comps.next(), comps.next()),
        (Some(std::path::Component::Normal(c)), None) if c == std::ffi::OsStr::new(id)
    )
}

impl RunStore {
    /// Write a run artifact, both its summary and its full body.
    ///
    /// Overwrites an existing run of the same id — a re-run under a fixed id is
    /// a correction, not a duplicate.
    ///
    /// Crash-safe: the **body is written before the index**, and each file is
    /// written to a temp path then atomically renamed. `list()` reads
    /// `meta.json` and `get()` reads `run.json`, so a summary must never become
    /// visible before the body it points at is durable — otherwise a crash
    /// between the two writes would leave a run that lists but cannot be opened.
    /// The temp-and-rename also means a correction re-run can never leave a
    /// half-written `run.json` that `get()` hard-errors on: a reader sees either
    /// the old complete file or the new one.
    pub fn write(&self, artifact: &RunArtifact) -> Result<()> {
        let dir = self.checked_dir(&artifact.summary.id)?;
        // Body (the sidecar rows) BEFORE the index (run.json header + meta.json),
        // so a crash never leaves a summary pointing at rows that are not there.
        // One-shot: rewrite each sidecar in full (atomic), replacing any stale copy.
        write_ndjson(&dir.join("equity.ndjson"), &artifact.equity)?;
        write_ndjson(&dir.join("fills.ndjson"), &artifact.fills)?;
        write_ndjson(&dir.join("decisions.ndjson"), &artifact.decisions)?;
        write_ndjson(&dir.join("rejections.ndjson"), &artifact.rejections)?;
        self.write_header(artifact)
    }

    /// Append new history rows to the sidecars — O(new), the live recorder's
    /// per-bar path. The header must be (re)written separately with
    /// [`Self::write_header`] once the run is meant to be discoverable.
    pub fn append_rows(
        &self,
        id: &str,
        equity: &[EquityPoint],
        fills: &[RunFill],
        decisions: &[DecisionPoint],
    ) -> Result<()> {
        let dir = self.checked_dir(id)?;
        append_ndjson(&dir.join("equity.ndjson"), equity)?;
        append_ndjson(&dir.join("fills.ndjson"), fills)?;
        append_ndjson(&dir.join("decisions.ndjson"), decisions)?;
        Ok(())
    }

    /// Write only the small header — `run.json` (summary + metrics, arrays emptied
    /// because the rows live in the sidecars) and `meta.json` (the list index).
    /// O(1) regardless of session length.
    pub fn write_header(&self, artifact: &RunArtifact) -> Result<()> {
        let dir = self.checked_dir(&artifact.summary.id)?;
        // The header carries the summary + metrics but NOT the rows.
        let header = RunArtifact {
            summary: artifact.summary.clone(),
            metrics: artifact.metrics.clone(),
            equity: Vec::new(),
            fills: Vec::new(),
            decisions: Vec::new(),
            rejections: Vec::new(),
        };
        let bytes = serde_json::to_vec_pretty(&header).map_err(json_err)?;
        write_atomic(&dir.join("run.json"), &bytes)?;
        let meta = serde_json::to_vec_pretty(&artifact.summary).map_err(json_err)?;
        write_atomic(&dir.join("meta.json"), &meta)?;
        Ok(())
    }

    /// Validate the id and prepare the run directory. `write_atomic` fsyncs each
    /// file's parent (this dir), but not `root`, so a power loss right after the
    /// file writes could lose the whole dir even though the files were durable —
    /// fsync `root` here so the new directory entry survives.
    fn checked_dir(&self, id: &str) -> Result<PathBuf> {
        if !is_safe_id(id) {
            return Err(Error::Other(anyhow::anyhow!(
                "refusing to write run with unsafe id {id:?} (must be one path component)"
            )));
        }
        let dir = self.dir(id);
        fs::create_dir_all(&dir)?;
        fsync_dir(&self.root);
        Ok(dir)
    }

    /// Every run's summary, newest first.
    ///
    /// A run directory without a readable `meta.json` is skipped, not fatal: a
    /// half-written run (killed mid-write) must not break the list for every
    /// other run.
    pub fn list(&self) -> Result<Vec<RunSummary>> {
        if !self.root.exists() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        for entry in fs::read_dir(&self.root)? {
            let path = entry?.path();
            if !path.is_dir() {
                continue;
            }
            let meta = path.join("meta.json");
            let Ok(bytes) = fs::read(&meta) else {
                continue;
            };
            match serde_json::from_slice::<RunSummary>(&bytes) {
                Ok(summary) => out.push(summary),
                Err(e) => tracing::warn!(run = ?path, "skipping unreadable run meta: {e}"),
            }
        }
        // Newest first — the run you just produced is the one you want to see.
        out.sort_by_key(|s| std::cmp::Reverse(s.created));
        Ok(out)
    }

    /// The full artifact for a run, or `None` if the id is unknown.
    pub fn get(&self, id: &str) -> Result<Option<RunArtifact>> {
        // An unsafe id (path separators, `..`) is treated as unknown — never
        // joined into a path that could escape the runs root.
        if !is_safe_id(id) {
            return Ok(None);
        }
        let dir = self.dir(id);
        let bytes = match fs::read(dir.join("run.json")) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let mut artifact: RunArtifact = serde_json::from_slice(&bytes).map_err(json_err)?;
        // Reconstruct the growing arrays from the sidecars. A present sidecar
        // OVERRIDES the (empty, in the split format) run.json array. Its ABSENCE —
        // an old run.json that still carries the full arrays — leaves them as read,
        // so old runs stay readable unchanged.
        if let Some(v) = read_ndjson(&dir.join("equity.ndjson"))? {
            artifact.equity = v;
        }
        if let Some(v) = read_ndjson(&dir.join("fills.ndjson"))? {
            artifact.fills = v;
        }
        if let Some(v) = read_ndjson(&dir.join("decisions.ndjson"))? {
            artifact.decisions = v;
        }
        if let Some(v) = read_ndjson(&dir.join("rejections.ndjson"))? {
            artifact.rejections = v;
        }
        Ok(Some(artifact))
    }
}

/// Write `rows` as NDJSON (one JSON object per line) atomically — a full rewrite,
/// for the one-shot path.
fn write_ndjson<T: Serialize>(path: &Path, rows: &[T]) -> Result<()> {
    let mut buf = Vec::new();
    for row in rows {
        buf.append(&mut serde_json::to_vec(row).map_err(json_err)?);
        buf.push(b'\n');
    }
    write_atomic(path, &buf)
}

/// Append `rows` as NDJSON lines to `path` (creating it), fsync'd so earlier bars'
/// rows survive a crash. Not atomic-whole-file like [`write_atomic`], but the run
/// artifact is a display record (the event store is the durable money log), and a
/// crash can only tear the final line — which [`read_ndjson`] skips.
fn append_ndjson<T: Serialize>(path: &Path, rows: &[T]) -> Result<()> {
    if rows.is_empty() {
        return Ok(());
    }
    use std::io::Write;
    let mut buf = Vec::new();
    for row in rows {
        buf.append(&mut serde_json::to_vec(row).map_err(json_err)?);
        buf.push(b'\n');
    }
    let mut f = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    f.write_all(&buf)?;
    f.sync_data()?;
    Ok(())
}

/// Read an NDJSON sidecar into a vector, or `None` if the file does not exist (an
/// old run with no sidecars). A line that fails to parse — a torn final line from
/// a crash mid-append — is skipped, not fatal.
fn read_ndjson<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<Vec<T>>> {
    let bytes = match fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let mut out = Vec::new();
    for line in bytes.split(|&b| b == b'\n') {
        if line.is_empty() {
            continue;
        }
        match serde_json::from_slice(line) {
            Ok(row) => out.push(row),
            Err(e) => tracing::warn!(?path, "skipping unparseable run row (torn line?): {e}"),
        }
    }
    Ok(Some(out))
}

fn json_err(e: serde_json::Error) -> Error {
    Error::Other(anyhow::anyhow!("run artifact JSON: {e}"))
}

/// Write `bytes` to `path` atomically: to a sibling temp file that is fsync'd,
/// then renamed over `path`, then the parent DIRECTORY is fsync'd so the new
/// directory entry is durable. Rename is atomic on the same filesystem, so a
/// reader (and a crash) sees either the old complete file or the new one, never
/// a torn write; the directory fsync is what makes the body-before-index ordering
/// survive a power loss (without it the rename may not be durable, re-opening the
/// "lists but cannot be opened" window the ordering exists to close). The temp
/// file sits beside the target so the rename stays within one filesystem.
///
/// The temp name is unique per call (a random suffix), not just `path` with a
/// fixed `.tmp` extension: two concurrent callers targeting the SAME `path`
/// (e.g. two writers to the same signal/year file — a known, separately
/// tracked gap, see the write-lock backlog) must never share a temp file. A
/// shared, fixed temp name would let their `write_all`/`sync_all`/`rename`
/// calls interleave into the same inode, producing a torn write that then gets
/// renamed OVER the good file — corrupting the "winning" write, which is worse
/// than the known race's lost update. A unique name turns that into two
/// harmless independent temp files, each internally atomic; the race over
/// which one's `rename` lands last is the pre-existing, tracked concern, not a
/// new corruption source.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let file_name = path.file_name().and_then(|f| f.to_str()).unwrap_or("file");
    let tmp = path.with_file_name(format!("{file_name}.{}.tmp", uuid::Uuid::new_v4()));
    {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    fs::rename(&tmp, path)?;
    // Persist the rename itself: fsync the containing directory.
    if let Some(dir) = path.parent() {
        fsync_dir(dir);
    }
    Ok(())
}

/// Best-effort fsync of a directory so a newly-created entry inside it (a renamed
/// file, or a freshly-made subdirectory) is durable across a power loss.
///
/// Best-effort by design: some filesystems don't support directory fsync, and a
/// failure here must never fail a write whose file data is already durable.
fn fsync_dir(dir: &Path) {
    if let Ok(d) = fs::File::open(dir) {
        let _ = d.sync_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use serde_json::json;

    fn t(secs: i64) -> DateTime<Utc> {
        Utc.timestamp_opt(secs, 0).single().unwrap()
    }

    fn artifact(id: &str, kind: RunKind, created: i64) -> RunArtifact {
        RunArtifact {
            summary: RunSummary {
                id: id.into(),
                kind,
                symbol: "BTC-USD".into(),
                timeframe: "1h".into(),
                created: t(created),
                ending_equity: 10_500.0,
                total_return: 0.05,
            },
            metrics: json!({ "sharpe": 1.2, "max_drawdown": 0.08, "trades": 12 }),
            equity: vec![
                EquityPoint {
                    ts: t(created),
                    equity: 10_000.0,
                },
                EquityPoint {
                    ts: t(created + 3600),
                    equity: 10_500.0,
                },
            ],
            fills: vec![RunFill {
                ts: t(created + 1800),
                side: "buy".into(),
                qty: 0.1,
                price: 42_000.0,
                fee: 2.5,
            }],
            decisions: vec![DecisionPoint {
                ts: t(created),
                target: 1.0,
            }],
            rejections: vec![],
        }
    }

    #[test]
    fn a_run_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let store = RunStore::new(dir.path());
        let run = artifact("bt_1", RunKind::Backtest, 1_000);

        store.write(&run).unwrap();
        let read = store.get("bt_1").unwrap().unwrap();
        assert_eq!(read, run);
    }

    /// BACKWARD COMPATIBILITY: a run written in the OLD format — the full arrays
    /// inside `run.json`, no sidecars — still reads correctly. `get` keeps the
    /// run.json arrays when a sidecar is absent.
    #[test]
    fn an_old_full_array_run_json_still_reads() {
        let dir = tempfile::tempdir().unwrap();
        let store = RunStore::new(dir.path());
        let run = artifact("bt_old", RunKind::Backtest, 1_000);
        // Old layout: the whole artifact serialized into run.json, and NO sidecars.
        let run_dir = dir.path().join("runs").join("bt_old");
        fs::create_dir_all(&run_dir).unwrap();
        fs::write(
            run_dir.join("run.json"),
            serde_json::to_vec_pretty(&run).unwrap(),
        )
        .unwrap();
        fs::write(
            run_dir.join("meta.json"),
            serde_json::to_vec_pretty(&run.summary).unwrap(),
        )
        .unwrap();

        assert_eq!(store.get("bt_old").unwrap().unwrap(), run);
    }

    /// A torn final sidecar line — what a crash mid-append leaves — is skipped, not
    /// fatal: `get` returns the valid rows.
    #[test]
    fn a_torn_sidecar_line_is_skipped_not_fatal() {
        let dir = tempfile::tempdir().unwrap();
        let store = RunStore::new(dir.path());
        let run = artifact("live_torn", RunKind::Live, 2_000); // 2 equity points
        store.write(&run).unwrap();

        // Append a truncated JSON fragment (no newline), as a crash mid-append would.
        use std::io::Write;
        let eq = dir
            .path()
            .join("runs")
            .join("live_torn")
            .join("equity.ndjson");
        let mut f = fs::OpenOptions::new().append(true).open(&eq).unwrap();
        f.write_all(b"{\"ts\":\"brok").unwrap();

        assert_eq!(
            store.get("live_torn").unwrap().unwrap().equity.len(),
            2,
            "the torn line is skipped; the valid rows survive"
        );
    }

    /// `append_rows` extends the sidecars; `get` reconstructs the combined artifact
    /// — the incremental (live) write path.
    #[test]
    fn append_rows_extends_a_run() {
        let dir = tempfile::tempdir().unwrap();
        let store = RunStore::new(dir.path());
        let mut run = artifact("live_app", RunKind::Live, 3_000);
        store.write(&run).unwrap();

        let extra = EquityPoint {
            ts: t(3_000 + 7200),
            equity: 11_000.0,
        };
        store
            .append_rows("live_app", std::slice::from_ref(&extra), &[], &[])
            .unwrap();
        run.equity.push(extra);

        assert_eq!(store.get("live_app").unwrap().unwrap(), run);
    }

    #[test]
    fn an_unknown_run_is_none_not_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let store = RunStore::new(dir.path());
        assert!(store.get("nope").unwrap().is_none());
    }

    /// A traversal id off the public `GET /runs/{id}` route must never escape the
    /// runs root. `get()` treats an unsafe id as unknown, and `write()` refuses
    /// it — so a planted `run.json` outside `runs/` stays unreachable.
    #[test]
    fn a_traversal_id_cannot_escape_the_runs_root() {
        let dir = tempfile::tempdir().unwrap();
        // Plant a valid run.json one level ABOVE the runs root (a sibling app dir).
        let outside = dir.path().join("secret");
        fs::create_dir_all(&outside).unwrap();
        let planted = artifact("planted", RunKind::Backtest, 1);
        fs::write(
            outside.join("run.json"),
            serde_json::to_vec(&planted).unwrap(),
        )
        .unwrap();

        let store = RunStore::new(dir.path()); // root = <dir>/runs
                                               // `<dir>/runs/../secret/run.json` would resolve to the planted file.
        for evil in ["../secret", "..", "../../etc", "a/b", ".", ""] {
            assert!(
                store.get(evil).unwrap().is_none(),
                "traversal id {evil:?} must read as unknown, not escape the root"
            );
        }

        // write() refuses an unsafe id outright.
        let bad = artifact("../escape", RunKind::Backtest, 2);
        assert!(
            store.write(&bad).is_err(),
            "writing an unsafe id is refused"
        );

        // A normal id still round-trips.
        assert!(is_safe_id("bt_2024-01-02T03:04:05Z_ab12"));
        assert!(!is_safe_id("../x"));
        assert!(!is_safe_id("a/b"));
    }

    /// A correction re-run replaces the body atomically and leaves no temp file
    /// behind — even over a previously-corrupt `run.json` (a body a crash left
    /// half-written). Before the temp-and-rename fix, an overwrite could itself
    /// be torn; now `get()` reads either the old or the new complete artifact.
    #[test]
    fn a_correction_rerun_atomically_replaces_the_body() {
        let dir = tempfile::tempdir().unwrap();
        let store = RunStore::new(dir.path());
        store
            .write(&artifact("bt_x", RunKind::Backtest, 1_000))
            .unwrap();

        // Simulate a body a crash left truncated.
        let body = store.root().join("bt_x").join("run.json");
        fs::write(&body, b"{ truncated").unwrap();
        assert!(store.get("bt_x").is_err(), "a truncated body is an error");

        // The correction re-run overwrites it cleanly.
        let fixed = artifact("bt_x", RunKind::Paper, 2_000);
        store.write(&fixed).unwrap();
        assert_eq!(store.get("bt_x").unwrap().unwrap(), fixed);

        // No leftover .tmp files from the atomic write.
        let leftovers = fs::read_dir(store.root().join("bt_x"))
            .unwrap()
            .filter_map(|e| e.ok())
            .any(|e| e.path().extension().is_some_and(|x| x == "tmp"));
        assert!(!leftovers, "atomic write must not leave a .tmp file");
    }

    #[test]
    fn listing_an_empty_store_is_empty_not_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let store = RunStore::new(dir.path());
        assert!(store.list().unwrap().is_empty());
    }

    /// The list is cheap: it reads only meta.json, and it is newest-first.
    #[test]
    fn list_returns_summaries_newest_first() {
        let dir = tempfile::tempdir().unwrap();
        let store = RunStore::new(dir.path());
        store
            .write(&artifact("old", RunKind::Backtest, 1_000))
            .unwrap();
        store
            .write(&artifact("new", RunKind::Paper, 9_000))
            .unwrap();

        let runs = store.list().unwrap();
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].id, "new", "newest first");
        assert_eq!(runs[1].id, "old");
        assert_eq!(runs[0].kind, RunKind::Paper);
    }

    /// The three modes are stored and read identically — the property the whole
    /// dashboard rests on.
    #[test]
    fn all_three_kinds_are_stored_identically() {
        let dir = tempfile::tempdir().unwrap();
        let store = RunStore::new(dir.path());
        for (id, kind) in [
            ("b", RunKind::Backtest),
            ("p", RunKind::Paper),
            ("l", RunKind::Live),
        ] {
            store.write(&artifact(id, kind, 1_000)).unwrap();
            let read = store.get(id).unwrap().unwrap();
            assert_eq!(read.summary.kind, kind);
            assert_eq!(read.equity.len(), 2);
        }
    }

    /// A re-run under the same id corrects rather than duplicating.
    #[test]
    fn rewriting_a_run_replaces_it() {
        let dir = tempfile::tempdir().unwrap();
        let store = RunStore::new(dir.path());
        store
            .write(&artifact("r", RunKind::Backtest, 1_000))
            .unwrap();

        let mut corrected = artifact("r", RunKind::Backtest, 1_000);
        corrected.summary.ending_equity = 99_999.0;
        store.write(&corrected).unwrap();

        assert_eq!(store.list().unwrap().len(), 1, "still one run");
        assert_eq!(
            store.get("r").unwrap().unwrap().summary.ending_equity,
            99_999.0
        );
    }

    /// A directory with no meta.json (a half-written run) is skipped, not fatal.
    #[test]
    fn a_half_written_run_does_not_break_the_list() {
        let dir = tempfile::tempdir().unwrap();
        let store = RunStore::new(dir.path());
        store
            .write(&artifact("good", RunKind::Backtest, 1_000))
            .unwrap();
        fs::create_dir_all(store.root().join("half")).unwrap(); // no meta.json

        let runs = store.list().unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].id, "good");
    }

    /// The `meta.json`/`run.json` flatten keeps the summary fields at the top
    /// level of the full artifact too, so a client parses one shape.
    #[test]
    fn the_full_artifact_carries_the_summary_fields_inline() {
        let run = artifact("x", RunKind::Live, 1_000);
        let value = serde_json::to_value(&run).unwrap();
        assert_eq!(value["id"], "x");
        assert_eq!(value["kind"], "live");
        assert_eq!(value["symbol"], "BTC-USD");
        assert!(value["equity"].is_array());
    }

    /// Two runs with the same one buy, B a touch higher, gives a positive
    /// slippage in bps and a metric delta.
    #[test]
    fn compare_measures_slippage_and_metric_deltas() {
        let mut a = artifact("bt", RunKind::Backtest, 1_000);
        let mut b = artifact("paper", RunKind::Paper, 2_000);
        // A bought at 42_000 (the fixture). Make B pay 42_420 — 100 bps worse.
        a.metrics = json!({ "total_return": 0.05, "ending_equity": 10_500.0 });
        b.metrics = json!({ "total_return": 0.03, "ending_equity": 10_300.0 });
        b.fills[0].price = 42_420.0;

        let cmp = a.compare(&b);
        assert_eq!(cmp.a_id, "bt");
        assert_eq!(cmp.b_id, "paper");

        // Metric deltas, in COMPARED_METRICS order, B − A.
        let ret = cmp
            .metrics
            .iter()
            .find(|m| m.key == "total_return")
            .unwrap();
        assert!((ret.delta() - (-0.02)).abs() < 1e-9, "return fell 2pp");

        let FillComparison::Aligned(s) = cmp.fills else {
            panic!("fills should align — same one buy");
        };
        assert_eq!(s.pairs, 1);
        assert!((s.mean_bps - 100.0).abs() < 1e-6, "420/42000 = 100 bps");
        assert!((s.notional - 42.0).abs() < 1e-6, "420 × 0.1 qty");
    }

    /// A sell where B receives *less* is worse — positive slippage.
    #[test]
    fn a_worse_sell_is_positive_slippage() {
        let mut a = artifact("a", RunKind::Backtest, 1_000);
        let mut b = artifact("b", RunKind::Paper, 2_000);
        a.fills[0].side = "sell".into();
        b.fills[0].side = "sell".into();
        a.fills[0].price = 42_000.0;
        b.fills[0].price = 41_580.0; // received 420 less → +100 bps worse

        let FillComparison::Aligned(s) = a.compare(&b).fills else {
            panic!("aligned");
        };
        assert!((s.mean_bps - 100.0).abs() < 1e-6);
    }

    /// Differing fill counts is a divergence, not a slippage — the runs did
    /// different things, so outcomes are not comparable at the fill level.
    #[test]
    fn mismatched_fill_counts_are_a_divergence() {
        let a = artifact("a", RunKind::Backtest, 1_000);
        let mut b = artifact("b", RunKind::Paper, 2_000);
        b.fills.push(RunFill {
            ts: t(2_500),
            side: "sell".into(),
            qty: 0.1,
            price: 43_000.0,
            fee: 2.5,
        });

        assert_eq!(
            a.compare(&b).fills,
            FillComparison::Diverged {
                a_fills: 1,
                b_fills: 2,
                at: None,
            }
        );
    }

    /// A side mismatch at the same index is a divergence, flagged at that index.
    #[test]
    fn a_side_mismatch_is_a_divergence_at_its_index() {
        let a = artifact("a", RunKind::Backtest, 1_000);
        let mut b = artifact("b", RunKind::Paper, 2_000);
        b.fills[0].side = "sell".into(); // A bought, B sold

        assert_eq!(
            a.compare(&b).fills,
            FillComparison::Diverged {
                a_fills: 1,
                b_fills: 1,
                at: Some(0),
            }
        );
    }

    /// A run verified against a replay that made the identical decisions
    /// reconciles — no divergences.
    #[test]
    fn a_run_matching_its_replay_is_identical() {
        let mut run = artifact("paper", RunKind::Paper, 1_000);
        run.decisions = vec![
            DecisionPoint {
                ts: t(1_000),
                target: 1.0,
            },
            DecisionPoint {
                ts: t(2_000),
                target: 0.0,
            },
        ];
        let replay = run.decision_trace(); // same trace
        let report = run.verify_replay(&replay);
        assert!(report.is_identical(), "identical traces do not diverge");
        assert_eq!(report.decisions, 2);
    }

    /// A replay that decided differently at one bar is flagged at that index —
    /// the failure the stronger parity gate exists to catch.
    #[test]
    fn a_replay_that_decided_differently_diverges() {
        let mut run = artifact("live", RunKind::Live, 1_000);
        run.decisions = vec![
            DecisionPoint {
                ts: t(1_000),
                target: 1.0,
            },
            DecisionPoint {
                ts: t(2_000),
                target: 1.0,
            },
        ];
        // The replay flattened at the second bar where the run stayed long.
        let replay = vec![
            crate::backtest::Decision {
                bar_close: t(1_000),
                target: 1.0,
            },
            crate::backtest::Decision {
                bar_close: t(2_000),
                target: 0.0,
            },
        ];
        let report = run.verify_replay(&replay);
        assert!(!report.is_identical());
        assert_eq!(report.divergences.len(), 1);
        assert_eq!(report.divergences[0].index, 1);
        assert_eq!(report.divergences[0].live, Some(1.0), "the run held");
        assert_eq!(
            report.divergences[0].replay,
            Some(0.0),
            "the replay flattened"
        );
    }

    /// **A real backtest maps into an artifact** — equity timestamped by the
    /// bars, metrics spread into a labelled object, decisions carried through.
    #[test]
    fn a_backtest_result_becomes_an_artifact() {
        use crate::backtest::{run, BacktestConfig};
        use crate::core::{Price, Quantity, Symbol, Timeframe, Venue};
        use crate::plugins::process::strategy::SmaCross;
        use rust_decimal::Decimal;

        // A short upward ramp of bars, enough for the SMA to converge and trade.
        let sym = Symbol::new("BTC-USD").unwrap();
        let bars: Vec<_> = (0..30)
            .map(|i| {
                let p = Price(Decimal::from(100 + i));
                crate::core::Bar::new(
                    Venue::Coinbase,
                    sym.clone(),
                    Timeframe::H1,
                    t(1_704_117_600 + i * 3600),
                    p,
                    p,
                    p,
                    p,
                    Quantity(Decimal::ONE),
                )
            })
            .collect();

        let mut strat = SmaCross::new(3, 5);
        let result = run(&bars, &mut strat, &BacktestConfig::default()).unwrap();

        let art = RunArtifact::from_backtest("bt_x", "BTC-USD", "1h", t(9_999), &bars, &result);
        assert_eq!(art.summary.kind, RunKind::Backtest);
        assert_eq!(art.equity.len(), bars.len(), "one equity point per bar");
        assert_eq!(
            art.equity[0].ts, bars[0].ts_close,
            "equity is timestamped by bars"
        );
        assert_eq!(art.decisions.len(), result.decisions.len());
        assert_eq!(art.metrics["bars"], bars.len());
        assert!(art.metrics.get("sharpe").is_some());

        // The backtest builder and the session builder produce the SAME shape —
        // the property the whole dashboard rests on.
        let session = RunArtifact::from_session(
            "paper_x",
            RunKind::Paper,
            "BTC-USD",
            "1h",
            t(9_999),
            art.equity.clone(),
            art.fills.clone(),
            art.decisions.clone(),
            &result.metrics,
        );
        assert_eq!(session.summary.kind, RunKind::Paper);
        // Same metric keys as the backtest artifact.
        assert_eq!(
            session
                .metrics
                .as_object()
                .unwrap()
                .keys()
                .collect::<Vec<_>>(),
            art.metrics.as_object().unwrap().keys().collect::<Vec<_>>(),
        );
        assert_eq!(session.summary.ending_equity, art.summary.ending_equity);

        // And it survives the store: same shape and key fields. (Exact f64
        // equality is not asserted — a JSON round-trip can shift a computed
        // equity value by a single ULP, invisible on a chart and irrelevant to
        // the dashboard.)
        let dir = tempfile::tempdir().unwrap();
        let store = RunStore::new(dir.path());
        store.write(&art).unwrap();
        let read = store.get("bt_x").unwrap().unwrap();
        assert_eq!(read.summary.id, "bt_x");
        assert_eq!(read.equity.len(), art.equity.len());
        assert_eq!(read.fills.len(), art.fills.len());
        assert_eq!(read.metrics["trades"], art.metrics["trades"]);
        assert_eq!(store.list().unwrap()[0].id, "bt_x");
    }

    /// Regression test: two concurrent `write_atomic` calls to the SAME path
    /// used to share a single fixed `path.with_extension("tmp")` temp file, so
    /// their writes could interleave into the same inode before either
    /// `rename` landed — a torn write then overwriting the good file, worse
    /// than a merely lost update. Each call now gets its own uniquely-named
    /// temp file, so the two writes cannot corrupt each other regardless of
    /// interleaving: the final file is always one writer's COMPLETE bytes,
    /// never a mix of both.
    #[test]
    fn concurrent_writes_to_the_same_path_never_produce_a_torn_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shared.json");

        let a = vec![b'a'; 10_000];
        let b = vec![b'b'; 10_000];
        let path_a = path.clone();
        let path_b = path.clone();
        let ta = std::thread::spawn(move || write_atomic(&path_a, &a));
        let tb = std::thread::spawn(move || write_atomic(&path_b, &b));
        ta.join().unwrap().unwrap();
        tb.join().unwrap().unwrap();

        let contents = fs::read(&path).unwrap();
        assert_eq!(contents.len(), 10_000, "no torn/short write survives");
        assert!(
            contents.iter().all(|&byte| byte == b'a') || contents.iter().all(|&byte| byte == b'b'),
            "the final file must be one writer's complete bytes, never a mix of both"
        );

        // No stray temp file left behind by either writer.
        let leftovers: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "temp files must be renamed away, not left behind"
        );
    }
}
