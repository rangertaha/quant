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
