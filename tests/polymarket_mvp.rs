//! Polymarket MVP — Stage C: the data→bot→order loop end-to-end, in dry-run.
//!
//! Stage A synthesizes a tick at the book MID (a probability, 0..1) per book
//! update; Stage B ships `strategies/polymarket_threshold.rhai`, a band bot that
//! reads that mid as `ctx.close`. This test closes the loop with **zero money at
//! risk**: it drives synthesized Polymarket mid-ticks through the SAME pipeline a
//! backtest and the live/paper runner use — aggregate → bot → sizer → risk gate
//! → simulated fills → metrics — and asserts the band actually trades.
//!
//! It is deliberately the real decision path, not a mock: `backtest::run` is what
//! `quant bot test` executes, and `RhaiBot` is the same strategy type the live
//! loop compiles. Real order placement (EIP-712 CLOB) is Stage D and stays behind
//! the operator arming gate — nothing here can reach a venue or a credential.

use chrono::{TimeZone, Utc};
use rust_decimal::Decimal;
use rust_decimal_macros::dec;

use quant::backtest::{run, BacktestConfig};
use quant::core::event::Tick;
use quant::core::{Price, Quantity, Symbol, Timeframe, Venue};
use quant::data::aggregate::aggregate;
use quant::engine::{FillConfig, GateLimits, SizerConfig};
use quant::script::RhaiBot;

/// The shipped MVP bot — bound to the real file so a strategy edit that breaks
/// the loop fails here, not in production.
const THRESHOLD_BOT: &str = include_str!("../strategies/polymarket_threshold.rhai");

fn pm_symbol() -> Symbol {
    // A Polymarket instrument carries the CLOB token as `PM-<token_id>`.
    Symbol::new("PM-72936B47").unwrap()
}

/// One mid-price tick (size 0, exactly as Stage A's `stream_trades` synthesizes).
fn mid_tick(prob: f64, secs: i64) -> Tick {
    Tick {
        ts: Utc.timestamp_opt(1_704_117_600 + secs, 0).unwrap(),
        symbol: pm_symbol(),
        price: Price(Decimal::try_from(prob).unwrap()),
        size: Quantity(Decimal::ZERO),
    }
}

/// Walk the mid from cheap (0.30) up through the band to expensive (0.72),
/// several ticks per minute, so the 1-minute bars close on a probability path
/// that crosses both of the bot's thresholds (0.40 and 0.60).
fn probability_walk() -> Vec<Tick> {
    // Per-minute closing probabilities: cheap → band → expensive.
    let closes = [0.30, 0.34, 0.42, 0.50, 0.58, 0.65, 0.70, 0.72];
    let mut ticks = Vec::new();
    for (m, &p) in closes.iter().enumerate() {
        // Three ticks in the minute; the last one is the bar's close.
        let base = m as i64 * 60;
        ticks.push(mid_tick(p - 0.01, base + 5));
        ticks.push(mid_tick(p + 0.01, base + 25));
        ticks.push(mid_tick(p, base + 55));
    }
    ticks
}

fn config() -> BacktestConfig {
    BacktestConfig {
        starting_cash: dec!(10000),
        fill: FillConfig {
            fee_bps: 60,
            slippage_bps: 5,
        },
        sizer: SizerConfig::default(),
        // The SAME risk gate the live loop enforces — a dry-run that skipped it
        // would validate a path the real system never takes.
        enforce_risk: true,
        limits: GateLimits::single_strategy(),
    }
}

/// End-to-end: Polymarket mid-ticks → bars → threshold bot → sizer → gate →
/// simulated fills. The bot must take the band positions it documents, and the
/// pipeline must turn them into real fills that return to flat when the market
/// gets expensive.
#[test]
fn polymarket_threshold_bot_trades_the_band_end_to_end() {
    let ticks = probability_walk();
    // `now` is past the last tick so every minute bar is closed and emitted.
    let now = ticks.last().unwrap().ts + chrono::Duration::minutes(2);
    let bars = aggregate(&ticks, Timeframe::M1, Venue::PolymarketUs, now);
    assert_eq!(bars.len(), 8, "eight one-minute bars, one per close");

    let mut bot = RhaiBot::compile("pm", THRESHOLD_BOT).unwrap();
    let result = run(&bars, &mut bot, &config()).unwrap();

    // The bot emits a decision only when the target CHANGES (finalize_target
    // dedups). The walk crosses cheap → band → expensive exactly once, so the
    // emitted trace is [1.0, 0.5, 0.0].
    let targets: Vec<f64> = result.decisions.iter().map(|d| d.target).collect();
    assert_eq!(
        targets,
        vec![1.0, 0.5, 0.0],
        "band traversal: long (cheap) → half (in band) → flat (expensive)"
    );

    // Those three targets become real orders through the sizer + gate, and the
    // gate must not have refused any of them (single-strategy limits, small
    // probability prices — nothing trips daily-loss / concentration / rate).
    assert!(
        result.rejections.is_empty(),
        "no order was refused: {:?}",
        result.rejections
    );
    assert!(
        result.metrics.trades >= 2,
        "the band actually trades (got {} fills)",
        result.metrics.trades
    );

    // Going flat when expensive means the final position is closed — the run
    // ends in cash, having completed at least one full round trip.
    assert!(
        result.metrics.round_trips >= 1,
        "at least one entry→exit round trip"
    );
    assert!(
        !result.equity.is_empty() && result.metrics.ending_equity > 0.0,
        "a valued equity curve was produced"
    );
}

/// Determinism guard: the identical Polymarket session, run twice, is bit-for-bit
/// identical. The live/paper vs. replay parity claim rests on this.
#[test]
fn polymarket_dry_run_is_deterministic() {
    let ticks = probability_walk();
    let now = ticks.last().unwrap().ts + chrono::Duration::minutes(2);
    let bars = aggregate(&ticks, Timeframe::M1, Venue::PolymarketUs, now);

    let a = run(
        &bars,
        &mut RhaiBot::compile("pm", THRESHOLD_BOT).unwrap(),
        &config(),
    )
    .unwrap();
    let b = run(
        &bars,
        &mut RhaiBot::compile("pm", THRESHOLD_BOT).unwrap(),
        &config(),
    )
    .unwrap();

    assert_eq!(a.equity, b.equity, "equity curves diverge");
    assert_eq!(a.fills.len(), b.fills.len(), "fill counts diverge");
    for (x, y) in a.fills.iter().zip(&b.fills) {
        assert_eq!(x, y, "a fill diverges");
    }
}
