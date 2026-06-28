//! # quant-script
//!
//! Embedded **Lua** scripting. Users can define trading logic in Lua and have it
//! run behind the same Rust traits as native code — no recompile needed. This is
//! the most dynamic extension point in the system.
//!
//! The reference adapter here is [`LuaStrategy`], which implements the core
//! [`Strategy`] trait by delegating to a Lua function. The same pattern extends
//! to Lua-defined DAG handlers, stream operators, and indicators.
//!
//! Lua is **vendored** (built from source) and embedded in-process, so the
//! single-binary, offline property holds.
//!
//! ## What this crate teaches (Rust)
//! - Embedding a scripting runtime (`mlua`) and calling Lua functions from Rust.
//! - Implementing a Rust trait whose behavior is supplied at runtime by a script.

use mlua::Lua;
use quant_core::{Ctx, MarketEvent, Side, Signal, Strategy};
use rust_decimal::prelude::ToPrimitive;

/// A [`Strategy`] whose decision logic lives in a Lua script.
///
/// The script must define a global function `on_close(close) -> number`:
/// a positive return is a long signal, negative is short, zero is no-op.
/// (A fuller version would pass the whole candle/context as a Lua table.)
pub struct LuaStrategy {
    name: String,
    lua: Lua,
    last_side: Option<Side>,
}

impl LuaStrategy {
    /// Compile a strategy from Lua source. The source is executed once to define
    /// its `on_close` function.
    pub fn new(name: impl Into<String>, script: &str) -> anyhow::Result<Self> {
        let lua = Lua::new();
        lua.load(script).exec()?;
        // Fail early if the contract isn't met.
        let _: mlua::Function = lua
            .globals()
            .get("on_close")
            .map_err(|_| anyhow::anyhow!("Lua script must define `function on_close(close)`"))?;
        Ok(LuaStrategy {
            name: name.into(),
            lua,
            last_side: None,
        })
    }
}

impl Strategy for LuaStrategy {
    fn name(&self) -> &str {
        &self.name
    }

    fn on_event(&mut self, _ctx: &mut Ctx, event: &MarketEvent) -> Vec<Signal> {
        let candle = match event {
            MarketEvent::Candle(c) => c,
            _ => return Vec::new(),
        };
        let close = candle.close.to_f64().unwrap_or(0.0);

        let func: mlua::Function = match self.lua.globals().get("on_close") {
            Ok(f) => f,
            Err(e) => {
                tracing::error!(error = %e, "Lua on_close missing");
                return Vec::new();
            }
        };
        let value: f64 = match func.call(close) {
            Ok(v) => v,
            Err(e) => {
                tracing::error!(error = %e, "Lua on_close failed");
                return Vec::new();
            }
        };

        let side = if value > 0.0 {
            Side::Buy
        } else if value < 0.0 {
            Side::Sell
        } else {
            return Vec::new();
        };

        // Emit only on a change of side.
        if self.last_side == Some(side) {
            return Vec::new();
        }
        self.last_side = Some(side);

        vec![Signal {
            symbol: candle.symbol.clone(),
            side,
            strength: value.abs().min(1.0),
            ts: candle.ts,
        }]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use quant_core::{Candle, Portfolio, Symbol, Timeframe, Venue};
    use rust_decimal::Decimal;

    fn candle(close: i64) -> MarketEvent {
        MarketEvent::Candle(Candle {
            venue: Venue::Coinbase,
            symbol: Symbol::new("BTC-USD"),
            timeframe: Timeframe::M1,
            ts: Utc::now(),
            open: Decimal::ZERO,
            high: Decimal::ZERO,
            low: Decimal::ZERO,
            close: Decimal::new(close, 0),
            volume: Decimal::ZERO,
        })
    }

    #[test]
    fn lua_strategy_emits_signal() {
        let script = r#"
            function on_close(close)
                if close > 100 then return 1 else return -1 end
            end
        "#;
        let mut strat = LuaStrategy::new("lua-threshold", script).unwrap();
        let mut ctx = Ctx {
            portfolio: Portfolio::new(Decimal::ZERO),
        };

        // First close below threshold -> Sell signal.
        let sells = strat.on_event(&mut ctx, &candle(50));
        assert_eq!(sells.len(), 1);
        assert_eq!(sells[0].side, Side::Sell);

        // Cross above threshold -> Buy signal.
        let buys = strat.on_event(&mut ctx, &candle(150));
        assert_eq!(buys.len(), 1);
        assert_eq!(buys[0].side, Side::Buy);
    }

    #[test]
    fn rejects_script_without_contract() {
        assert!(LuaStrategy::new("bad", "x = 1").is_err());
    }
}
