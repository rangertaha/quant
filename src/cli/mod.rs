//! Pure helpers for the `quant` binary: argument parsing and value formatting.
//!
//! These live in the library, not in `main.rs`, for one reason: they are the
//! parts of the CLI that have *logic* — a relative date to resolve, a bot spec
//! to split, a metric to format by kind — and logic must be testable without
//! spawning a process. `main.rs` keeps only the I/O: read the file, print the
//! string, drive the loop. Everything here is deterministic and unit-tested.

use chrono::{DateTime, Duration, NaiveDate, TimeZone, Utc};
use rust_decimal::Decimal;

use crate::core::{Error, Result};

// -- dates -------------------------------------------------------------------

/// Resolve a `--from`/`--to` argument against a given `now`.
///
/// Accepts an absolute `YYYY-MM-DD`, or a relative shorthand: `30d` (days ago)
/// or `2y` (years ago, at 365 days). `now` is a parameter, not `Utc::now()`, so
/// the relative arithmetic is deterministic and testable — the binary passes
/// the real clock, a test passes a fixed instant.
pub fn parse_date_at(s: &str, now: DateTime<Utc>) -> Result<DateTime<Utc>> {
    if let Some(rest) = s.strip_suffix('y') {
        if let Ok(n) = rest.parse::<i64>() {
            return Ok(now - Duration::days(n * 365));
        }
    }
    if let Some(rest) = s.strip_suffix('d') {
        if let Ok(n) = rest.parse::<i64>() {
            return Ok(now - Duration::days(n));
        }
    }
    let date = NaiveDate::parse_from_str(s, "%Y-%m-%d")
        .map_err(|_| Error::Other(anyhow::anyhow!("expected YYYY-MM-DD, 30d or 2y — got {s}")))?;
    Ok(Utc.from_utc_datetime(&date.and_hms_opt(0, 0, 0).expect("midnight is valid")))
}

/// The same, resolved against the current wall clock. The one place `Utc::now()`
/// enters date parsing, so everything below it stays pure.
pub fn parse_date(s: &str) -> Result<DateTime<Utc>> {
    parse_date_at(s, Utc::now())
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
/// to `0.1`; an unparseable sleeve also falls back to `0.1` rather than failing,
/// matching the binary's forgiving behaviour. The path is not touched here —
/// reading and compiling it is I/O the caller owns.
pub fn parse_bot_spec(spec: &str) -> Result<BotSpec> {
    let (name, rest) = spec.split_once('=').ok_or_else(|| {
        Error::Other(anyhow::anyhow!(
            "expected name=script.rhai:sleeve, got {spec}"
        ))
    })?;
    let (path, sleeve) = rest.rsplit_once(':').unwrap_or((rest, "0.1"));
    let sleeve: Decimal = sleeve
        .parse()
        .unwrap_or_else(|_| Decimal::try_from(0.1).expect("0.1 is representable"));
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
pub fn fmt_signed_money(v: f64) -> String {
    let sign = if v < 0.0 { "-" } else { "+" };
    format!("{sign}${:.2}", v.abs())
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

    #[test]
    fn an_unparseable_sleeve_falls_back_rather_than_failing() {
        let s = parse_bot_spec("btc=btc.rhai:huge").unwrap();
        assert_eq!(s.sleeve, dec!(0.1));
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
}
