//! The backtest event loop.

pub mod metrics;
pub mod parity;
pub use metrics::Metrics;
pub use parity::{compare as compare_parity, ParityReport};

use rust_decimal::Decimal;

use crate::core::{Bar, Error, Result};
use crate::engine::clock::Clock;
use crate::engine::risk::{Gate, GateLimits, ProvisionalState, Verdict};
use crate::engine::{
    Broker, FillConfig, Portfolio, SimulatedBroker, Sizer, SizerConfig, TestClock,
};
use crate::plugins::process::strategy::Strategy;

pub struct BacktestConfig {
    pub starting_cash: Decimal,
    pub fill: FillConfig,
    pub sizer: SizerConfig,
    /// Run orders through the risk gate, exactly as live does.
    ///
    /// On by default. With it off, a backtest can produce results the live
    /// engine would refuse to generate — which is precisely the
    /// backtest/live divergence this design exists to prevent. It is a flag
    /// only so a test can isolate the sizer.
    pub enforce_risk: bool,
    /// Risk thresholds. Defaults to `single_strategy()` — see its docs for why
    /// concentration is relaxed for a lone strategy while every check remains.
    pub limits: GateLimits,
}

/// Validate a user-supplied starting balance (`--cash`, `"cash"`, `--equity`)
/// into an exact positive `Decimal`. `label` names the offending input in the
/// error. Shared by the CLI backtest, the HTTP compute job, and `quant serve`
/// so every starting-balance path rejects the same inputs.
///
/// A present-but-bad value must be a NAMED error, not a silent default: a
/// non-finite or out-of-`Decimal`-range value would otherwise fall back to a
/// default *invisibly* (the default is also the no-arg value), and a
/// non-positive value — including a tiny positive f64 that rounds to `Decimal`
/// zero (~≤1e-29) — would feed the engine an unusable balance. For `serve` a
/// non-positive equity is worse than unusable: the daily-loss and concentration
/// checks short-circuit to `Allow` at `equity <= 0`, silently disabling them.
pub fn validate_starting_balance(amount: f64, label: &str) -> Result<Decimal> {
    if !amount.is_finite() || amount <= 0.0 {
        return Err(Error::Other(anyhow::anyhow!(
            "{label} must be a positive, finite amount (got {amount})"
        )));
    }
    let dec = Decimal::try_from(amount).map_err(|_| {
        Error::Other(anyhow::anyhow!(
            "{label} {amount} is out of range for exact decimal arithmetic"
        ))
    })?;
    // A positive f64 can round to Decimal zero (~≤1e-29); reject it — the f64
    // guard above passed, but a zero starting balance is exactly what this
    // function exists to keep out of the engine.
    if dec.is_zero() {
        return Err(Error::Other(anyhow::anyhow!(
            "{label} {amount} rounds to zero at Decimal precision — too small to trade"
        )));
    }
    Ok(dec)
}

/// The backtest starting-cash validator — [`validate_starting_balance`] labelled
/// `"cash"`, shared by `quant backtest` and the HTTP compute job.
pub fn validate_cash(cash: f64) -> Result<Decimal> {
    validate_starting_balance(cash, "cash")
}

impl Default for BacktestConfig {
    fn default() -> Self {
        BacktestConfig {
            starting_cash: Decimal::from(10_000),
            fill: FillConfig::default(),
            sizer: SizerConfig::default(),
            enforce_risk: true,
            limits: GateLimits::single_strategy(),
        }
    }
}

/// One decision a strategy made: the bar it saw, and the target it emitted.
///
/// This is what `verify-parity` diffs. `quant compare` measures *outcomes*
/// (slippage, P&L); it cannot detect the failure that matters most — the same
/// script making DIFFERENT DECISIONS in live than in replay. Comparing traces
/// is a byte-diff, not a statistic.
#[derive(Debug, Clone, PartialEq)]
pub struct Decision {
    pub bar_close: chrono::DateTime<chrono::Utc>,
    pub target: f64,
}

pub struct BacktestResult {
    pub metrics: Metrics,
    /// Orders the risk gate refused, by status code. A backtest that silently
    /// discarded them would overstate what the strategy can actually do.
    pub rejections: Vec<(chrono::DateTime<chrono::Utc>, &'static str)>,
    pub equity: Vec<Decimal>,
    pub fills: Vec<crate::core::event::Fill>,
    /// The ordered decision trace — the parity artifact.
    pub decisions: Vec<Decision>,
}

/// Replay `bars` through `strategy`.
///
/// The loop is the same shape the live engine will use — only the clock and
/// the broker differ. Two properties are load-bearing:
///
/// 1. The clock is driven by `bar.ts_close`, never `ts_open`. A strategy asked
///    to decide at the bucket *start* would be handed the bar's own close.
/// 2. An order fills at the **next** bar's open. Filling at the close the
///    decision used is lookahead, and it is the single most common way a
///    backtest flatters a strategy that does not work.
pub fn run(
    bars: &[Bar],
    strategy: &mut dyn Strategy,
    config: &BacktestConfig,
) -> Result<BacktestResult> {
    let clock = TestClock::new();
    let mut broker = SimulatedBroker::new(config.fill);
    let mut portfolio = Portfolio::new(config.starting_cash);
    let sizer = Sizer::new(config.sizer);

    let gate = Gate::with_limits(config.limits);
    let mut equity = Vec::with_capacity(bars.len());
    let mut decisions: Vec<Decision> = Vec::new();
    let mut rejections: Vec<(chrono::DateTime<chrono::Utc>, &'static str)> = Vec::new();
    let mut pending: Option<crate::engine::Order> = None;
    // `fills` counts executions; `round_trips` counts completed entry->exit
    // cycles. Dividing wins (only ever incremented on a close) by fills caps
    // win_rate near 0.5 by construction — a perfect strategy would read as a
    // coin flip.
    let (mut fills, mut round_trips, mut wins, mut bars_in_market) =
        (0usize, 0usize, 0usize, 0usize);
    let mut entry_equity: Option<Decimal> = None;
    // The daily-loss limit is measured against the equity at the START OF THE
    // UTC DAY. Anchoring it to the run's opening balance instead silently
    // turns a "daily" limit into a LIFETIME one: once equity is 5% below where
    // the backtest began, every subsequent order is refused forever.
    let mut day_start_equity = config.starting_cash;
    let mut current_day = bars.first().map(|b| b.ts_close.date_naive());

    for bar in bars.iter() {
        // The clock advances to the bar's CLOSE — the moment the bar is
        // genuinely knowable.
        clock.set(bar.ts_close);

        // Roll the daily-loss anchor at the UTC boundary.
        let day = bar.ts_close.date_naive();
        if current_day != Some(day) {
            day_start_equity = portfolio.equity(|_| bar.open);
            current_day = Some(day);
        }

        // An order decided on the previous bar fills at this bar's open.
        if let Some(order) = pending.take() {
            let fill = broker.submit(&order, bar.open, clock.now())?;
            let before = portfolio.position(&bar.symbol).qty;
            let was_flat = before.is_zero();
            portfolio.apply(&fill);
            fills += 1;
            let after = portfolio.position(&bar.symbol).qty;

            // A round trip completes when a non-flat position returns to flat OR
            // FLIPS sign. A flip (e.g. target +1 → -1) closes the old position and
            // opens the opposite one in a single fill, so it never passes through
            // exactly zero — counting only zero-crossings would undercount trips
            // and leave the next entry anchored to the old leg for any
            // short-capable strategy.
            let flipped = !was_flat
                && !after.is_zero()
                && (after > Decimal::ZERO) != (before > Decimal::ZERO);
            let closed = !was_flat && after.is_zero();

            if closed || flipped {
                round_trips += 1;
                if let Some(entry) = entry_equity.take() {
                    if portfolio.equity(|_| bar.open) > entry {
                        wins += 1;
                    }
                }
            }
            // Anchor the entry equity for a newly-opened position: opening from
            // flat, the new leg of a flip, or when otherwise unanchored.
            if !after.is_zero() && (was_flat || flipped || entry_equity.is_none()) {
                entry_equity = Some(portfolio.equity(|_| bar.open));
            }
        }

        if !portfolio.position(&bar.symbol).qty.is_zero() {
            bars_in_market += 1;
        }

        // Decide on the closed bar; the resulting order fills next bar.
        if let Some(target) = strategy.on_bar(bar) {
            decisions.push(Decision {
                bar_close: bar.ts_close,
                target,
            });
            pending = sizer.plan(bar.venue, &bar.symbol, target, bar.close, &portfolio);

            // THE SAME GATE LIVE USES. Without this the backtest reaches the
            // broker by a second path, and "exactly one path, and it passes
            // risk" is false for the results you actually make decisions on.
            if config.enforce_risk {
                if let Some(mut order) = pending.take() {
                    let mut state = ProvisionalState {
                        equity: portfolio.equity(|_| bar.close),
                        day_start_equity,
                        exposure: [(
                            bar.symbol.as_str().to_string(),
                            portfolio.position(&bar.symbol).qty * bar.close.0,
                        )]
                        .into_iter()
                        .collect(),
                        ..Default::default()
                    };
                    // Single strategy per backtest, so the bot's own position is
                    // the portfolio position for this symbol.
                    let bot_position = portfolio.position(&bar.symbol).qty;
                    match gate.evaluate(&[(order.clone(), bar.close.0, bot_position)], &mut state)
                        [0]
                    {
                        Verdict::Allow => pending = Some(order),
                        Verdict::Reduce(q) => {
                            order.qty = crate::core::Quantity(q);
                            pending = Some(order);
                        }
                        Verdict::Reject(code) => rejections.push((bar.ts_close, code)),
                    }
                }
            }
        }

        equity.push(portfolio.equity(|_| bar.close));
    }

    let periods_per_year = bars
        .first()
        .map(|b| 31_557_600.0 / b.timeframe.seconds() as f64)
        .unwrap_or(365.0);

    let metrics = Metrics::compute(
        &equity,
        fills,
        round_trips,
        wins,
        portfolio.fees_paid(),
        bars_in_market,
        periods_per_year,
    );

    Ok(BacktestResult {
        metrics,
        rejections,
        equity,
        fills: broker.fills,
        decisions,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{Price, Quantity, Symbol, Timeframe, Venue};
    use crate::plugins::process::strategy::SmaCross;
    use chrono::{TimeZone, Utc};
    use rust_decimal_macros::dec;

    #[test]
    fn validate_cash_accepts_a_valid_amount() {
        assert_eq!(validate_cash(10_000.0).unwrap(), dec!(10000));
        assert_eq!(validate_cash(0.5).unwrap(), dec!(0.5));
    }

    #[test]
    fn validate_cash_rejects_a_bad_amount() {
        // Non-finite, non-positive, out-of-range, AND a tiny positive that
        // rounds to Decimal zero — all named errors, no silent 10,000 default.
        for bad in [f64::NAN, f64::INFINITY, 0.0, -5_000.0, 1e40, 1e-29] {
            let err = validate_cash(bad).unwrap_err().to_string();
            assert!(err.contains("cash"), "names cash for {bad}: {err}");
        }
        assert!(validate_cash(1e-29).is_err(), "rounds-to-zero is rejected");
    }

    #[test]
    fn validate_starting_balance_names_the_offending_input() {
        // The shared validator labels the error so `serve --equity` and
        // `backtest --cash` each name their own input.
        let err = validate_starting_balance(-1.0, "--equity")
            .unwrap_err()
            .to_string();
        assert!(err.contains("--equity"), "labelled: {err}");
        assert_eq!(
            validate_starting_balance(100_000.0, "--equity").unwrap(),
            dec!(100000)
        );
    }

    /// Bars where open != close, so a test CAN distinguish filling at the next
    /// open from filling at the deciding close. With `open == close` the
    /// lookahead assertion is trivially true and cannot fail.
    fn bars_from(closes: &[f64]) -> Vec<Bar> {
        closes
            .iter()
            .enumerate()
            .map(|(i, &c)| {
                let p = Price(Decimal::try_from(c).unwrap());
                Bar::new(
                    Venue::Coinbase,
                    Symbol::new("BTC-USD").unwrap(),
                    Timeframe::H1,
                    Utc.timestamp_opt(1_704_117_600 + i as i64 * 3600, 0)
                        .unwrap(),
                    p,
                    p,
                    p,
                    p,
                    Quantity(Decimal::ONE),
                )
            })
            .collect()
    }

    fn zero_cost() -> BacktestConfig {
        BacktestConfig {
            starting_cash: dec!(10000),
            fill: FillConfig {
                fee_bps: 0,
                slippage_bps: 0,
            },
            sizer: SizerConfig {
                deadband_bps: 0,
                min_notional: dec!(1),
            },
            enforce_risk: true,
            limits: GateLimits::single_strategy(),
        }
    }

    /// A strategy that never trades must return exactly its starting cash.
    #[test]
    fn a_flat_series_produces_no_trades() {
        let bars = bars_from(&[100.0; 50]);
        let mut s = SmaCross::new(2, 5);
        let r = run(&bars, &mut s, &zero_cost()).unwrap();
        assert_eq!(r.metrics.trades, 0);
        assert_eq!(r.metrics.ending_equity, 10_000.0);
    }

    /// Emits a preset sequence of targets, one per bar — enough to force a flip.
    struct Scripted {
        targets: Vec<f64>,
        i: usize,
    }
    impl crate::plugins::process::strategy::Strategy for Scripted {
        fn name(&self) -> &str {
            "scripted"
        }
        fn on_bar(&mut self, _bar: &Bar) -> Option<f64> {
            let t = self.targets.get(self.i).copied();
            self.i += 1;
            t
        }
    }

    /// A flip (long → short in one fill) closes one cycle and opens another, so
    /// it must count as a completed round trip even though the position never
    /// passes through exactly zero. Sequence +1 → -1 → 0 = two round trips (the
    /// pre-fix counter, keyed only on reaching flat, reported one).
    #[test]
    fn a_position_flip_counts_a_completed_round_trip() {
        // Targets decided on bars 0/1/2 fill on bars 1/2/3.
        let bars = bars_from(&[100.0; 6]);
        let mut cfg = zero_cost();
        cfg.enforce_risk = false; // isolate counting from the risk gate
        let mut s = Scripted {
            targets: vec![1.0, -1.0, 0.0],
            i: 0,
        };
        let r = run(&bars, &mut s, &cfg).unwrap();
        assert_eq!(
            r.metrics.round_trips, 2,
            "the long cycle (open → flip) and the short cycle (flip → flat) are both round trips"
        );
    }

    /// The parity property: identical input must produce identical output.
    #[test]
    fn runs_are_deterministic() {
        let bars = bars_from(
            &(0..200)
                .map(|i| 100.0 + (i as f64 / 8.0).sin() * 20.0)
                .collect::<Vec<_>>(),
        );
        let a = run(&bars, &mut SmaCross::new(5, 20), &zero_cost()).unwrap();
        let b = run(&bars, &mut SmaCross::new(5, 20), &zero_cost()).unwrap();
        assert_eq!(a.equity, b.equity);
        assert_eq!(a.metrics.trades, b.metrics.trades);
    }

    /// Fills must use the NEXT bar's open. If the loop filled at the deciding
    /// bar's close, a strategy buying into a gap-up would capture the gap for
    /// free — the classic lookahead that makes a bad strategy look excellent.
    /// **Fills must use the NEXT bar's open, never the deciding bar's close.**
    ///
    /// The fixture gives every bar a distinct open and close, so the two are
    /// distinguishable. With `open == close` (the previous fixture) this
    /// assertion was trivially true and could not have caught a regression.
    #[test]
    fn orders_fill_at_the_next_bar_open_not_the_deciding_close() {
        // Rising series so opens and closes never coincide.
        let closes: Vec<f64> = (0..60).map(|i| 100.0 + i as f64 * 5.0).collect();
        let bars: Vec<Bar> = closes
            .iter()
            .enumerate()
            .map(|(i, &c)| {
                let open = Price(Decimal::try_from(c - 2.0).unwrap());
                let close = Price(Decimal::try_from(c).unwrap());
                let high = Price(Decimal::try_from(c + 1.0).unwrap());
                let low = Price(Decimal::try_from(c - 3.0).unwrap());
                Bar::new(
                    Venue::Coinbase,
                    Symbol::new("BTC-USD").unwrap(),
                    Timeframe::H1,
                    Utc.timestamp_opt(1_704_117_600 + i as i64 * 3600, 0)
                        .unwrap(),
                    open,
                    high,
                    low,
                    close,
                    Quantity(Decimal::ONE),
                )
            })
            .collect();

        let opens: Vec<Decimal> = bars.iter().map(|b| b.open.0).collect();
        let closes_d: Vec<Decimal> = bars.iter().map(|b| b.close.0).collect();

        let r = run(&bars, &mut SmaCross::new(2, 5), &zero_cost()).unwrap();
        assert!(!r.fills.is_empty(), "the test must actually fill");

        for fill in &r.fills {
            assert!(
                opens.contains(&fill.price.0),
                "fill at {} is not any bar's OPEN",
                fill.price
            );
            assert!(
                !closes_d.contains(&fill.price.0),
                "fill at {} matches a CLOSE — that is lookahead",
                fill.price
            );
        }
    }

    #[test]
    fn fees_reduce_ending_equity() {
        let closes: Vec<f64> = (0..200)
            .map(|i| 100.0 + (i as f64 / 8.0).sin() * 20.0)
            .collect();
        let bars = bars_from(&closes);

        let free = run(&bars, &mut SmaCross::new(5, 20), &zero_cost()).unwrap();
        let costly = run(
            &bars,
            &mut SmaCross::new(5, 20),
            &BacktestConfig {
                fill: FillConfig {
                    fee_bps: 60,
                    slippage_bps: 5,
                },
                ..zero_cost()
            },
        )
        .unwrap();

        assert!(costly.metrics.trades > 0, "needs trades to pay fees on");
        assert!(
            costly.metrics.ending_equity < free.metrics.ending_equity,
            "costs must reduce the result"
        );
        assert!(costly.metrics.fees > 0.0);
    }

    /// The daily-loss limit must reset each UTC day. Anchored to the run's
    /// opening balance it becomes a LIFETIME limit — once equity is 5% down,
    /// the strategy is halted permanently and the remaining years of the
    /// backtest are fiction.
    #[test]
    fn the_daily_loss_limit_resets_each_day_not_once_per_run() {
        // A long, steady decline: equity ends far more than 5% below its start,
        // but no SINGLE day loses 5%.
        let closes: Vec<f64> = (0..24 * 40).map(|i| 100.0 - i as f64 * 0.02).collect();
        let bars = bars_from(&closes);

        let r = run(&bars, &mut SmaCross::new(2, 5), &zero_cost()).unwrap();
        let halts = r
            .rejections
            .iter()
            .filter(|(_, c)| *c == "RISK.DAILY_LOSS_HALT")
            .count();
        assert_eq!(
            halts, 0,
            "a slow decline must not trip a DAILY limit; got {halts} halts"
        );
    }

    /// **The backtest must reach the broker through the SAME gate as live.**
    ///
    /// Without this, a backtest can produce results the live engine would
    /// refuse to generate — the exact divergence the parity work exists to
    /// prevent. A full-capital target is 100% of equity in one instrument,
    /// well past the 30% global concentration cap.
    #[test]
    fn the_risk_gate_runs_in_the_backtest_path() {
        let mut closes = vec![100.0; 30];
        closes.extend(vec![200.0; 30]);
        let bars = bars_from(&closes);

        // Portfolio limits (30% cap) rather than single-strategy limits.
        let portfolio_limits = BacktestConfig {
            limits: GateLimits::default(),
            ..zero_cost()
        };
        let gated = run(&bars, &mut SmaCross::new(2, 5), &portfolio_limits).unwrap();
        assert!(
            !gated.rejections.is_empty(),
            "a 100% target must be refused by the concentration cap"
        );
        assert!(gated
            .rejections
            .iter()
            .any(|(_, code)| *code == "RISK.GLOBAL_CONCENTRATION"));

        // And with the gate disabled the same orders go through, proving the
        // gate is what stopped them rather than the sizer.
        let ungated = run(
            &bars,
            &mut SmaCross::new(2, 5),
            &BacktestConfig {
                enforce_risk: false,
                limits: GateLimits::default(),
                ..zero_cost()
            },
        )
        .unwrap();
        assert!(ungated.rejections.is_empty());
        assert!(ungated.metrics.trades > gated.metrics.trades);
    }

    #[test]
    fn equity_has_one_point_per_bar() {
        let bars = bars_from(&[100.0; 40]);
        let r = run(&bars, &mut SmaCross::new(2, 5), &zero_cost()).unwrap();
        assert_eq!(r.equity.len(), 40);
    }
}
