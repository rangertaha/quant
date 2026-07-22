//! Pure helpers for the `quant` binary: argument parsing and value formatting.
//!
//! These live in the library, not in `main.rs`, for one reason: they are the
//! parts of the CLI that have *logic* — a relative date to resolve, a bot spec
//! to split, a metric to format by kind — and logic must be testable without
//! spawning a process. `main.rs` keeps only the I/O: read the file, print the
//! string, drive the loop. Everything here is deterministic and unit-tested.

use std::fmt::Write as _;

use chrono::{DateTime, Duration, NaiveDate, TimeZone, Utc};
use rust_decimal::Decimal;

use crate::backtest::{compare_parity, run as run_backtest, BacktestConfig, Metrics, ParityReport};
use crate::core::event::Tick;
use crate::core::{Error, Price, Quantity, Result, Symbol, Timeframe, Venue};
use crate::data::aggregate::aggregate;
use crate::script::RhaiBot;

// -- dates -------------------------------------------------------------------

/// Resolve a `--from`/`--to` argument against a given `now`.
///
/// Accepts an absolute `YYYY-MM-DD`, or a relative shorthand: `30d` (days ago)
/// or `2y` (years ago, at 365 days). `now` is a parameter, not `Utc::now()`, so
/// the relative arithmetic is deterministic and testable — the binary passes
/// the real clock, a test passes a fixed instant.
pub fn parse_date_at(s: &str, now: DateTime<Utc>) -> Result<DateTime<Utc>> {
    let bad = || Error::Other(anyhow::anyhow!("expected YYYY-MM-DD, 30d or 2y — got {s}"));

    // Relative shorthand, computed with CHECKED arithmetic: an absurd value
    // (e.g. `200000000000d`) becomes a clean error, not a panic — both
    // `Duration::days` and `DateTime - Duration` panic when out of range, and the
    // `n * 365` multiply would silently wrap in the release profile.
    let relative = |n: i64, days_each: i64| -> Option<DateTime<Utc>> {
        let days = n.checked_mul(days_each)?;
        now.checked_sub_signed(Duration::try_days(days)?)
    };
    if let Some(rest) = s.strip_suffix('y') {
        if let Ok(n) = rest.parse::<i64>() {
            return relative(n, 365).ok_or_else(bad);
        }
    }
    if let Some(rest) = s.strip_suffix('d') {
        if let Ok(n) = rest.parse::<i64>() {
            return relative(n, 1).ok_or_else(bad);
        }
    }
    let date = NaiveDate::parse_from_str(s, "%Y-%m-%d").map_err(|_| bad())?;
    Ok(Utc.from_utc_datetime(&date.and_hms_opt(0, 0, 0).expect("midnight is valid")))
}

/// The same, resolved against the current wall clock. The one place `Utc::now()`
/// enters date parsing, so everything below it stays pure.
pub fn parse_date(s: &str) -> Result<DateTime<Utc>> {
    parse_date_at(s, Utc::now())
}

/// The optional catalogue window for a `--from`/`--to` pair.
///
/// `None` means "no window" — both bounds absent, use the whole catalogue.
/// Otherwise the window is applied when EITHER bound is present: an absent
/// `--from` opens at the epoch, an absent `--to` closes at `now`. Keying only off
/// `--from` was the bug that made a `--to`-only invocation silently run over the
/// whole catalogue. Errors if the parsed range is empty (`to <= from`).
pub fn resolve_window(
    from: Option<&str>,
    to: Option<&str>,
    now: DateTime<Utc>,
) -> Result<Option<crate::core::TimeRange>> {
    if from.is_none() && to.is_none() {
        return Ok(None);
    }
    let start = match from {
        Some(f) => parse_date_at(f, now)?,
        None => DateTime::<Utc>::MIN_UTC,
    };
    let end = match to {
        Some(t) => parse_date_at(t, now)?,
        None => now,
    };
    Ok(Some(crate::core::TimeRange::new(start, end)?))
}

// -- bot specs ---------------------------------------------------------------

/// One `--bot name=script.rhai:sleeve` argument, parsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotSpec {
    pub name: String,
    pub path: String,
    pub sleeve: Decimal,
}

/// Parse a `name=script.rhai:sleeve` deploy spec.
///
/// The `name=` prefix is required. The `:sleeve` suffix is optional and defaults
/// to `0.1` when **omitted**. But a suffix that is PRESENT and unparseable is a
/// typo, and this sizes real capital — silently falling back to 0.1 would deploy
/// `name=script.rhai:0.5x` at 10% instead of the intended 50%. So a present-but-
/// unparseable sleeve is a named error, not a silent default. The path is not
/// touched here — reading and compiling it is I/O the caller owns.
pub fn parse_bot_spec(spec: &str) -> Result<BotSpec> {
    let (name, rest) = spec.split_once('=').ok_or_else(|| {
        Error::Other(anyhow::anyhow!(
            "expected name=script.rhai:sleeve, got {spec}"
        ))
    })?;
    let (path, sleeve) = match rest.rsplit_once(':') {
        Some((path, s)) => {
            let sleeve = s.parse::<Decimal>().map_err(|_| {
                Error::Other(anyhow::anyhow!(
                    "bot {name}: sleeve {s:?} is not a number (e.g. {name}={path}:0.5)"
                ))
            })?;
            (path, sleeve)
        }
        // Suffix omitted: the documented default.
        None => (rest, Decimal::try_from(0.1).expect("0.1 is representable")),
    };
    Ok(BotSpec {
        name: name.to_string(),
        path: path.to_string(),
        sleeve,
    })
}

// -- metric formatting -------------------------------------------------------

/// Format a metric value by kind: ratios as percent, cash as dollars, counts as
/// integers, everything else (Sharpe) to two places.
pub fn fmt_metric(key: &str, v: f64) -> String {
    match key {
        "total_return" | "max_drawdown" | "win_rate" | "cost_ratio" | "time_in_market" => {
            format!("{:.2}%", v * 100.0)
        }
        "ending_equity" | "starting_equity" | "gross_pnl" | "fees" => format!("${v:.2}"),
        "trades" | "round_trips" | "bars" => format!("{v:.0}"),
        _ => format!("{v:.2}"),
    }
}

/// The signed B−A delta for a metric, in the same unit as [`fmt_metric`] —
/// percentage *points* for ratios, so a 5%→3% move reads `-2.00pp`.
pub fn fmt_delta(key: &str, d: f64) -> String {
    match key {
        "total_return" | "max_drawdown" | "win_rate" | "cost_ratio" | "time_in_market" => {
            format!("{:+.2}pp", d * 100.0)
        }
        "ending_equity" | "starting_equity" | "gross_pnl" | "fees" => fmt_signed_money(d),
        "trades" | "round_trips" | "bars" => format!("{d:+.0}"),
        _ => format!("{d:+.2}"),
    }
}

/// A signed dollar amount, sign ahead of the symbol: `+$42.00`, `-$3.10`.
///
/// The sign is chosen from the ROUNDED cents, not the raw value, so an amount
/// that rounds to zero (e.g. a `-0.004` fee delta) shows a clean `+$0.00` rather
/// than a misleading `-$0.00`.
pub fn fmt_signed_money(v: f64) -> String {
    let cents = (v * 100.0).round() / 100.0;
    let sign = if cents < 0.0 { "-" } else { "+" };
    format!("{sign}${:.2}", cents.abs())
}

// -- backtest presentation ---------------------------------------------------

/// Render the metrics block of a backtest summary — the return/Sharpe/drawdown
/// grid and any cost/trade warnings. The caller prints its own one-line header
/// (symbol, timeframe, elapsed) around this, which is the part that depends on
/// I/O values a test has no business supplying.
pub fn render_metrics_block(m: &Metrics) -> String {
    let mut s = String::new();
    let _ = writeln!(
        s,
        "     return   {:>9.2}%        Sharpe     {:>8.2}",
        m.total_return * 100.0,
        m.sharpe
    );
    let _ = writeln!(
        s,
        "     max DD   {:>9.2}%        trades     {:>8}",
        m.max_drawdown * 100.0,
        m.trades
    );
    let _ = writeln!(
        s,
        "     equity   {:>9.0}         win rate   {:>7.0}%",
        m.ending_equity,
        m.win_rate * 100.0
    );
    let _ = writeln!(
        s,
        "     fees     {:>9.2}         in market  {:>7.0}%",
        m.fees,
        m.time_in_market * 100.0
    );
    if m.gross_pnl.abs() > f64::EPSILON {
        let _ = writeln!(
            s,
            "                                costs      {:>7.0}% of gross",
            m.cost_ratio * 100.0
        );
    }
    for w in m.warnings() {
        let _ = writeln!(s, "  ⚠  {w}");
    }
    s
}

/// The id for a stored backtest artifact: `bt_<symbol>_<YYYYMMDDTHHMMSS>`, symbol
/// lowercased and de-hyphenated. `now` is a parameter so the id is deterministic
/// under test.
pub fn backtest_run_id(symbol: &str, now: DateTime<Utc>) -> String {
    format!(
        "bt_{}_{}",
        symbol.to_lowercase().replace('-', ""),
        now.format("%Y%m%dT%H%M%S")
    )
}

// -- verify-parity -----------------------------------------------------------

/// The result of a parity check: the decision-trace comparison plus the counts a
/// caller reports around it.
#[derive(Debug)]
pub struct ParityCheck {
    pub report: ParityReport,
    pub ticks: usize,
    pub bars: usize,
}

/// Parse recorded tick rows — as `quant paper --record` writes them — into
/// `Tick`s for the given symbol. A row missing a field, or with an unparseable
/// one, is skipped rather than aborting the replay.
pub fn parse_ticks(rows: &[serde_json::Value], symbol: &Symbol) -> Vec<Tick> {
    rows.iter()
        .filter_map(|r| {
            Some(Tick {
                ts: r.get("ts")?.as_str()?.parse().ok()?,
                symbol: symbol.clone(),
                price: Price(r.get("price")?.as_str()?.parse::<Decimal>().ok()?),
                size: Quantity(r.get("size")?.as_str()?.parse::<Decimal>().ok()?),
            })
        })
        .collect()
}

/// Replay a recorded tick session twice through the same runner and compare the
/// two decision traces — the core of `quant verify-parity`, with no file or
/// console I/O. Identical inputs must produce identical decisions, or the engine
/// is nondeterministic; that is exactly what the returned report asserts.
pub fn run_parity_check(ticks: &[Tick], source: &str, tf: Timeframe) -> Result<ParityCheck> {
    let end = ticks
        .last()
        .ok_or_else(|| Error::Other(anyhow::anyhow!("no ticks to replay")))?
        .ts;
    let bars = aggregate(ticks, tf, Venue::Coinbase, end);

    let a = run_backtest(
        &bars,
        &mut RhaiBot::compile("replay_a", source)?,
        &BacktestConfig::default(),
    )?;
    let b = run_backtest(
        &bars,
        &mut RhaiBot::compile("replay_b", source)?,
        &BacktestConfig::default(),
    )?;

    Ok(ParityCheck {
        report: compare_parity(&a.decisions, &b.decisions),
        ticks: ticks.len(),
        bars: bars.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    fn at(y: i32, m: u32, d: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(y, m, d, 0, 0, 0).unwrap()
    }

    // -- dates ---------------------------------------------------------------

    #[test]
    fn an_absolute_date_parses_to_utc_midnight() {
        assert_eq!(
            parse_date_at("2023-06-15", at(2030, 1, 1)).unwrap(),
            at(2023, 6, 15)
        );
    }

    // -- from/to window ------------------------------------------------------

    #[test]
    fn resolve_window_is_none_when_no_bounds_given() {
        assert_eq!(resolve_window(None, None, at(2026, 1, 1)).unwrap(), None);
    }

    #[test]
    fn resolve_window_to_only_opens_at_the_epoch() {
        // The bug this guards: a `--to` without `--from` used to be ignored.
        let now = at(2026, 1, 1);
        let w = resolve_window(None, Some("2023-06-01"), now)
            .unwrap()
            .unwrap();
        assert_eq!(w.start, DateTime::<Utc>::MIN_UTC);
        assert_eq!(w.end, at(2023, 6, 1));
    }

    #[test]
    fn resolve_window_from_only_closes_at_now() {
        let now = at(2026, 1, 1);
        let w = resolve_window(Some("2023-01-01"), None, now)
            .unwrap()
            .unwrap();
        assert_eq!(w.start, at(2023, 1, 1));
        assert_eq!(w.end, now);
    }

    #[test]
    fn resolve_window_both_bounds() {
        let now = at(2026, 1, 1);
        let w = resolve_window(Some("2023-01-01"), Some("2023-06-01"), now)
            .unwrap()
            .unwrap();
        assert_eq!(w.start, at(2023, 1, 1));
        assert_eq!(w.end, at(2023, 6, 1));
    }

    #[test]
    fn resolve_window_rejects_an_empty_range() {
        let now = at(2026, 1, 1);
        assert!(resolve_window(Some("2023-06-01"), Some("2023-01-01"), now).is_err());
    }

    #[test]
    fn days_ago_is_relative_to_now() {
        let now = at(2026, 1, 31);
        assert_eq!(parse_date_at("30d", now).unwrap(), at(2026, 1, 1));
    }

    #[test]
    fn years_ago_counts_365_days() {
        let now = at(2026, 1, 1);
        assert_eq!(parse_date_at("2y", now).unwrap(), now - Duration::days(730));
    }

    #[test]
    fn a_non_numeric_relative_falls_through_to_the_date_parser() {
        // "abcd" strips to "abc", fails the int parse, then fails the date parse.
        let err = parse_date_at("abcd", at(2026, 1, 1)).unwrap_err();
        assert!(err.to_string().contains("expected YYYY-MM-DD"));
    }

    /// An out-of-range relative value must be a clean error, never a panic
    /// (Duration::days / DateTime arithmetic panic out of range) or a silent
    /// wrap (the `n * 365` multiply in the release profile).
    #[test]
    fn an_absurd_relative_date_errors_rather_than_panicking() {
        let now = at(2026, 1, 1);
        assert!(
            parse_date_at("200000000000d", now).is_err(),
            "days out of range"
        );
        assert!(
            parse_date_at("300000y", now).is_err(),
            "year underflows the calendar"
        );
        assert!(
            parse_date_at("90000000000000000y", now).is_err(),
            "n * 365 overflows i64"
        );
    }

    #[test]
    fn a_garbage_date_is_a_named_error() {
        let err = parse_date_at("2023/06/15", at(2026, 1, 1)).unwrap_err();
        assert!(err.to_string().contains("2023/06/15"));
    }

    // -- bot specs -----------------------------------------------------------

    #[test]
    fn a_full_bot_spec_parses() {
        let s = parse_bot_spec("btc=strategies/btc_sma.rhai:0.4").unwrap();
        assert_eq!(
            s,
            BotSpec {
                name: "btc".into(),
                path: "strategies/btc_sma.rhai".into(),
                sleeve: dec!(0.4),
            }
        );
    }

    #[test]
    fn a_missing_sleeve_defaults_to_one_tenth() {
        let s = parse_bot_spec("btc=btc.rhai").unwrap();
        assert_eq!(s.path, "btc.rhai");
        assert_eq!(s.sleeve, dec!(0.1));
    }

    /// A sleeve that is PRESENT but unparseable is a typo that would otherwise
    /// silently deploy the wrong capital (`:0.5x` → 10% not 50%), so it is a named
    /// error — while an OMITTED sleeve still defaults to 0.1 (test above).
    #[test]
    fn a_present_but_unparseable_sleeve_is_a_named_error() {
        for spec in ["btc=btc.rhai:huge", "btc=btc.rhai:0.5x", "btc=btc.rhai:"] {
            let err = parse_bot_spec(spec).unwrap_err();
            assert!(
                err.to_string().contains("sleeve"),
                "names the sleeve: {err}"
            );
        }
    }

    #[test]
    fn a_spec_without_a_name_is_rejected() {
        let err = parse_bot_spec("btc.rhai:0.4").unwrap_err();
        assert!(err.to_string().contains("expected name=script.rhai:sleeve"));
    }

    // -- formatting ----------------------------------------------------------

    #[test]
    fn ratios_render_as_percent_and_delta_as_points() {
        assert_eq!(fmt_metric("total_return", -0.0814), "-8.14%");
        assert_eq!(fmt_delta("total_return", -0.02), "-2.00pp");
    }

    #[test]
    fn cash_renders_as_dollars_counts_as_integers() {
        assert_eq!(fmt_metric("fees", 345.38), "$345.38");
        assert_eq!(fmt_metric("trades", 6.0), "6");
        assert_eq!(fmt_delta("trades", 3.0), "+3");
    }

    #[test]
    fn an_unknown_metric_falls_back_to_two_places() {
        assert_eq!(fmt_metric("sharpe", -4.87), "-4.87");
        assert_eq!(fmt_delta("sharpe", 1.5), "+1.50");
    }

    #[test]
    fn signed_money_puts_the_sign_before_the_symbol() {
        assert_eq!(fmt_signed_money(42.0), "+$42.00");
        assert_eq!(fmt_signed_money(-3.1), "-$3.10");
    }

    #[test]
    fn signed_money_that_rounds_to_zero_is_positive_not_negative() {
        // The sign comes from the rounded cents, so a tiny negative that rounds
        // to zero reads +$0.00, not a misleading -$0.00.
        assert_eq!(fmt_signed_money(-0.004), "+$0.00");
        assert_eq!(fmt_signed_money(0.0), "+$0.00");
        assert_eq!(
            fmt_signed_money(-0.006),
            "-$0.01",
            "a real cent still shows -"
        );
    }

    // -- backtest presentation -----------------------------------------------

    #[test]
    fn the_metrics_block_renders_the_grid_and_the_cost_line() {
        let m = Metrics {
            total_return: -0.0814,
            sharpe: -4.87,
            max_drawdown: 0.0814,
            trades: 6,
            ending_equity: 9186.0,
            win_rate: 0.0,
            fees: 345.38,
            time_in_market: 0.06,
            gross_pnl: 100.0,
            cost_ratio: 0.74,
            ..Metrics::default()
        };
        let out = render_metrics_block(&m);
        assert!(out.contains("-8.14%") && out.contains("return"), "{out}");
        assert!(out.contains("Sharpe") && out.contains("-4.87"), "{out}");
        assert!(out.contains("74% of gross"), "{out}");
    }

    #[test]
    fn a_zero_gross_pnl_omits_the_cost_line() {
        let m = Metrics {
            gross_pnl: 0.0,
            ..Metrics::default()
        };
        assert!(!render_metrics_block(&m).contains("costs"));
    }

    #[test]
    fn a_thin_edge_surfaces_a_cost_warning_in_the_block() {
        // gross P&L smaller than fees -> cost_ratio > 1 -> Metrics::warnings() flags it.
        let m = Metrics {
            bars: 500,
            trades: 40,
            gross_pnl: 100.0,
            fees: 200.0,
            cost_ratio: 2.0,
            ..Metrics::default()
        };
        assert!(render_metrics_block(&m).contains("⚠"));
    }

    #[test]
    fn a_run_id_is_deterministic_and_de_hyphenated() {
        let now = at(2026, 7, 20);
        assert_eq!(backtest_run_id("BTC-USD", now), "bt_btcusd_20260720T000000");
    }

    // -- verify-parity -------------------------------------------------------

    #[test]
    fn parse_ticks_skips_malformed_rows() {
        let sym = Symbol::new("BTC-USD").unwrap();
        let rows = vec![
            serde_json::json!({"ts": "2026-06-19T00:00:00Z", "price": "60000", "size": "0.1"}),
            serde_json::json!({"ts": "not-a-time", "price": "60000", "size": "0.1"}),
            serde_json::json!({"price": "60000"}), // missing ts and size
        ];
        let ticks = parse_ticks(&rows, &sym);
        assert_eq!(ticks.len(), 1, "only the well-formed row parses");
        assert_eq!(ticks[0].price.0, dec!(60000));
    }

    #[test]
    fn a_deterministic_replay_agrees_with_itself() {
        use chrono::Duration as ChronoDuration;
        let sym = Symbol::new("BTC-USD").unwrap();
        let t0 = at(2026, 6, 19);
        // A handful of ticks spanning three minutes -> a few 1m bars.
        let ticks: Vec<Tick> = (0..180)
            .step_by(20)
            .map(|s| Tick {
                ts: t0 + ChronoDuration::seconds(s),
                symbol: sym.clone(),
                price: Price(Decimal::from(60_000 + s)),
                size: Quantity(dec!(0.1)),
            })
            .collect();

        let source = r#"
            fn config() { #{ instrument: "BTC-USD", timeframe: "1m" } }
            fn on_bar(ctx) { if ctx.close > 60050.0 { 1.0 } else { 0.0 } }
        "#;

        let check = run_parity_check(&ticks, source, "1m".parse().unwrap()).unwrap();
        assert!(check.report.is_identical(), "same input, same decisions");
        assert!(check.bars >= 1);
        assert_eq!(check.ticks, ticks.len());
    }

    #[test]
    fn a_parity_check_with_no_ticks_is_an_error() {
        let err = run_parity_check(&[], "fn on_bar(ctx){0.0}", "1m".parse().unwrap()).unwrap_err();
        assert!(err.to_string().contains("no ticks"));
    }
}
