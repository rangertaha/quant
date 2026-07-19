//! Runs many bots against one feed, with shared portfolio-level risk.
//!
//! Bots share a process for two reasons, and the second is the serious one:
//! one websocket subscription costs the same as N, and **risk must be
//! portfolio-level**. Three bots each inside their own sleeve can collectively
//! concentrate the whole account in one instrument — per-bot limits do not
//! compose.

use std::collections::BTreeMap;

use rust_decimal::Decimal;

use crate::core::{Bar, Price, Result, Symbol, Venue};
use crate::engine::risk::{Gate, ProvisionalState, Verdict};
use crate::engine::{Allocator, Order, Sizer, SizerConfig};
use crate::strategy::Strategy;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BotState {
    Running,
    Paused,
    Flattening,
    Stopped,
    Failed,
}

pub struct BotHandle {
    pub name: String,
    /// Which venue this bot's instrument trades on. Set from deploy config —
    /// a script never chooses its own broker.
    pub venue: Venue,
    pub instrument: Symbol,
    pub state: BotState,
    /// This bot's notional position — its shadow book, tracked separately from
    /// the venue position because netting means they need not agree.
    pub position: Decimal,
    pub last_target: Option<f64>,
    strategy: Box<dyn Strategy>,
}

impl BotHandle {
    pub fn new(name: impl Into<String>, instrument: Symbol, strategy: Box<dyn Strategy>) -> Self {
        Self::on_venue(name, Venue::Coinbase, instrument, strategy)
    }

    pub fn on_venue(
        name: impl Into<String>,
        venue: Venue,
        instrument: Symbol,
        strategy: Box<dyn Strategy>,
    ) -> Self {
        BotHandle {
            name: name.into(),
            venue,
            instrument,
            state: BotState::Running,
            position: Decimal::ZERO,
            last_target: None,
            strategy,
        }
    }
}

/// What a tick of the supervisor produced.
#[derive(Debug, Default)]
pub struct Tick {
    pub orders: Vec<(String, Order)>,
    pub rejections: Vec<(String, &'static str)>,
}

pub struct Supervisor {
    pub bots: Vec<BotHandle>,
    pub allocator: Allocator,
    pub gate: Gate,
    pub sizer: Sizer,
    pub equity: Decimal,
    pub kill_switch: bool,
}

impl Supervisor {
    pub fn new(equity: Decimal) -> Self {
        Supervisor {
            bots: Vec::new(),
            allocator: Allocator::new(),
            gate: Gate::new(),
            sizer: Sizer::new(SizerConfig::default()),
            equity,
            kill_switch: false,
        }
    }

    pub fn add(&mut self, bot: BotHandle, sleeve: Decimal) -> Result<()> {
        self.allocator.allocate(bot.name.clone(), sleeve)?;
        self.bots.push(bot);
        Ok(())
    }

    pub fn get(&self, name: &str) -> Option<&BotHandle> {
        self.bots.iter().find(|b| b.name == name)
    }

    /// Feed one closed bar to every bot watching that instrument.
    ///
    /// Bots iterate in a **fixed order** (by name). Iteration order decides
    /// which bot hits a rate limit first; leaving it to insertion or hash
    /// order is nondeterminism.
    pub fn on_bar(&mut self, bar: &Bar) -> Tick {
        let mut out = Tick::default();

        // Targets first, scaled by sleeve.
        let mut proposed: Vec<(String, Order)> = Vec::new();
        let mut order_index: BTreeMap<String, usize> = BTreeMap::new();

        let mut names: Vec<usize> = (0..self.bots.len()).collect();
        names.sort_by_key(|&i| self.bots[i].name.clone());

        for i in names {
            let bot = &mut self.bots[i];
            if bot.state != BotState::Running || bot.instrument != bar.symbol {
                continue;
            }
            let Some(target) = bot.strategy.on_bar(bar) else {
                continue;
            };
            bot.last_target = Some(target);

            // A bot's target is a fraction of ITS OWN sleeve.
            let sleeve = self.allocator.sleeve(&bot.name);
            let scaled = Decimal::try_from(target).unwrap_or_default() * sleeve;
            let sleeve_equity = self.equity * sleeve;

            let mut book =
                crate::engine::Portfolio::new(sleeve_equity - bot.position * bar.close.0);
            book.qty = bot.position;

            let within_sleeve = if sleeve.is_zero() {
                0.0
            } else {
                (scaled / sleeve).try_into().unwrap_or(0.0)
            };

            if let Some(order) =
                self.sizer
                    .plan(bar.venue, &bar.symbol, within_sleeve, bar.close, &book)
            {
                order_index.insert(bot.name.clone(), proposed.len());
                proposed.push((bot.name.clone(), order));
            }
        }

        // One risk pass over the batch, with provisional state mutating between
        // orders so two bots cannot stack past a shared cap.
        let mut state = ProvisionalState {
            equity: self.equity,
            day_start_equity: self.equity,
            kill_switch: self.kill_switch,
            ..Default::default()
        };
        for bot in &self.bots {
            *state
                .exposure
                .entry(bot.instrument.as_str().to_string())
                .or_default() += bot.position * bar.close.0;
        }

        let batch: Vec<(Order, Decimal)> = proposed
            .iter()
            .map(|(_, o)| (o.clone(), bar.close.0))
            .collect();
        let verdicts = self.gate.evaluate(&batch, &mut state);

        for ((name, order), verdict) in proposed.into_iter().zip(verdicts) {
            match verdict {
                Verdict::Allow => out.orders.push((name, order)),
                Verdict::Reject(code) => out.rejections.push((name, code)),
                Verdict::Reduce(_) => out.orders.push((name, order)),
            }
        }
        out
    }

    /// Apply a fill to the originating bot's book.
    pub fn apply_fill(&mut self, bot: &str, signed_qty: Decimal) {
        if let Some(b) = self.bots.iter_mut().find(|b| b.name == bot) {
            b.position += signed_qty;
        }
    }

    /// Close every position. Exposure-reducing, so it is permitted even with
    /// the kill switch engaged — that is precisely when it is needed.
    ///
    /// Atomic as a **decision**: every bot is selected and marked in one pass.
    /// Execution cannot be atomic — a venue may fill one leg and reject
    /// another, and you cannot un-sell the first.
    pub fn flatten_all(&mut self, price: Price) -> Vec<(String, Order)> {
        let mut orders = Vec::new();
        let mut names: Vec<usize> = (0..self.bots.len()).collect();
        names.sort_by_key(|&i| self.bots[i].name.clone());

        for i in names {
            let bot = &mut self.bots[i];
            if bot.position.is_zero() {
                bot.state = BotState::Stopped;
                continue;
            }
            let side = if bot.position > Decimal::ZERO {
                crate::core::event::Side::Sell
            } else {
                crate::core::event::Side::Buy
            };
            orders.push((
                bot.name.clone(),
                Order {
                    venue: bot.venue,
                    symbol: bot.instrument.clone(),
                    side,
                    qty: crate::core::Quantity(bot.position.abs()),
                },
            ));
            bot.state = BotState::Flattening;
        }
        let _ = price;
        orders
    }

    pub fn pause(&mut self, names: &[String]) -> Vec<(String, bool)> {
        self.set_state(names, BotState::Paused)
    }

    pub fn resume(&mut self, names: &[String]) -> Vec<(String, bool)> {
        self.set_state(names, BotState::Running)
    }

    fn set_state(&mut self, names: &[String], to: BotState) -> Vec<(String, bool)> {
        names
            .iter()
            .map(|n| match self.bots.iter_mut().find(|b| &b.name == n) {
                Some(b) if b.state != BotState::Failed => {
                    b.state = to;
                    (n.clone(), true)
                }
                _ => (n.clone(), false),
            })
            .collect()
    }

    /// Total exposure to one instrument, across every bot.
    pub fn exposure(&self, symbol: &str, price: Price) -> Decimal {
        self.bots
            .iter()
            .filter(|b| b.instrument.as_str() == symbol)
            .map(|b| b.position * price.0)
            .sum()
    }
}
