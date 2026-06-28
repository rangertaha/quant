//! # quant-operators
//!
//! The **production operators** for the `quant-stream` graph — the real graph,
//! built from pieces proven in earlier milestones:
//!
//! ```text
//!   SourceOperator (websocket ticks) ─► StrategyOperator (ticks→candles→signals)
//!                                          └─► PaperSinkOperator (signals→fills)
//! ```
//!
//! [`build_trading_graph`] assembles a warmed-up topology you can hand straight
//! to `StreamRuntime::run`.
//!
//! ## What this crate teaches (Rust)
//! - Implementing the `Operator` trait by adapting existing components.
//! - A small JSON message protocol between operators.

use std::collections::HashMap;

use anyhow::{anyhow, Result};
use async_trait::async_trait;
use futures::StreamExt;
use quant_core::Broker;
use quant_core::{
    Ctx, MarketEvent, MarketStream, OrderRequest, OrderSize, OrderType, Portfolio, Side, Strategy,
    Symbol, Tick,
};
use quant_data::{CandleAggregator, CoinbaseClient, CoinbaseStream};
use quant_engine::PaperBroker;
use quant_strategy::StrategyRegistry;
use quant_stream::{
    emit, Operator, OperatorContext, OperatorControl, OperatorSpec, StreamMsg, Topology,
};
use rust_decimal::prelude::{FromPrimitive, ToPrimitive};
use rust_decimal::Decimal;
use tokio::sync::mpsc::{Receiver, Sender};

/// Source: stream live ticks from the Coinbase websocket into the graph.
pub struct SourceOperator {
    id: String,
    symbol: Symbol,
    /// Stop after this many ticks (0 = run forever). Bounds demos.
    max_ticks: u64,
}

impl SourceOperator {
    pub fn new(id: impl Into<String>, symbol: Symbol, max_ticks: u64) -> Self {
        SourceOperator {
            id: id.into(),
            symbol,
            max_ticks,
        }
    }
}

#[async_trait]
impl Operator for SourceOperator {
    fn id(&self) -> &str {
        &self.id
    }

    async fn run(
        &mut self,
        _ctx: OperatorContext,
        _input: Receiver<StreamMsg>,
        outputs: Vec<Sender<StreamMsg>>,
        mut control: Receiver<OperatorControl>,
    ) -> Result<()> {
        let mut stream = CoinbaseStream::new()
            .subscribe(&self.symbol)
            .await
            .map_err(|e| anyhow!("subscribe failed: {e}"))?;
        let mut emitted = 0u64;
        loop {
            tokio::select! {
                biased;
                ctrl = control.recv() => match ctrl {
                    Some(OperatorControl::Shutdown) | None => break,
                    Some(OperatorControl::UpdateParams(p)) => { self.update_params(&p); }
                },
                event = stream.next() => match event {
                    Some(MarketEvent::Tick(tick)) => {
                        emit(&outputs, StreamMsg(serde_json::to_value(&tick)?)).await;
                        emitted += 1;
                        if self.max_ticks != 0 && emitted >= self.max_ticks {
                            break;
                        }
                    }
                    Some(_) => {}
                    None => break,
                },
            }
        }
        Ok(())
    }
}

/// Transform: aggregate ticks into candles and run a strategy, emitting one
/// message per completed candle (with the signal side, if any).
pub struct StrategyOperator {
    id: String,
    strategy: Box<dyn Strategy>,
    aggregator: CandleAggregator,
    ctx: Ctx,
}

impl StrategyOperator {
    pub fn new(id: impl Into<String>, strategy: Box<dyn Strategy>, bucket_secs: i64) -> Self {
        StrategyOperator {
            id: id.into(),
            strategy,
            aggregator: CandleAggregator::new(bucket_secs),
            ctx: Ctx {
                portfolio: Portfolio::new(Decimal::from(100_000)),
            },
        }
    }
}

#[async_trait]
impl Operator for StrategyOperator {
    fn id(&self) -> &str {
        &self.id
    }

    async fn run(
        &mut self,
        _ctx: OperatorContext,
        mut input: Receiver<StreamMsg>,
        outputs: Vec<Sender<StreamMsg>>,
        mut control: Receiver<OperatorControl>,
    ) -> Result<()> {
        loop {
            let msg = tokio::select! {
                biased;
                ctrl = control.recv() => match ctrl {
                    Some(OperatorControl::Shutdown) | None => break,
                    Some(OperatorControl::UpdateParams(p)) => { self.update_params(&p); continue; }
                },
                msg = input.recv() => match msg {
                    Some(m) => m,
                    None => break,
                },
            };
            let tick: Tick = match serde_json::from_value(msg.0) {
                Ok(t) => t,
                Err(_) => continue,
            };
            if let Some(candle) = self.aggregator.on_tick(&tick) {
                let signals = self
                    .strategy
                    .on_event(&mut self.ctx, &MarketEvent::Candle(candle.clone()));
                let side = signals.first().map(|s| s.side);
                let out = serde_json::json!({
                    "symbol": candle.symbol.as_str(),
                    "close": candle.close.to_f64(),
                    "side": side.map(|s| serde_json::to_value(s).unwrap_or(serde_json::Value::Null)),
                });
                emit(&outputs, StreamMsg(out)).await;
            }
        }
        Ok(())
    }
}

/// Sink: place paper orders for incoming signals and report equity per candle.
pub struct PaperSinkOperator {
    id: String,
    symbol: Symbol,
    broker: PaperBroker,
}

impl PaperSinkOperator {
    pub fn new(id: impl Into<String>, symbol: Symbol, starting_cash: f64) -> Self {
        PaperSinkOperator {
            id: id.into(),
            symbol,
            broker: PaperBroker::new(starting_cash, 0.001, 0.0005),
        }
    }
}

#[async_trait]
impl Operator for PaperSinkOperator {
    fn id(&self) -> &str {
        &self.id
    }

    async fn run(
        &mut self,
        _ctx: OperatorContext,
        mut input: Receiver<StreamMsg>,
        _outputs: Vec<Sender<StreamMsg>>,
        mut control: Receiver<OperatorControl>,
    ) -> Result<()> {
        loop {
            let msg = tokio::select! {
                biased;
                ctrl = control.recv() => match ctrl {
                    Some(OperatorControl::Shutdown) | None => break,
                    Some(OperatorControl::UpdateParams(_)) => continue,
                },
                msg = input.recv() => match msg {
                    Some(m) => m,
                    None => break,
                },
            };
            let close = msg.0.get("close").and_then(|v| v.as_f64()).unwrap_or(0.0);
            self.broker.set_price(close);

            let mut traded = String::new();
            if let Some(side) = msg
                .0
                .get("side")
                .filter(|v| !v.is_null())
                .and_then(|v| serde_json::from_value::<Side>(v.clone()).ok())
            {
                let qty = match side {
                    Side::Buy => self.broker.cash() / (close * 1.0015),
                    Side::Sell => self.broker.quantity(),
                };
                if qty > 0.0 {
                    let _ = self
                        .broker
                        .place(OrderRequest {
                            symbol: self.symbol.clone(),
                            side,
                            size: OrderSize::Base(Decimal::from_f64(qty).unwrap_or_default()),
                            order_type: OrderType::Market,
                            limit_price: None,
                        })
                        .await;
                    traded = format!("  -> paper {side:?} {qty:.6}");
                }
            }
            println!(
                "[graph] {} close {:.2} | position {:.6} | equity {:.2}{}",
                self.symbol,
                close,
                self.broker.quantity(),
                self.broker.equity(),
                traded
            );
        }
        Ok(())
    }
}

/// Constructor for an operator from its declarative spec.
pub type OperatorConstructor = fn(&OperatorSpec) -> Result<Box<dyn Operator>>;

/// Maps an operator `kind` to a constructor, so a [`Topology`] (from config or the
/// agent) can be turned into running operators by name — the same plugin pattern
/// used for strategies, indicators, LLM providers, and DAG handlers.
#[derive(Default)]
pub struct OperatorRegistry {
    builders: HashMap<String, OperatorConstructor>,
}

impl OperatorRegistry {
    pub fn new() -> Self {
        OperatorRegistry::default()
    }

    /// Registry with the built-in operator kinds: `source`, `strategy`, `paper_sink`.
    pub fn with_builtins() -> Self {
        let mut registry = OperatorRegistry::new();
        registry.register("source", build_source);
        registry.register("strategy", build_strategy);
        registry.register("paper_sink", build_paper_sink);
        registry
    }

    pub fn register(&mut self, kind: &str, constructor: OperatorConstructor) {
        self.builders.insert(kind.to_string(), constructor);
    }

    /// Build one operator from its spec.
    pub fn build(&self, spec: &OperatorSpec) -> Result<Box<dyn Operator>> {
        let constructor = self
            .builders
            .get(&spec.kind)
            .ok_or_else(|| anyhow!("no operator kind '{}' (operator '{}')", spec.kind, spec.id))?;
        constructor(spec)
    }

    /// Build every operator in a topology, ready for `StreamRuntime::run`.
    pub fn build_all(&self, topology: &Topology) -> Result<Vec<Box<dyn Operator>>> {
        topology.operators.iter().map(|s| self.build(s)).collect()
    }
}

fn param_str<'a>(spec: &'a OperatorSpec, key: &str, default: &'a str) -> &'a str {
    spec.params
        .get(key)
        .and_then(|v| v.as_str())
        .unwrap_or(default)
}

fn build_source(spec: &OperatorSpec) -> Result<Box<dyn Operator>> {
    let symbol = Symbol::new(param_str(spec, "symbol", "BTC-USD"));
    let max_ticks = spec
        .params
        .get("max_ticks")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    Ok(Box::new(SourceOperator::new(
        spec.id.clone(),
        symbol,
        max_ticks,
    )))
}

fn build_strategy(spec: &OperatorSpec) -> Result<Box<dyn Operator>> {
    let name = param_str(spec, "strategy", "sma-cross");
    let bucket = spec
        .params
        .get("bucket_secs")
        .and_then(|v| v.as_i64())
        .unwrap_or(5);
    let strategy = StrategyRegistry::with_builtins()
        .build(name)
        .ok_or_else(|| anyhow!("unknown strategy '{name}'"))?;
    Ok(Box::new(StrategyOperator::new(
        spec.id.clone(),
        strategy,
        bucket,
    )))
}

fn build_paper_sink(spec: &OperatorSpec) -> Result<Box<dyn Operator>> {
    let symbol = Symbol::new(param_str(spec, "symbol", "BTC-USD"));
    let cash = spec
        .params
        .get("cash")
        .and_then(|v| v.as_f64())
        .unwrap_or(100_000.0);
    Ok(Box::new(PaperSinkOperator::new(
        spec.id.clone(),
        symbol,
        cash,
    )))
}

/// Build a warmed-up live trading graph: source → strategy → paper sink.
pub async fn build_trading_graph(
    symbol: &str,
    strategy_name: &str,
    bucket_secs: i64,
    max_ticks: u64,
) -> Result<(Topology, Vec<Box<dyn Operator>>)> {
    let sym = Symbol::new(symbol);

    // Build + warm up the strategy on history so it can signal sooner.
    let mut strategy = StrategyRegistry::with_builtins()
        .build(strategy_name)
        .ok_or_else(|| anyhow!("unknown strategy '{strategy_name}'"))?;
    let history = CoinbaseClient::new()
        .fetch_candles(&sym, quant_core::Timeframe::M1)
        .await?;
    let mut warm_ctx = Ctx {
        portfolio: Portfolio::new(Decimal::from(100_000)),
    };
    if history.len() > 1 {
        for candle in &history[..history.len() - 1] {
            let _ = strategy.on_event(&mut warm_ctx, &MarketEvent::Candle(candle.clone()));
        }
    }

    let topology = Topology {
        operators: vec![
            spec("src", "source", &[]),
            spec("strat", "strategy", &["src"]),
            spec("sink", "sink", &["strat"]),
        ],
    };
    let operators: Vec<Box<dyn Operator>> = vec![
        Box::new(SourceOperator::new("src", sym.clone(), max_ticks)),
        Box::new(StrategyOperator::new("strat", strategy, bucket_secs)),
        Box::new(PaperSinkOperator::new("sink", sym, 100_000.0)),
    ];
    Ok((topology, operators))
}

fn spec(id: &str, kind: &str, inputs: &[&str]) -> OperatorSpec {
    OperatorSpec {
        id: id.into(),
        kind: kind.into(),
        params: serde_json::Value::Null,
        inputs: inputs.iter().map(|s| s.to_string()).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_builds_topology_from_specs() {
        let topology = Topology {
            operators: vec![
                OperatorSpec {
                    id: "src".into(),
                    kind: "source".into(),
                    params: serde_json::json!({ "symbol": "BTC-USD", "max_ticks": 5 }),
                    inputs: vec![],
                },
                OperatorSpec {
                    id: "strat".into(),
                    kind: "strategy".into(),
                    params: serde_json::json!({ "strategy": "sma-cross", "bucket_secs": 2 }),
                    inputs: vec!["src".into()],
                },
                OperatorSpec {
                    id: "sink".into(),
                    kind: "paper_sink".into(),
                    params: serde_json::json!({ "cash": 50000.0 }),
                    inputs: vec!["strat".into()],
                },
            ],
        };
        let ops = OperatorRegistry::with_builtins()
            .build_all(&topology)
            .unwrap();
        assert_eq!(ops.len(), 3);
        assert_eq!(ops[0].id(), "src");
        assert_eq!(ops[2].id(), "sink");
    }

    #[test]
    fn unknown_kind_errors() {
        let topology = Topology {
            operators: vec![OperatorSpec {
                id: "x".into(),
                kind: "nope".into(),
                params: serde_json::Value::Null,
                inputs: vec![],
            }],
        };
        assert!(OperatorRegistry::with_builtins()
            .build_all(&topology)
            .is_err());
    }
}
