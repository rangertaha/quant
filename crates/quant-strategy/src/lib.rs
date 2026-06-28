//! # quant-strategy
//!
//! Concrete [`Strategy`] implementations plus a [`StrategyRegistry`] so the CLI
//! can spin up a strategy by name. The [`Strategy`] trait itself lives in
//! `quant-core` — strategies are venue-agnostic and emit [`Signal`]s only.
//!
//! ## Extensibility
//! Add a strategy by implementing [`Strategy`] and registering a constructor.
//! Nothing else in the system needs to know it exists.
//!
//! ## What this crate teaches (Rust)
//! - Implementing a trait from another crate for your own type.
//! - Stateful iteration with `VecDeque` as a fixed-size rolling window.
//! - A registry of constructors mirroring the one in `quant-llm`.

use std::collections::{HashMap, VecDeque};

use quant_core::{Ctx, MarketEvent, Side, Signal, Strategy};
use quant_ta::Indicator;
use rust_decimal::prelude::ToPrimitive;

/// Constructor signature for registered strategies.
pub type Constructor = fn() -> Box<dyn Strategy>;

/// Maps a strategy name to a constructor.
#[derive(Default)]
pub struct StrategyRegistry {
    builders: HashMap<String, Constructor>,
}

impl StrategyRegistry {
    pub fn new() -> Self {
        StrategyRegistry::default()
    }

    /// Registry pre-populated with built-in strategies.
    pub fn with_builtins() -> Self {
        let mut registry = StrategyRegistry::new();
        registry.register("sma-cross", || Box::new(SmaCross::new(10, 30)));
        registry.register("rsi-reversion", || {
            Box::new(RsiReversion::new(14, 30.0, 70.0))
        });
        // `combo` *mixes* two strategies and trades only when they agree (majority vote).
        registry.register("combo", || {
            Box::new(Composite::new(
                "combo",
                vec![
                    Box::new(SmaCross::new(10, 30)),
                    Box::new(RsiReversion::new(14, 30.0, 70.0)),
                ],
            ))
        });
        registry
    }

    pub fn register(&mut self, name: &str, constructor: Constructor) {
        self.builders.insert(name.to_string(), constructor);
    }

    pub fn build(&self, name: &str) -> Option<Box<dyn Strategy>> {
        self.builders.get(name).map(|constructor| constructor())
    }

    pub fn available(&self) -> Vec<&str> {
        self.builders.keys().map(String::as_str).collect()
    }
}

/// Classic moving-average crossover: go long when the short SMA crosses above
/// the long SMA, go short when it crosses below. A compact reference strategy.
pub struct SmaCross {
    short: usize,
    long: usize,
    /// Rolling window of the most recent `long` closing prices.
    closes: VecDeque<f64>,
    /// The side we last signaled, so we only emit on an actual crossover.
    last_side: Option<Side>,
}

impl SmaCross {
    pub fn new(short: usize, long: usize) -> Self {
        assert!(short < long, "short window must be smaller than long");
        SmaCross {
            short,
            long,
            closes: VecDeque::with_capacity(long),
            last_side: None,
        }
    }

    /// Simple moving average of the last `n` closes, or `None` until we have `n`.
    fn sma(&self, n: usize) -> Option<f64> {
        if self.closes.len() < n {
            return None;
        }
        let sum: f64 = self.closes.iter().rev().take(n).sum();
        Some(sum / n as f64)
    }
}

impl Strategy for SmaCross {
    fn name(&self) -> &str {
        "sma-cross"
    }

    fn on_event(&mut self, _ctx: &mut Ctx, event: &MarketEvent) -> Vec<Signal> {
        // This strategy only cares about candles; ignore other events.
        let candle = match event {
            MarketEvent::Candle(c) => c,
            _ => return Vec::new(),
        };

        self.closes.push_back(candle.close.to_f64().unwrap_or(0.0));
        while self.closes.len() > self.long {
            self.closes.pop_front();
        }

        let (Some(short_avg), Some(long_avg)) = (self.sma(self.short), self.sma(self.long)) else {
            return Vec::new();
        };

        let side = if short_avg > long_avg {
            Side::Buy
        } else {
            Side::Sell
        };

        // Emit only when the side changes (an actual crossover).
        if self.last_side == Some(side) {
            return Vec::new();
        }
        self.last_side = Some(side);

        vec![Signal {
            symbol: candle.symbol.clone(),
            side,
            strength: 1.0,
            ts: candle.ts,
        }]
    }
}

/// Mean-reversion on RSI: go long when oversold, short/flat when overbought.
/// Built on `quant-ta`'s incremental RSI — a strategy reusing an indicator.
pub struct RsiReversion {
    rsi: quant_ta::Rsi,
    oversold: f64,
    overbought: f64,
    last_side: Option<Side>,
}

impl RsiReversion {
    pub fn new(period: usize, oversold: f64, overbought: f64) -> Self {
        RsiReversion {
            rsi: quant_ta::Rsi::new(period).expect("rsi period > 0"),
            oversold,
            overbought,
            last_side: None,
        }
    }
}

impl Strategy for RsiReversion {
    fn name(&self) -> &str {
        "rsi-reversion"
    }

    fn on_event(&mut self, _ctx: &mut Ctx, event: &MarketEvent) -> Vec<Signal> {
        let candle = match event {
            MarketEvent::Candle(c) => c,
            _ => return Vec::new(),
        };
        let Some(rsi) = self.rsi.next(candle.close.to_f64().unwrap_or(0.0)) else {
            return Vec::new();
        };
        let side = if rsi <= self.oversold {
            Side::Buy
        } else if rsi >= self.overbought {
            Side::Sell
        } else {
            return Vec::new();
        };
        if self.last_side == Some(side) {
            return Vec::new();
        }
        self.last_side = Some(side);
        vec![Signal {
            symbol: candle.symbol.clone(),
            side,
            strength: 1.0,
            ts: candle.ts,
        }]
    }
}

/// **Mix** strategies: forward each event to every child, then trade only when a
/// majority agree on a side. This is how you blend strategies into an ensemble —
/// `combo` in the registry is `sma-cross` + `rsi-reversion`.
pub struct Composite {
    name: String,
    children: Vec<Box<dyn Strategy>>,
    /// The latest side each child has signaled.
    votes: Vec<Option<Side>>,
    last_side: Option<Side>,
}

impl Composite {
    pub fn new(name: impl Into<String>, children: Vec<Box<dyn Strategy>>) -> Self {
        let votes = vec![None; children.len()];
        Composite {
            name: name.into(),
            children,
            votes,
            last_side: None,
        }
    }
}

impl Strategy for Composite {
    fn name(&self) -> &str {
        &self.name
    }

    fn on_event(&mut self, ctx: &mut Ctx, event: &MarketEvent) -> Vec<Signal> {
        // Update each child's latest vote.
        for (i, child) in self.children.iter_mut().enumerate() {
            if let Some(last) = child.on_event(ctx, event).last() {
                self.votes[i] = Some(last.side);
            }
        }

        let buys = self.votes.iter().filter(|v| **v == Some(Side::Buy)).count();
        let sells = self
            .votes
            .iter()
            .filter(|v| **v == Some(Side::Sell))
            .count();
        let side = match buys.cmp(&sells) {
            std::cmp::Ordering::Greater => Side::Buy,
            std::cmp::Ordering::Less => Side::Sell,
            std::cmp::Ordering::Equal => return Vec::new(), // tie / undecided
        };
        if self.last_side == Some(side) {
            return Vec::new();
        }
        self.last_side = Some(side);

        let candle = match event {
            MarketEvent::Candle(c) => c,
            _ => return Vec::new(),
        };
        let agree = buys.max(sells) as f64 / self.children.len().max(1) as f64;
        vec![Signal {
            symbol: candle.symbol.clone(),
            side,
            strength: agree, // fraction of children that agree
            ts: candle.ts,
        }]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{DateTime, Utc};
    use quant_core::{Candle, Portfolio, Symbol, Timeframe, Venue};
    use rust_decimal::Decimal;

    // A child strategy that always votes the same side (for testing the mix).
    struct Always(Side);
    impl Strategy for Always {
        fn name(&self) -> &str {
            "always"
        }
        fn on_event(&mut self, _ctx: &mut Ctx, event: &MarketEvent) -> Vec<Signal> {
            match event {
                MarketEvent::Candle(c) => vec![Signal {
                    symbol: c.symbol.clone(),
                    side: self.0,
                    strength: 1.0,
                    ts: c.ts,
                }],
                _ => Vec::new(),
            }
        }
    }

    fn candle() -> MarketEvent {
        MarketEvent::Candle(Candle {
            venue: Venue::Coinbase,
            symbol: Symbol::new("BTC-USD"),
            timeframe: Timeframe::M1,
            ts: DateTime::<Utc>::from_timestamp(1_700_000_000, 0).unwrap(),
            open: Decimal::from(100),
            high: Decimal::from(100),
            low: Decimal::from(100),
            close: Decimal::from(100),
            volume: Decimal::ONE,
        })
    }

    fn ctx() -> Ctx {
        Ctx {
            portfolio: Portfolio::new(Decimal::ZERO),
        }
    }

    #[test]
    fn registry_has_three_builtins() {
        let reg = StrategyRegistry::with_builtins();
        for name in ["sma-cross", "rsi-reversion", "combo"] {
            assert!(reg.build(name).is_some(), "missing strategy '{name}'");
        }
    }

    #[test]
    fn composite_trades_on_agreement() {
        // Both children vote Buy -> the mix emits Buy.
        let mut both_buy = Composite::new(
            "t",
            vec![Box::new(Always(Side::Buy)), Box::new(Always(Side::Buy))],
        );
        let out = both_buy.on_event(&mut ctx(), &candle());
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].side, Side::Buy);
        assert_eq!(out[0].strength, 1.0); // 2/2 agree
    }

    #[test]
    fn composite_stays_flat_on_disagreement() {
        // A tie -> no signal.
        let mut split = Composite::new(
            "t",
            vec![Box::new(Always(Side::Buy)), Box::new(Always(Side::Sell))],
        );
        assert!(split.on_event(&mut ctx(), &candle()).is_empty());
    }
}
