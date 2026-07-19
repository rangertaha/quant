//! M2 gate: a scripted bot must behave identically to the compiled strategy.

use chrono::{TimeZone, Utc};
use rust_decimal::Decimal;
use rust_decimal_macros::dec;

use quant::backtest::{run, BacktestConfig};
use quant::core::{Bar, Price, Quantity, Symbol, Timeframe, Venue};
use quant::engine::{FillConfig, SizerConfig};
use quant::script::RhaiBot;
use quant::strategy::SmaCross;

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

    use quant::strategy::Strategy;
    // The slowest indicator is sma(11): the 11th bar (index 10) completes it.
    for (i, bar) in bars.iter().enumerate().take(10) {
        assert_eq!(bot.on_bar(bar), None, "still warming at bar {i}");
    }
    assert!(
        bot.on_bar(&bars[10]).is_some(),
        "all three must have seen bars 0..10"
    );
}
