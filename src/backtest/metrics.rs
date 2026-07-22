//! Run metrics.
//!
//! `costs` deserves the same prominence as returns: a strategy whose edge is
//! smaller than its transaction costs looks profitable in a naive backtest and
//! loses money live. Reporting cost as a fraction of gross P&L makes that
//! visible immediately rather than after three months of paper trading.

use rust_decimal::prelude::ToPrimitive;
use rust_decimal::Decimal;

#[derive(Debug, Clone, Default)]
pub struct Metrics {
    pub bars: usize,
    /// Individual executions.
    pub trades: usize,
    /// Completed entry->exit cycles. `win_rate` is measured against THIS, not
    /// against fills — otherwise it caps near 0.5 by construction.
    pub round_trips: usize,
    pub starting_equity: f64,
    pub ending_equity: f64,
    pub total_return: f64,
    pub max_drawdown: f64,
    pub sharpe: f64,
    pub fees: f64,
    pub gross_pnl: f64,
    /// Fees as a fraction of gross P&L. The number that reveals a thin edge.
    pub cost_ratio: f64,
    pub win_rate: f64,
    pub time_in_market: f64,
}

impl Metrics {
    /// `equity` is the mark-to-market curve, one point per bar.
    pub fn compute(
        equity: &[Decimal],
        trades: usize,
        round_trips: usize,
        wins: usize,
        fees: Decimal,
        bars_in_market: usize,
        periods_per_year: f64,
    ) -> Metrics {
        let f = |d: Decimal| d.to_f64().unwrap_or(0.0);
        let bars = equity.len();
        let fees = f(fees);

        // 0 bars: nothing ran (or fills landed before the first bar closed — a
        // transient the next bar's persist corrects). With NO equity point there
        // is no basis for any money metric, so report an empty run — not a phantom
        // P&L from `fees` alone (which `end - start + fees` would fabricate on an
        // empty curve).
        if bars == 0 {
            return Metrics {
                bars: 0,
                trades,
                round_trips,
                ..Default::default()
            };
        }

        let start = f(equity[0]);
        let end = f(equity[bars - 1]);
        let total_return = if start > 0.0 { end / start - 1.0 } else { 0.0 };

        // Sharpe and drawdown need a bar-to-bar return series (`windows(2)`); a
        // single bar has none, so both are 0 there. EVERYTHING ELSE (P&L, cost
        // ratio, time in market) is computed uniformly for `bars >= 1`, so a
        // fee-eaten single-bar run does not read as cost-clean (cost_ratio 0 with
        // the fee warning suppressed) — the self-inconsistency a naive single-bar
        // special case introduces.
        let (sharpe, max_dd) = if bars >= 2 {
            let mut returns = Vec::with_capacity(bars - 1);
            for w in equity.windows(2) {
                let (a, b) = (f(w[0]), f(w[1]));
                returns.push(if a > 0.0 { b / a - 1.0 } else { 0.0 });
            }
            let mean = returns.iter().sum::<f64>() / returns.len() as f64;
            let variance =
                returns.iter().map(|r| (r - mean).powi(2)).sum::<f64>() / returns.len() as f64;
            let stddev = variance.sqrt();
            let sharpe = if stddev > 0.0 {
                mean / stddev * periods_per_year.sqrt()
            } else {
                0.0
            };
            // Peak-to-trough, the worst it ever felt.
            let (mut peak, mut max_dd) = (f(equity[0]), 0.0f64);
            for e in equity.iter().map(|d| f(*d)) {
                peak = peak.max(e);
                if peak > 0.0 {
                    max_dd = max_dd.max((peak - e) / peak);
                }
            }
            (sharpe, max_dd)
        } else {
            (0.0, 0.0)
        };

        let gross_pnl = end - start + fees;
        Metrics {
            bars,
            trades,
            starting_equity: start,
            ending_equity: end,
            total_return,
            max_drawdown: max_dd,
            sharpe,
            fees,
            gross_pnl,
            // When gross P&L is ~0 and fees are not, costs consumed the ENTIRE
            // edge. Reporting 0.0 there would show the worst possible outcome
            // as the cleanest — the exact case this metric exists to reveal.
            cost_ratio: if gross_pnl.abs() > 1e-9 {
                fees / gross_pnl.abs()
            } else if fees > 0.0 {
                f64::INFINITY
            } else {
                0.0
            },
            round_trips,
            win_rate: if round_trips > 0 {
                wins as f64 / round_trips as f64
            } else {
                0.0
            },
            time_in_market: bars_in_market as f64 / bars as f64,
        }
    }

    /// Warnings the tool volunteers. Knowing a result is untrustworthy and not
    /// saying so is how a backtest produces confidence instead of caution.
    pub fn warnings(&self) -> Vec<String> {
        let mut w = Vec::new();
        if self.cost_ratio.is_infinite() {
            w.push(format!(
                "costs ({:.2}) consumed the entire gross edge — no tradeable margin",
                self.fees
            ));
        } else if self.cost_ratio > 0.15 {
            w.push(format!(
                "costs are {:.0}% of gross P&L — the edge is thin relative to fees",
                self.cost_ratio * 100.0
            ));
        }
        if self.trades < 30 {
            w.push(format!(
                "only {} trades — not statistically meaningful",
                self.trades
            ));
        }
        if self.trades == 0 {
            w.push("no trades: the strategy never fired over this range".into());
        }
        w
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    #[test]
    fn a_flat_curve_has_no_return_and_no_drawdown() {
        let m = Metrics::compute(&[dec!(100); 10], 0, 0, 0, dec!(0), 0, 8760.0);
        assert_eq!(m.total_return, 0.0);
        assert_eq!(m.max_drawdown, 0.0);
        assert_eq!(m.sharpe, 0.0);
    }

    #[test]
    fn drawdown_is_peak_to_trough() {
        let eq = vec![dec!(100), dec!(120), dec!(90), dec!(110)];
        let m = Metrics::compute(&eq, 0, 0, 0, dec!(0), 0, 8760.0);
        assert!((m.max_drawdown - 0.25).abs() < 1e-9, "120 -> 90 is 25%");
    }

    #[test]
    fn total_return_is_end_over_start() {
        let eq = vec![dec!(100), dec!(150)];
        let m = Metrics::compute(&eq, 0, 0, 0, dec!(0), 0, 8760.0);
        assert!((m.total_return - 0.5).abs() < 1e-9);
    }

    /// The metric that reveals a strategy eaten by its own costs.
    #[test]
    fn cost_ratio_exposes_a_thin_edge() {
        // Net +10 after paying 90 in fees: gross was 100, so costs are 90%.
        let eq = vec![dec!(1000), dec!(1010)];
        let m = Metrics::compute(&eq, 50, 25, 12, dec!(90), 0, 8760.0);
        assert!((m.cost_ratio - 0.9).abs() < 1e-9);
        assert!(m.warnings().iter().any(|w| w.contains("costs are")));
    }

    /// The worst case must not read as the cleanest. Equity 1000 -> 910 with
    /// 90 in fees means gross P&L was exactly zero: costs ate 100% of the edge.
    #[test]
    fn costs_consuming_the_whole_edge_are_not_reported_as_zero() {
        let eq = vec![dec!(1000), dec!(910)];
        let m = Metrics::compute(&eq, 10, 5, 2, dec!(90), 0, 8760.0);
        assert!(m.cost_ratio.is_infinite(), "got {}", m.cost_ratio);
        assert!(m.warnings().iter().any(|w| w.contains("entire gross edge")));
    }

    /// win_rate must be measured against completed round trips. Against fills
    /// it caps near 0.5, so a perfect strategy reads as a coin flip.
    #[test]
    fn win_rate_is_measured_against_round_trips_not_fills() {
        // 2 fills = 1 round trip, and it won.
        let m = Metrics::compute(&[dec!(1000), dec!(1476)], 2, 1, 1, dec!(0), 1, 8760.0);
        assert_eq!(m.trades, 2);
        assert_eq!(m.round_trips, 1);
        assert_eq!(m.win_rate, 1.0, "one winning round trip is 100%");
    }

    #[test]
    fn a_zero_trade_run_warns_loudly() {
        let m = Metrics::compute(&[dec!(100); 10], 0, 0, 0, dec!(0), 0, 8760.0);
        assert!(m.warnings().iter().any(|w| w.contains("no trades")));
    }

    /// A single-bar backtest has no return series, but its one equity point is
    /// real — it must be reported as starting = ending equity, not a phantom $0
    /// that contradicts the equity vector.
    #[test]
    fn a_single_bar_reports_its_real_equity_not_zero() {
        let m = Metrics::compute(&[dec!(10000)], 0, 0, 0, dec!(0), 1, 8760.0);
        assert_eq!(m.bars, 1);
        assert_eq!(m.starting_equity, 10000.0);
        assert_eq!(m.ending_equity, 10000.0);
        assert_eq!(m.total_return, 0.0);
        // The non-return metrics are computed uniformly (not left at 0): a bar
        // fully in-market reports time_in_market 1.0.
        assert_eq!(m.time_in_market, 1.0);
    }

    /// A fee-eaten single-bar run must NOT read as cost-clean: cost_ratio and the
    /// fee warning are computed the same as the multi-bar path (gross_pnl == fees
    /// on one bar → cost_ratio 1.0 → "100% of gross P&L" warning), not suppressed.
    #[test]
    fn a_single_bar_with_fees_is_not_reported_cost_clean() {
        let m = Metrics::compute(&[dec!(10000)], 1, 0, 0, dec!(5), 1, 8760.0);
        assert_eq!(m.fees, 5.0);
        assert_eq!(m.gross_pnl, 5.0, "end - start + fees = 0 + fees");
        assert_eq!(m.cost_ratio, 1.0, "fees / |gross_pnl| = 1.0, not a clean 0");
        assert!(m.warnings().iter().any(|w| w.contains("gross P&L")));
    }

    /// An empty backtest (no bars) is all zeros — even when fills bumped `fees`
    /// before the first bar closed (a transient the next bar corrects). With no
    /// equity point there is no basis to report a P&L, so `fees`/`gross_pnl` stay
    /// 0 rather than fabricating a phantom.
    #[test]
    fn an_empty_run_is_all_zeros_even_with_stray_fees() {
        let m = Metrics::compute(&[], 1, 0, 0, dec!(5), 0, 8760.0);
        assert_eq!(m.bars, 0);
        assert_eq!(m.starting_equity, 0.0);
        assert_eq!(m.ending_equity, 0.0);
        assert_eq!(m.fees, 0.0, "no equity basis → no fee report");
        assert_eq!(m.gross_pnl, 0.0);
    }
}
