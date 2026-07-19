//! The host API a bot script sees, and nothing else.

use std::collections::BTreeMap;

use rhai::{Dynamic, Engine, Map, Scope, AST};
use rust_decimal::prelude::ToPrimitive;

use crate::core::{Bar, Error, Result};
use crate::data::indicators::{Ema, Indicator, Sma};
use crate::strategy::Strategy;

/// One indicator a script declared, e.g. `sma(20)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndicatorSpec {
    pub kind: String,
    pub period: usize,
}

impl IndicatorSpec {
    /// Build the incremental implementation.
    ///
    /// The SAME constructor the DataFusion window function uses — one
    /// implementation, two access paths. See `data::udwf`.
    pub fn build(&self) -> Result<Box<dyn Indicator>> {
        match self.kind.as_str() {
            "sma" => Ok(Box::new(Sma::new(self.period))),
            "ema" => Ok(Box::new(Ema::new(self.period))),
            other => Err(Error::Other(anyhow::anyhow!(
                "unknown indicator '{other}' (have: sma, ema)"
            ))),
        }
    }
}

/// What `config()` declared.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BotConfig {
    pub instrument: String,
    pub timeframe: String,
    /// Ordered so behaviour is deterministic regardless of script layout.
    pub indicators: BTreeMap<String, IndicatorSpec>,
}

/// A compiled bot.
pub struct RhaiBot {
    name: String,
    engine: Engine,
    ast: AST,
    config: BotConfig,
    indicators: BTreeMap<String, Box<dyn Indicator>>,
    last_target: Option<f64>,
}

impl RhaiBot {
    /// Compile and validate a script.
    ///
    /// Everything that can be checked without market data is checked here —
    /// syntax, required handlers, indicator names. `quant validate` is exactly
    /// this call, so a bad bot fails at submission rather than at the first bar.
    pub fn compile(name: impl Into<String>, source: &str) -> Result<Self> {
        let mut engine = Engine::new();

        // Sandbox. Rhai is default-deny for I/O; these bound *our own* bugs —
        // a runaway loop must not stall the event loop while positions are open.
        engine.set_max_operations(500_000);
        engine.set_max_expr_depths(64, 64);
        engine.set_max_string_size(8 * 1024);
        engine.set_max_array_size(4096);
        engine.set_max_map_size(1024);

        // Indicator constructors, usable only inside config().
        for kind in ["sma", "ema"] {
            engine.register_fn(kind, move |period: i64| -> Map {
                let mut m = Map::new();
                m.insert("kind".into(), kind.into());
                m.insert("period".into(), Dynamic::from_int(period));
                m
            });
        }

        let ast = engine
            .compile(source)
            .map_err(|e| Error::Other(anyhow::anyhow!("VALIDATION.SCRIPT_COMPILE_ERROR: {e}")))?;

        let config = Self::read_config(&engine, &ast)?;
        let mut indicators = BTreeMap::new();
        for (key, spec) in &config.indicators {
            indicators.insert(key.clone(), spec.build()?);
        }

        // A script without on_bar can never trade; fail now, not at bar one.
        if !ast.iter_functions().any(|f| f.name == "on_bar") {
            return Err(Error::Other(anyhow::anyhow!(
                "VALIDATION.MISSING_HANDLER: script defines no on_bar(ctx)"
            )));
        }

        Ok(RhaiBot {
            name: name.into(),
            engine,
            ast,
            config,
            indicators,
            last_target: None,
        })
    }

    fn read_config(engine: &Engine, ast: &AST) -> Result<BotConfig> {
        if !ast.iter_functions().any(|f| f.name == "config") {
            return Err(Error::Other(anyhow::anyhow!(
                "VALIDATION.MISSING_HANDLER: script defines no config()"
            )));
        }

        let mut scope = Scope::new();
        let map: Map = engine
            .call_fn(&mut scope, ast, "config", ())
            .map_err(|e| Error::Other(anyhow::anyhow!("VALIDATION.BAD_CONFIG: {e}")))?;

        let get_str = |k: &str| -> String {
            map.get(k)
                .and_then(|v| v.clone().into_string().ok())
                .unwrap_or_default()
        };

        let mut indicators = BTreeMap::new();
        if let Some(decl) = map
            .get("indicators")
            .and_then(|v| v.clone().try_cast::<Map>())
        {
            for (key, value) in decl {
                let spec: Map = value.try_cast().ok_or_else(|| {
                    Error::Other(anyhow::anyhow!(
                        "VALIDATION.BAD_CONFIG: indicator '{key}' is not a declaration like sma(20)"
                    ))
                })?;
                let kind = spec
                    .get("kind")
                    .and_then(|v| v.clone().into_string().ok())
                    .unwrap_or_default();
                let period = spec
                    .get("period")
                    .and_then(|v| v.as_int().ok())
                    .unwrap_or(0)
                    .max(1) as usize;
                indicators.insert(key.to_string(), IndicatorSpec { kind, period });
            }
        }

        Ok(BotConfig {
            instrument: get_str("instrument"),
            timeframe: get_str("timeframe"),
            indicators,
        })
    }

    pub fn config(&self) -> &BotConfig {
        &self.config
    }
}

impl Strategy for RhaiBot {
    fn name(&self) -> &str {
        &self.name
    }

    fn on_bar(&mut self, bar: &Bar) -> Option<f64> {
        let close = bar.close.0.to_f64()?;

        // EVERY indicator sees EVERY bar. Short-circuiting here — returning
        // as soon as one is unconverged — would mean later indicators never
        // receive that bar, permanently desyncing them from the stream. They
        // would then compute plausible, wrong values forever.
        let mut values = Vec::with_capacity(self.indicators.len());
        for (key, ind) in self.indicators.iter_mut() {
            values.push((key.clone(), ind.update(close)));
        }

        // Only decide once all of them are converged; acting on a half-warmed
        // indicator is acting on seed bias.
        let mut ctx = Map::new();
        for (key, value) in values {
            ctx.insert(key.as_str().into(), Dynamic::from_float(value?));
        }
        ctx.insert("close".into(), Dynamic::from_float(close));

        let mut scope = Scope::new();
        let result: Dynamic = self
            .engine
            .call_fn(&mut scope, &self.ast, "on_bar", (ctx,))
            .map_err(|e| {
                tracing::warn!(bot = %self.name, "SCRIPT.RUNTIME_ERROR: {e}");
            })
            .ok()?;

        // A script returning nothing means "no change".
        let target = result.as_float().ok()?;

        // NaN before any range check: every IEEE-754 comparison with NaN is
        // false, so a range test alone would pass it straight through.
        if !target.is_finite() {
            tracing::warn!(bot = %self.name, "SCRIPT.BAD_TARGET: non-finite target");
            return None;
        }
        let target = target.clamp(-1.0, 1.0);

        if self.last_target == Some(target) {
            return None;
        }
        self.last_target = Some(target);
        Some(target)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{Price, Quantity, Symbol, Timeframe, Venue};
    use chrono::{TimeZone, Utc};
    use rust_decimal::Decimal;

    pub(super) const SMA_CROSS: &str = r#"
        fn config() {
            #{ instrument: "BTC-USD", timeframe: "1h",
               indicators: #{ fast: sma(2), slow: sma(4) } }
        }
        fn on_bar(ctx) {
            if ctx.fast > ctx.slow { 1.0 } else { 0.0 }
        }
    "#;

    pub(super) fn bar(close: f64, i: i64) -> Bar {
        let p = Price(Decimal::try_from(close).unwrap());
        Bar::new(
            Venue::Coinbase,
            Symbol::new("BTC-USD").unwrap(),
            Timeframe::H1,
            Utc.timestamp_opt(1_704_117_600 + i * 3600, 0).unwrap(),
            p,
            p,
            p,
            p,
            Quantity(Decimal::ONE),
        )
    }

    #[test]
    fn config_is_read_from_the_script() {
        let bot = RhaiBot::compile("t", SMA_CROSS).unwrap();
        assert_eq!(bot.config().instrument, "BTC-USD");
        assert_eq!(bot.config().timeframe, "1h");
        assert_eq!(bot.config().indicators.len(), 2);
        assert_eq!(bot.config().indicators["fast"].period, 2);
        assert_eq!(bot.config().indicators["slow"].kind, "sma");
    }

    #[test]
    fn a_syntax_error_fails_at_compile_not_at_the_first_bar() {
        let err = RhaiBot::compile("t", "fn config( { }")
            .err()
            .expect("should fail");
        assert!(err.to_string().contains("SCRIPT_COMPILE_ERROR"));
    }

    #[test]
    fn a_missing_handler_is_rejected() {
        let src = r#"fn config() { #{ instrument: "BTC-USD" } }"#;
        let err = RhaiBot::compile("t", src).err().expect("should fail");
        assert!(err.to_string().contains("MISSING_HANDLER"));
    }

    #[test]
    fn an_unknown_indicator_is_rejected_at_compile() {
        let src = r#"
            fn config() { #{ indicators: #{ x: sma(2) } } }
            fn on_bar(ctx) { 0.0 }
        "#;
        assert!(RhaiBot::compile("t", src).is_ok());

        let bad = r#"
            fn config() { #{ indicators: #{ x: #{ kind: "nope", period: 2 } } } }
            fn on_bar(ctx) { 0.0 }
        "#;
        assert!(RhaiBot::compile("t", bad).is_err());
    }

    #[test]
    fn emits_nothing_until_every_indicator_converges() {
        let mut bot = RhaiBot::compile("t", SMA_CROSS).unwrap();
        for i in 0..3 {
            assert_eq!(bot.on_bar(&bar(100.0, i)), None);
        }
        assert!(bot.on_bar(&bar(100.0, 3)).is_some());
    }

    #[test]
    fn only_emits_on_a_change() {
        let mut bot = RhaiBot::compile("t", SMA_CROSS).unwrap();
        let mut n = 0;
        for i in 0..40 {
            if bot.on_bar(&bar(100.0, i)).is_some() {
                n += 1;
            }
        }
        assert_eq!(n, 1);
    }

    /// A script cannot escape the sandbox into an infinite loop.
    #[test]
    fn a_runaway_loop_is_stopped_not_hung() {
        let src = r#"
            fn config() { #{ indicators: #{ a: sma(1) } } }
            fn on_bar(ctx) { loop { } }
        "#;
        let mut bot = RhaiBot::compile("t", src).unwrap();
        // Returns None (error logged) rather than hanging the process.
        assert_eq!(bot.on_bar(&bar(100.0, 0)), None);
    }

    #[test]
    fn a_non_finite_target_is_rejected() {
        let src = r#"
            fn config() { #{ indicators: #{ a: sma(1) } } }
            fn on_bar(ctx) { 0.0 / 0.0 }
        "#;
        let mut bot = RhaiBot::compile("t", src).unwrap();
        assert_eq!(bot.on_bar(&bar(100.0, 0)), None);
    }

    #[test]
    fn targets_are_clamped_to_the_valid_range() {
        let src = r#"
            fn config() { #{ indicators: #{ a: sma(1) } } }
            fn on_bar(ctx) { 42.0 }
        "#;
        let mut bot = RhaiBot::compile("t", src).unwrap();
        assert_eq!(bot.on_bar(&bar(100.0, 0)), Some(1.0));
    }

    /// A script has no binding through which to reach the outside world.
    #[test]
    fn scripts_cannot_reach_the_filesystem() {
        let src = r#"
            fn config() { #{ indicators: #{ a: sma(1) } } }
            fn on_bar(ctx) { open_file("/etc/passwd"); 0.0 }
        "#;
        let mut bot = RhaiBot::compile("t", src).unwrap();
        assert_eq!(bot.on_bar(&bar(100.0, 0)), None, "no such function exists");
    }
}

#[cfg(test)]
mod regression {
    use super::tests::{bar, SMA_CROSS};
    use super::*;
    use crate::strategy::Strategy;

    /// Every indicator must receive every bar, even while others are still
    /// warming.
    ///
    /// The bug: `ind.update(close)?` inside the update loop returned early, so
    /// indicators after the first unconverged one silently missed that bar and
    /// desynced from the stream forever. Here `slow` missed bar 0 and converged
    /// one bar late — in a real strategy it would have computed plausible,
    /// wrong values indefinitely.
    #[test]
    fn indicators_never_miss_a_bar_while_others_are_warming() {
        let mut bot = RhaiBot::compile("t", SMA_CROSS).unwrap();

        // fast=sma(2), slow=sma(4): the 4th bar (index 3) completes both.
        for i in 0..3 {
            assert_eq!(bot.on_bar(&bar(100.0, i)), None, "still warming at bar {i}");
        }
        assert!(
            bot.on_bar(&bar(100.0, 3)).is_some(),
            "slow must have seen bars 0..3, not 1..3"
        );
    }
}
