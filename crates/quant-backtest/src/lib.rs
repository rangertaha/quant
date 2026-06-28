//! # quant-backtest
//!
//! Replays historical candles through a [`Strategy`] and simulates trading to
//! estimate performance. It drives the strategy via the same [`MarketEvent`]
//! interface the live system uses (backtest/live parity), and runs each emitted
//! [`Signal`] through a simple **simulated fill engine** with fees and slippage.
//!
//! ## Model (kept deliberately simple and explainable)
//! - **Long-only**: a `Buy` signal enters a long with all available cash; a
//!   `Sell` signal exits to cash. (Shorting/position-sizing come later.)
//! - **Fills** apply slippage (adverse price move) and a fee on notional.
//! - An **equity curve** (cash + position marked to market) is recorded each
//!   candle; from it we compute return, Sharpe, and max drawdown.
//!
//! ## What this crate teaches (Rust)
//! - Iterating with state, `match` on enums, and `slice::windows` for returns.
//! - Separating pure metric functions (testable) from the simulation loop.

use quant_core::{Candle, Ctx, MarketEvent, Portfolio, Side, Strategy, Timeframe};
use rust_decimal::prelude::{FromPrimitive, ToPrimitive};
use rust_decimal::Decimal;
use serde::Serialize;

/// Costs + sizing for the simulated fill engine.
#[derive(Debug, Clone, Copy)]
pub struct BacktestConfig {
    /// Fee per trade as a fraction of notional (e.g. `0.001` = 10 bps).
    pub fee_rate: f64,
    /// Slippage as a fraction, applied against you on every fill.
    pub slippage: f64,
    /// Fraction of current equity to deploy per position (`1.0` = full).
    pub position_fraction: f64,
    /// Allow short positions on a `Sell` signal (else `Sell` just goes flat).
    pub allow_short: bool,
}

impl Default for BacktestConfig {
    fn default() -> Self {
        BacktestConfig {
            fee_rate: 0.001,
            slippage: 0.0005,
            position_fraction: 1.0,
            allow_short: false,
        }
    }
}

/// Performance summary of a backtest run.
#[derive(Debug, Clone, Serialize)]
pub struct Report {
    /// Signals the strategy emitted.
    pub signals: usize,
    /// Orders actually executed (entries + exits).
    pub trades: usize,
    /// Completed round trips (a buy later closed by a sell).
    pub round_trips: usize,
    /// Fraction of round trips that were profitable (`0..1`).
    pub win_rate: f64,
    /// Profit/loss in account currency.
    pub pnl: Decimal,
    /// Total return as a percentage of starting capital.
    pub return_pct: f64,
    /// Annualized Sharpe ratio (0 if undefined).
    pub sharpe: f64,
    /// Worst peak-to-trough equity drop, as a fraction (`0..1`).
    pub max_drawdown: f64,
    /// Equity at the end of the run.
    pub final_equity: Decimal,
}

/// Runs backtests with a given cost model.
#[derive(Default)]
pub struct Backtester {
    config: BacktestConfig,
}

impl Backtester {
    pub fn new() -> Self {
        Backtester::default()
    }

    pub fn with_config(config: BacktestConfig) -> Self {
        Backtester { config }
    }

    /// Replay `candles` through `strategy`, simulating long/short trading with
    /// position sizing, and return a performance [`Report`].
    ///
    /// Each signal sets a **target position** (long, short, or flat); the engine
    /// trades the delta to reach it, applying slippage + fees and tracking the
    /// signed position's average entry for realized-P&L stats.
    pub fn run(
        &self,
        strategy: &mut dyn Strategy,
        candles: &[Candle],
        starting_cash: Decimal,
    ) -> anyhow::Result<Report> {
        let start_cash = starting_cash.to_f64().unwrap_or(0.0);
        let cfg = &self.config;

        let mut cash = start_cash;
        let mut qty = 0.0f64; // signed: + long, - short
        let mut entry = 0.0f64; // avg entry price of the current position

        let mut ctx = Ctx {
            portfolio: Portfolio::new(starting_cash),
        };

        let mut equity_curve: Vec<f64> = Vec::with_capacity(candles.len());
        let (mut signals, mut trades, mut round_trips, mut wins) = (0usize, 0usize, 0usize, 0usize);

        for candle in candles {
            let price = candle.close.to_f64().unwrap_or(0.0);
            if price <= 0.0 {
                equity_curve.push(cash + qty * price);
                continue;
            }

            for sig in strategy.on_event(&mut ctx, &MarketEvent::Candle(candle.clone())) {
                signals += 1;
                let equity = cash + qty * price;

                // The signal sets a TARGET position; trade the delta to reach it.
                let target = match sig.side {
                    Side::Buy => equity * cfg.position_fraction / price,
                    Side::Sell if cfg.allow_short => -equity * cfg.position_fraction / price,
                    Side::Sell => 0.0,
                };
                let delta = target - qty;
                if delta.abs() < 1e-9 {
                    continue;
                }

                // Slippage works against the trade direction.
                let exec = if delta > 0.0 {
                    price * (1.0 + cfg.slippage)
                } else {
                    price * (1.0 - cfg.slippage)
                };
                let fee = delta.abs() * exec * cfg.fee_rate;

                // Realize P&L on the part of the existing position being closed.
                if qty != 0.0 && delta.signum() != qty.signum() {
                    let closed = delta.abs().min(qty.abs());
                    let realized = closed * (exec - entry) * qty.signum();
                    round_trips += 1;
                    if realized > 0.0 {
                        wins += 1;
                    }
                }

                cash -= delta * exec + fee;
                let new_qty = qty + delta;

                if qty == 0.0 || delta.signum() == qty.signum() {
                    // Opening or increasing: volume-weighted average entry.
                    let denom = qty.abs() + delta.abs();
                    entry = (entry * qty.abs() + exec * delta.abs()) / denom;
                } else if new_qty == 0.0 {
                    entry = 0.0; // fully closed
                } else if new_qty.signum() != qty.signum() {
                    entry = exec; // flipped: the new position is entered at exec
                }
                // (reduced but same sign: entry unchanged)

                qty = new_qty;
                trades += 1;
            }

            ctx.portfolio.cash = Decimal::from_f64(cash).unwrap_or_default();
            equity_curve.push(cash + qty * price);
        }

        let final_equity = equity_curve.last().copied().unwrap_or(start_cash);
        let pnl = final_equity - start_cash;
        let return_pct = if start_cash != 0.0 {
            pnl / start_cash * 100.0
        } else {
            0.0
        };
        let win_rate = if round_trips > 0 {
            wins as f64 / round_trips as f64
        } else {
            0.0
        };

        let returns = period_returns(&equity_curve);
        let sharpe = sharpe_ratio(&returns, periods_per_year(candles));
        let max_drawdown = max_drawdown(&equity_curve);

        tracing::info!(
            strategy = strategy.name(),
            signals,
            trades,
            return_pct,
            "backtest complete"
        );

        Ok(Report {
            signals,
            trades,
            round_trips,
            win_rate,
            pnl: Decimal::from_f64(pnl).unwrap_or_default(),
            return_pct,
            sharpe,
            max_drawdown,
            final_equity: Decimal::from_f64(final_equity).unwrap_or_default(),
        })
    }
}

/// Per-step simple returns from an equity curve.
fn period_returns(equity: &[f64]) -> Vec<f64> {
    equity
        .windows(2)
        .filter(|w| w[0] != 0.0)
        .map(|w| w[1] / w[0] - 1.0)
        .collect()
}

/// Annualized Sharpe ratio (excess return assumed over a 0% risk-free rate).
fn sharpe_ratio(returns: &[f64], periods_per_year: f64) -> f64 {
    if returns.len() < 2 {
        return 0.0;
    }
    let n = returns.len() as f64;
    let mean = returns.iter().sum::<f64>() / n;
    // Sample variance (n-1 denominator).
    let var = returns.iter().map(|r| (r - mean).powi(2)).sum::<f64>() / (n - 1.0);
    let std = var.sqrt();
    if std == 0.0 {
        return 0.0;
    }
    (mean / std) * periods_per_year.sqrt()
}

/// Worst peak-to-trough drop in the equity curve, as a fraction (`0..1`).
fn max_drawdown(equity: &[f64]) -> f64 {
    let mut peak = f64::MIN;
    let mut worst = 0.0;
    for &e in equity {
        if e > peak {
            peak = e;
        }
        if peak > 0.0 {
            let dd = (peak - e) / peak;
            if dd > worst {
                worst = dd;
            }
        }
    }
    worst
}

/// How many candles of this timeframe occur per year (for annualization).
fn periods_per_year(candles: &[Candle]) -> f64 {
    match candles.first().map(|c| c.timeframe) {
        Some(Timeframe::M1) => 525_600.0,
        Some(Timeframe::M5) => 105_120.0,
        Some(Timeframe::M15) => 35_040.0,
        Some(Timeframe::H1) => 8_760.0,
        Some(Timeframe::H4) => 2_190.0,
        Some(Timeframe::D1) => 365.0,
        None => 252.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn max_drawdown_basic() {
        // Peak 100 -> trough 80 = 20% drawdown.
        let curve = [100.0, 110.0, 88.0, 120.0, 96.0];
        // Peak 110 -> 88 is 20%; peak 120 -> 96 is 20%.
        assert!((max_drawdown(&curve) - 0.2).abs() < 1e-9);
    }

    #[test]
    fn sharpe_zero_when_flat() {
        let curve = [100.0, 100.0, 100.0];
        let r = period_returns(&curve);
        assert_eq!(sharpe_ratio(&r, 252.0), 0.0);
    }

    #[test]
    fn sharpe_positive_for_steady_gains() {
        // Steadily rising equity -> positive Sharpe.
        let curve: Vec<f64> = (0..30).map(|i| 100.0 * 1.01_f64.powi(i)).collect();
        let r = period_returns(&curve);
        assert!(sharpe_ratio(&r, 252.0) > 0.0);
    }

    // A strategy that emits a preset signal per candle, for deterministic tests.
    struct Scripted {
        sides: Vec<Option<quant_core::Side>>,
        i: usize,
    }
    impl quant_core::Strategy for Scripted {
        fn name(&self) -> &str {
            "scripted"
        }
        fn on_event(
            &mut self,
            _ctx: &mut quant_core::Ctx,
            event: &quant_core::MarketEvent,
        ) -> Vec<quant_core::Signal> {
            let candle = match event {
                quant_core::MarketEvent::Candle(c) => c,
                _ => return vec![],
            };
            let side = self.sides.get(self.i).copied().flatten();
            self.i += 1;
            side.map(|s| {
                vec![quant_core::Signal {
                    symbol: candle.symbol.clone(),
                    side: s,
                    strength: 1.0,
                    ts: candle.ts,
                }]
            })
            .unwrap_or_default()
        }
    }

    fn candles(prices: &[i64]) -> Vec<Candle> {
        use chrono::Utc;
        prices
            .iter()
            .enumerate()
            .map(|(i, &p)| Candle {
                venue: quant_core::Venue::Coinbase,
                symbol: quant_core::Symbol::new("BTC-USD"),
                timeframe: Timeframe::D1,
                ts: Utc::now() + chrono::Duration::days(i as i64),
                open: Decimal::from(p),
                high: Decimal::from(p),
                low: Decimal::from(p),
                close: Decimal::from(p),
                volume: Decimal::ONE,
            })
            .collect()
    }

    #[test]
    fn long_profits_when_price_rises() {
        let mut s = Scripted {
            sides: vec![Some(quant_core::Side::Buy), None],
            i: 0,
        };
        // Buy at 100, hold to 110.
        let report = Backtester::new()
            .run(&mut s, &candles(&[100, 110]), Decimal::from(100_000))
            .unwrap();
        assert!(report.return_pct > 0.0, "long should profit on a rise");
    }

    #[test]
    fn short_profits_when_price_falls() {
        let cfg = BacktestConfig {
            allow_short: true,
            ..Default::default()
        };
        let mut s = Scripted {
            sides: vec![Some(quant_core::Side::Sell), None],
            i: 0,
        };
        // Short at 100, price falls to 90 -> profit.
        let report = Backtester::with_config(cfg)
            .run(&mut s, &candles(&[100, 90]), Decimal::from(100_000))
            .unwrap();
        assert!(report.return_pct > 0.0, "short should profit on a fall");
        assert!(report.trades >= 1);
    }

    #[test]
    fn no_short_when_disabled() {
        // allow_short = false (default): a Sell from flat does nothing.
        let mut s = Scripted {
            sides: vec![Some(quant_core::Side::Sell), None],
            i: 0,
        };
        let report = Backtester::new()
            .run(&mut s, &candles(&[100, 90]), Decimal::from(100_000))
            .unwrap();
        assert_eq!(report.trades, 0);
        assert!(report.return_pct.abs() < 1e-9);
    }
}
