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
//! runs/bt_2024.../meta.json    # the summary, read by the run list
//! runs/bt_2024.../run.json     # the full artifact, read on demand
//! ```
//!
//! `meta.json` is split out so listing every run does not deserialize every
//! equity curve — the list view stays cheap no matter how many runs accrue.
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

    /// Write a run artifact, both its summary and its full body.
    ///
    /// Overwrites an existing run of the same id — a re-run under a fixed id is
    /// a correction, not a duplicate.
    pub fn write(&self, artifact: &RunArtifact) -> Result<()> {
        let dir = self.dir(&artifact.summary.id);
        fs::create_dir_all(&dir)?;

        let meta = serde_json::to_vec_pretty(&artifact.summary).map_err(json_err)?;
        fs::write(dir.join("meta.json"), meta)?;

        let full = serde_json::to_vec_pretty(artifact).map_err(json_err)?;
        fs::write(dir.join("run.json"), full)?;
        Ok(())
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
        let path = self.dir(id).join("run.json");
        let bytes = match fs::read(&path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let artifact = serde_json::from_slice(&bytes).map_err(json_err)?;
        Ok(Some(artifact))
    }
}

fn json_err(e: serde_json::Error) -> Error {
    Error::Other(anyhow::anyhow!("run artifact JSON: {e}"))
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

    #[test]
    fn an_unknown_run_is_none_not_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let store = RunStore::new(dir.path());
        assert!(store.get("nope").unwrap().is_none());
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

    /// **A real backtest maps into an artifact** — equity timestamped by the
    /// bars, metrics spread into a labelled object, decisions carried through.
    #[test]
    fn a_backtest_result_becomes_an_artifact() {
        use crate::backtest::{run, BacktestConfig};
        use crate::core::{Price, Quantity, Symbol, Timeframe, Venue};
        use crate::strategy::SmaCross;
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
}
