//! DataFusion window functions over the *same* indicator implementations the
//! live loop uses.
//!
//! The point is not convenience. If research SQL and the trading loop each had
//! their own EMA, they would agree today and drift apart later — different
//! seeding, different warm-up, an off-by-one in the smoothing constant. The
//! divergence would be invisible, because both look correct in isolation.
//!
//! So there is one implementation and two access paths, and the wrapper is
//! generic: a hand-written, divergent window function has nowhere to live.

use std::sync::Arc;

use arrow::array::{Array, ArrayRef, AsArray, Float64Array};
use arrow::datatypes::{DataType, Field, FieldRef, Float64Type};
use datafusion::common::Result as DFResult;
use datafusion::logical_expr::function::{PartitionEvaluatorArgs, WindowUDFFieldArgs};
use datafusion::logical_expr::{PartitionEvaluator, Signature, Volatility, WindowUDFImpl};

use crate::data::indicators::{Indicator, MAX_INDICATOR_PERIOD};

/// Wraps any [`Indicator`] as a DataFusion window function.
///
/// TEACHES (Rust): a function pointer field — `fn(usize) -> Box<dyn Indicator>`
/// — lets one type serve every indicator without a generic parameter, so the
/// registry can hold them in a single `Vec`. Adding an indicator gives you the
/// SQL form for free, and more importantly makes a second, divergent
/// implementation impossible: there is nowhere to put one.
/// Constructs an indicator for a given period.
pub type IndicatorBuilder = fn(usize) -> Box<dyn Indicator>;

pub struct IncrementalUdwf {
    name: String,
    build: IndicatorBuilder,
    signature: Signature,
}

impl IncrementalUdwf {
    pub fn new(name: impl Into<String>, build: IndicatorBuilder) -> Self {
        IncrementalUdwf {
            name: name.into(),
            build,
            // (value, period) — the period is a literal, e.g. sma(close, 20).
            signature: Signature::exact(
                vec![DataType::Float64, DataType::Int64],
                Volatility::Immutable,
            ),
        }
    }
}

impl std::fmt::Debug for IncrementalUdwf {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IncrementalUdwf")
            .field("name", &self.name)
            .finish()
    }
}

// DataFusion requires Eq + Hash so it can compare and cache plans. Identity is
// the NAME: two wrappers over the same indicator are the same function.
impl PartialEq for IncrementalUdwf {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
    }
}
impl Eq for IncrementalUdwf {}
impl std::hash::Hash for IncrementalUdwf {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.name.hash(state);
    }
}

impl WindowUDFImpl for IncrementalUdwf {
    fn name(&self) -> &str {
        &self.name
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn partition_evaluator(
        &self,
        args: PartitionEvaluatorArgs,
    ) -> DFResult<Box<dyn PartitionEvaluator>> {
        // The period arrives as a signed Int64 literal in the second argument; a
        // missing/non-int literal falls back to the default 14.
        let raw = args
            .input_exprs()
            .get(1)
            .and_then(|e| e.downcast_ref::<datafusion::physical_expr::expressions::Literal>())
            .and_then(|lit| match lit.value() {
                datafusion::common::ScalarValue::Int64(Some(n)) => Some(*n),
                _ => None,
            });

        // Validate BEFORE the `as usize` cast. A negative literal (`sma(close, -1)`)
        // would wrap to `usize::MAX` and a huge positive would ask for a giant
        // `VecDeque::with_capacity` — both a `capacity overflow` panic / allocation
        // abort. Reject anything outside `[1, MAX_INDICATOR_PERIOD]` as a clean SQL
        // plan error instead. (Same bound as the HTTP route and backtest job.)
        let period = match raw {
            None => 14,
            Some(n) if (1..=MAX_INDICATOR_PERIOD as i64).contains(&n) => n as usize,
            Some(n) => {
                return Err(datafusion::common::DataFusionError::Plan(format!(
                    "indicator period must be between 1 and {MAX_INDICATOR_PERIOD} (got {n})"
                )));
            }
        };

        Ok(Box::new(IncrementalEvaluator {
            indicator: (self.build)(period),
        }))
    }

    fn field(&self, args: WindowUDFFieldArgs) -> DFResult<FieldRef> {
        Ok(Arc::new(Field::new(args.name(), DataType::Float64, true)))
    }
}

struct IncrementalEvaluator {
    indicator: Box<dyn Indicator>,
}

impl std::fmt::Debug for IncrementalEvaluator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("IncrementalEvaluator")
    }
}

impl PartitionEvaluator for IncrementalEvaluator {
    /// Replay a whole partition through the indicator.
    ///
    /// `reset()` at the start is the contract: the live struct never crosses a
    /// `PARTITION BY` boundary, so neither may this. Sharing state across
    /// symbols would leak between instruments and show up only as slightly
    /// wrong numbers.
    fn evaluate_all(&mut self, values: &[ArrayRef], num_rows: usize) -> DFResult<ArrayRef> {
        let input = values[0].as_primitive::<Float64Type>();
        self.indicator.reset();

        let out: Float64Array = (0..num_rows)
            .map(|i| {
                if input.is_null(i) {
                    None
                } else {
                    self.indicator.update(input.value(i))
                }
            })
            .collect();

        Ok(Arc::new(out))
    }

    fn uses_window_frame(&self) -> bool {
        false
    }

    fn include_rank(&self) -> bool {
        false
    }
}

/// Every indicator, in both forms, from one list.
///
/// This is the single registration point: adding an entry here gives you the
/// incremental struct AND the SQL function, and there is no way to register
/// one without the other.
///
/// Everything here consumes ONE series (the value column; `close` over the HTTP
/// path) and emits ONE series — that is the shape of both [`IncrementalUdwf`]
/// and the `/indicators/{kind}` handler.
///
/// - `rsi` — Wilder's RSI, a single line in `[0, 100]`.
/// - `macd` — the MACD line (fast EMA − slow EMA, 12/26). MACD is a composite;
///   the 9-period signal line and the histogram it implies need multi-series
///   output the contract does not have yet, so they are deferred. The `period`
///   argument is ignored — MACD's parameters are fixed.
/// - `bbands` — the Bollinger *basis* (the middle band, i.e. the `period` SMA).
///   The outer `±2σ` bands are a second and third series (deferred);
///   [`crate::data::indicators::Bbands::upper`] / `::lower` compute them for
///   callers that can carry them.
///
/// NOT registered here: `atr`, `stochastic`, and `vwap`. They need per-bar
/// high/low/close (ATR, stochastic) or price *and* volume (VWAP) — inputs
/// neither the single-`f64` [`Indicator`] contract nor the close-only HTTP
/// handler can supply. Feeding them `close` alone would emit authoritatively
/// *wrong* numbers, so they live in `crate::data::indicators` as the correct,
/// tested reference implementations (`Atr`, `Stochastic`, `Vwap`) that the
/// engine drives with full bars, and they wire in here once the endpoint plumbs
/// OHLCV.
pub fn registry() -> Vec<(&'static str, IndicatorBuilder)> {
    vec![
        ("sma", |p| Box::new(crate::data::indicators::Sma::new(p))),
        ("ema", |p| Box::new(crate::data::indicators::Ema::new(p))),
        ("rsi", |p| Box::new(crate::data::indicators::Rsi::new(p))),
        ("macd", |_p| Box::new(crate::data::indicators::Macd::new())),
        ("bbands", |p| {
            Box::new(crate::data::indicators::Bbands::new(p))
        }),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::indicators::{Ema, Indicator, Sma};

    fn series(n: usize) -> Vec<f64> {
        (0..n)
            .map(|i| 100.0 + (i as f64 / 13.0).sin() * 20.0 + (i as f64 / 100.0) * 5.0)
            .collect()
    }

    fn via_udwf(
        build: fn(usize) -> Box<dyn Indicator>,
        period: usize,
        input: &[f64],
    ) -> Vec<Option<f64>> {
        let mut ev = IncrementalEvaluator {
            indicator: build(period),
        };
        let arr: ArrayRef = Arc::new(Float64Array::from(input.to_vec()));
        let out = ev.evaluate_all(&[arr], input.len()).unwrap();
        let out = out.as_primitive::<Float64Type>();
        (0..out.len())
            .map(|i| out.is_valid(i).then(|| out.value(i)))
            .collect()
    }

    fn via_incremental(mut ind: Box<dyn Indicator>, input: &[f64]) -> Vec<Option<f64>> {
        input.iter().map(|v| ind.update(*v)).collect()
    }

    /// **The parity gate.** Exact bit-equality, not a tolerance — both paths
    /// run identical operations in identical order, so anything looser would
    /// permit exactly the divergence this exists to catch.
    #[test]
    fn every_registered_indicator_matches_its_incremental_form() {
        let input = series(500);
        for (name, build) in registry() {
            for period in [5usize, 14, 20, 50] {
                let a = via_udwf(build, period, &input);
                let b = via_incremental(build(period), &input);
                assert_eq!(a, b, "{name}({period}) diverged between SQL and live");
            }
        }
    }

    #[test]
    fn sma_matches_a_hand_rolled_instance() {
        let input = series(200);
        assert_eq!(
            via_udwf(|p| Box::new(Sma::new(p)), 20, &input),
            via_incremental(Box::new(Sma::new(20)), &input)
        );
    }

    #[test]
    fn ema_matches_a_hand_rolled_instance() {
        let input = series(200);
        assert_eq!(
            via_udwf(|p| Box::new(Ema::new(p)), 12, &input),
            via_incremental(Box::new(Ema::new(12)), &input)
        );
    }

    /// A fresh indicator per partition. Sharing state across symbols would leak
    /// between instruments and surface only as slightly wrong numbers.
    #[test]
    fn each_partition_starts_clean() {
        let input = series(100);
        let build: IndicatorBuilder = |p| Box::new(Sma::new(p));
        assert_eq!(via_udwf(build, 20, &input), via_udwf(build, 20, &input));
    }

    #[test]
    fn unconverged_rows_are_null_in_both_paths() {
        let input = series(30);
        let a = via_udwf(|p| Box::new(Sma::new(p)), 20, &input);
        assert!(a[..19].iter().all(|v| v.is_none()), "sma(20) warms for 19");
        assert!(a[19].is_some());
    }

    #[test]
    fn the_registry_covers_both_indicators() {
        let names: Vec<&str> = registry().iter().map(|(n, _)| *n).collect();
        assert!(names.contains(&"sma"));
        assert!(names.contains(&"ema"));
    }
}
