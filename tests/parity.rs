//! M2 gate: a scripted bot must behave identically to the compiled strategy.

use chrono::{TimeZone, Utc};
use rust_decimal::Decimal;
use rust_decimal_macros::dec;

use quant::backtest::{run, BacktestConfig};
use quant::core::{Bar, Price, Quantity, Symbol, Timeframe, Venue};
use quant::engine::{FillConfig, SizerConfig};
use quant::plugins::process::strategy::SmaCross;
use quant::script::RhaiBot;

/// The same logic the compiled `SmaCross` implements.
const SMA_CROSS_RHAI: &str = r#"
    fn config() {
        #{ instrument: "BTC-USD", timeframe: "1h",
           indicators: #{ fast: sma(20), slow: sma(50) } }
    }
    fn on_bar(ctx) {
        if ctx.fast > ctx.slow { 1.0 } else { 0.0 }
    }
"#;

fn synthetic_bars(n: usize) -> Vec<Bar> {
    (0..n)
        .map(|i| {
            // Deterministic, oscillating, with enough trend to cross.
            let c = 100.0 + (i as f64 / 17.0).sin() * 20.0 + (i as f64 / 200.0) * 15.0;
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

fn config() -> BacktestConfig {
    BacktestConfig {
        starting_cash: dec!(10000),
        fill: FillConfig {
            fee_bps: 60,
            slippage_bps: 5,
        },
        sizer: SizerConfig::default(),
        enforce_risk: true,
        limits: quant::engine::GateLimits::single_strategy(),
    }
}

/// **The M2 gate.** If these diverge, the scripting layer is not a faithful
/// way to express a strategy, and every result produced through it is suspect.
#[test]
fn a_rhai_bot_matches_the_compiled_strategy_exactly() {
    let bars = synthetic_bars(2000);

    let compiled = run(&bars, &mut SmaCross::new(20, 50), &config()).unwrap();
    let scripted = run(
        &bars,
        &mut RhaiBot::compile("sma_cross", SMA_CROSS_RHAI).unwrap(),
        &config(),
    )
    .unwrap();

    assert!(compiled.metrics.trades > 0, "the test must actually trade");
    assert_eq!(
        compiled.metrics.trades, scripted.metrics.trades,
        "trade counts differ"
    );
    assert_eq!(compiled.equity, scripted.equity, "equity curves differ");
    assert_eq!(compiled.fills.len(), scripted.fills.len());
    for (a, b) in compiled.fills.iter().zip(&scripted.fills) {
        assert_eq!(a, b, "fills differ");
    }
    assert_eq!(
        compiled.metrics.ending_equity,
        scripted.metrics.ending_equity
    );
}

/// Determinism: the same script over the same bars, twice.
#[test]
fn scripted_runs_are_deterministic() {
    let bars = synthetic_bars(1000);
    let a = run(
        &bars,
        &mut RhaiBot::compile("b", SMA_CROSS_RHAI).unwrap(),
        &config(),
    )
    .unwrap();
    let b = run(
        &bars,
        &mut RhaiBot::compile("b", SMA_CROSS_RHAI).unwrap(),
        &config(),
    )
    .unwrap();
    assert_eq!(a.equity, b.equity);
}

/// A bot whose indicators warm at different rates must still see every bar.
#[test]
fn mixed_period_indicators_stay_in_sync() {
    const MIXED: &str = r#"
        fn config() {
            #{ indicators: #{ a: sma(3), b: sma(7), c: sma(11) } }
        }
        fn on_bar(ctx) {
            if ctx.a > ctx.b && ctx.b > ctx.c { 1.0 } else { 0.0 }
        }
    "#;
    let bars = synthetic_bars(60);
    let mut bot = RhaiBot::compile("mixed", MIXED).unwrap();

    use quant::plugins::process::strategy::Strategy;
    // The slowest indicator is sma(11): the 11th bar (index 10) completes it.
    for (i, bar) in bars.iter().enumerate().take(10) {
        assert_eq!(bot.on_bar(bar), None, "still warming at bar {i}");
    }
    assert!(
        bot.on_bar(&bars[10]).is_some(),
        "all three must have seen bars 0..10"
    );
}

// ---------------------------------------------------------------------------
// M4 gate: the same script, driven by recorded ticks, must make the same
// decisions as when driven by bars.
// ---------------------------------------------------------------------------

use chrono::DateTime;
use quant::backtest::compare_parity;
use quant::core::event::Tick;
use quant::data::aggregate::aggregate;

/// Synthesize ticks that fold into a known bar series.
fn ticks_for(bars: &[Bar], per_bar: usize) -> Vec<Tick> {
    let mut out = Vec::new();
    for bar in bars {
        let secs = bar.timeframe.seconds();
        for k in 0..per_bar {
            // First tick carries the open, last carries the close; the middle
            // ones stay inside [low, high] so OHLC folds back correctly.
            let price = if k == 0 {
                bar.open
            } else if k == per_bar - 1 {
                bar.close
            } else if k == 1 {
                bar.high
            } else if k == 2 {
                bar.low
            } else {
                bar.close
            };
            let offset = (k as i64 * secs) / per_bar as i64;
            out.push(Tick {
                ts: bar.ts_open + chrono::Duration::seconds(offset),
                symbol: bar.symbol.clone(),
                price,
                size: Quantity(dec!(0.25)),
            });
        }
    }
    out
}

/// **The M4 gate.** Aggregating recorded ticks must reconstruct the bars a
/// strategy saw, and the strategy must then make an identical decision trace.
///
/// If these diverge, "same code, three modes" is false: the live path would be
/// deciding on different data than the backtest that validated it, and
/// `quant compare` would misreport the difference as slippage.
#[test]
fn ticks_replayed_reproduce_the_bar_driven_decision_trace() {
    let bars = synthetic_bars(600);
    let ticks = ticks_for(&bars, 5);

    // Fold the ticks back into bars, as the live path does.
    let now: DateTime<Utc> = bars.last().unwrap().ts_close;
    let rebuilt = aggregate(&ticks, Timeframe::H1, Venue::Coinbase, now);

    assert_eq!(
        rebuilt.len(),
        bars.len(),
        "tick fold must recover every bar"
    );
    for (a, b) in bars.iter().zip(&rebuilt) {
        assert_eq!(a.ts_open, b.ts_open, "bucket boundaries must match");
        assert_eq!(a.ts_close, b.ts_close);
        assert_eq!(a.open, b.open);
        assert_eq!(a.high, b.high);
        assert_eq!(a.low, b.low);
        assert_eq!(a.close, b.close);
    }

    // Same script over each series.
    let from_bars = run(
        &bars,
        &mut RhaiBot::compile("b", SMA_CROSS_RHAI).unwrap(),
        &config(),
    )
    .unwrap();
    let from_ticks = run(
        &rebuilt,
        &mut RhaiBot::compile("b", SMA_CROSS_RHAI).unwrap(),
        &config(),
    )
    .unwrap();

    let report = compare_parity(&from_bars.decisions, &from_ticks.decisions);
    assert!(
        report.is_identical(),
        "decision traces diverged: {:?}",
        report.divergences
    );
    assert!(
        report.decisions > 0,
        "the test must actually decide something"
    );
}

/// A dropped tick changes the bar, and therefore the decisions. The gate must
/// *catch* that rather than smooth over it — this is the reconnect-gap failure
/// that would otherwise be misread as slippage.
#[test]
fn a_dropped_tick_is_detected_as_a_divergence() {
    let bars = synthetic_bars(400);
    let ticks = ticks_for(&bars, 5);

    // Simulate a reconnect gap: lose an entire bar's worth of ticks, so that
    // bar never forms. With 5 ticks per bar, indices 500..505 are one bucket.
    let mut damaged = ticks.clone();
    damaged.drain(500..505);

    let now = bars.last().unwrap().ts_close;
    let intact = aggregate(&ticks, Timeframe::H1, Venue::Coinbase, now);
    let lossy = aggregate(&damaged, Timeframe::H1, Venue::Coinbase, now);

    let a = run(
        &intact,
        &mut RhaiBot::compile("b", SMA_CROSS_RHAI).unwrap(),
        &config(),
    )
    .unwrap();
    let b = run(
        &lossy,
        &mut RhaiBot::compile("b", SMA_CROSS_RHAI).unwrap(),
        &config(),
    )
    .unwrap();

    assert_eq!(
        lossy.len(),
        intact.len() - 1,
        "a lost bucket must produce one fewer bar"
    );

    let report = compare_parity(&a.decisions, &b.decisions);
    assert!(
        !report.is_identical(),
        "a lost bar must shift the decision trace, and be visible as a divergence \
         rather than misread as slippage"
    );
}

/// Decision traces are themselves deterministic.
#[test]
fn decision_traces_are_reproducible() {
    let bars = synthetic_bars(500);
    let a = run(
        &bars,
        &mut RhaiBot::compile("b", SMA_CROSS_RHAI).unwrap(),
        &config(),
    )
    .unwrap();
    let b = run(
        &bars,
        &mut RhaiBot::compile("b", SMA_CROSS_RHAI).unwrap(),
        &config(),
    )
    .unwrap();
    assert!(compare_parity(&a.decisions, &b.decisions).is_identical());
}
