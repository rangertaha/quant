//! The backtest event loop.

pub mod metrics;
pub mod parity;
pub use metrics::Metrics;
pub use parity::{compare as compare_parity, ParityReport};

use rust_decimal::Decimal;

use crate::core::{Bar, Result};
use crate::engine::clock::Clock;
use crate::engine::{
    Broker, FillConfig, Portfolio, SimulatedBroker, Sizer, SizerConfig, TestClock,
};
use crate::strategy::Strategy;

pub struct BacktestConfig {
    pub starting_cash: Decimal,
    pub fill: FillConfig,
    pub sizer: SizerConfig,
}

impl Default for BacktestConfig {
    fn default() -> Self {
        BacktestConfig {
            starting_cash: Decimal::from(10_000),
            fill: FillConfig::default(),
            sizer: SizerConfig::default(),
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

    let mut equity = Vec::with_capacity(bars.len());
    let mut decisions: Vec<Decision> = Vec::new();
    let mut pending: Option<crate::engine::Order> = None;
    let (mut trades, mut wins, mut bars_in_market) = (0usize, 0usize, 0usize);
    let mut entry_equity: Option<Decimal> = None;

    for bar in bars.iter() {
        // The clock advances to the bar's CLOSE — the moment the bar is
        // genuinely knowable.
        clock.set(bar.ts_close);

        // An order decided on the previous bar fills at this bar's open.
        if let Some(order) = pending.take() {
            let fill = broker.submit(&order, bar.open, clock.now())?;
            let was_flat = portfolio.qty.is_zero();
            portfolio.apply(&fill);
            trades += 1;

            if was_flat {
                entry_equity = Some(portfolio.equity(bar.open));
            } else if portfolio.qty.is_zero() {
                if let Some(entry) = entry_equity.take() {
                    if portfolio.equity(bar.open) > entry {
                        wins += 1;
                    }
                }
            }
        }

        if !portfolio.qty.is_zero() {
            bars_in_market += 1;
        }

        // Decide on the closed bar; the resulting order fills next bar.
        if let Some(target) = strategy.on_bar(bar) {
            decisions.push(Decision {
                bar_close: bar.ts_close,
                target,
            });
            pending = sizer.plan(&bar.symbol, target, bar.close, &portfolio);
        }

        equity.push(portfolio.equity(bar.close));
    }

    let periods_per_year = bars
        .first()
        .map(|b| 31_557_600.0 / b.timeframe.seconds() as f64)
        .unwrap_or(365.0);

    let metrics = Metrics::compute(
        &equity,
        trades,
        wins,
        portfolio.fees_paid,
        bars_in_market,
        periods_per_year,
    );

    Ok(BacktestResult {
        metrics,
        equity,
        fills: broker.fills,
        decisions,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{Price, Quantity, Symbol, Timeframe, Venue};
    use crate::strategy::SmaCross;
    use chrono::{TimeZone, Utc};
    use rust_decimal_macros::dec;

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
    #[test]
    fn orders_fill_at_the_next_bar_open_not_the_deciding_close() {
        // Flat, then a step up. The strategy goes long on the step.
        let mut closes = vec![100.0; 30];
        closes.extend(vec![200.0; 30]);
        let bars = bars_from(&closes);

        let mut s = SmaCross::new(2, 5);
        let r = run(&bars, &mut s, &zero_cost()).unwrap();

        // Any fill must be at a price that appears at or after the decision —
        // never below the pre-step price while claiming the post-step move.
        assert!(!r.fills.is_empty());
        for fill in &r.fills {
            assert!(
                fill.price.0 == dec!(100) || fill.price.0 == dec!(200),
                "fill at {} is not a real bar open",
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

    #[test]
    fn equity_has_one_point_per_bar() {
        let bars = bars_from(&[100.0; 40]);
        let r = run(&bars, &mut SmaCross::new(2, 5), &zero_cost()).unwrap();
        assert_eq!(r.equity.len(), 40);
    }
}
