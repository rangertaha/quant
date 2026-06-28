//! # quant-handlers
//!
//! The **real** DAG task handlers, wired to live data and the store. Registering
//! these on a [`quant_dag::Executor`] turns abstract task graphs into actual
//! work:
//!
//! - **`backfill`** — fetch candles from the venue and save them to the store.
//! - **`backtest`** — read stored candles and run a strategy over them.
//!
//! Both hold an `Arc<Store>` (they need the store's *typed* candle queries, not
//! just the generic `DataStore`), so they're constructed at wiring time and
//! shared cheaply.
//!
//! ## What this crate teaches (Rust)
//! - Implementing a trait (`TaskHandler`) for a type that owns shared state
//!   (`Arc<Store>`).
//! - Reading typed parameters out of a JSON `params` blob defensively.

use std::sync::Arc;

use anyhow::{anyhow, Result};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use quant_core::{MarketData, Symbol, TimeRange, Timeframe};
use quant_dag::{Executor, TaskContext, TaskHandler, TaskNode, TaskOutput};
use quant_data::Ingestor;
use quant_store::Store;
use quant_strategy::StrategyRegistry;
use rust_decimal::Decimal;

/// Register every built-in handler on `executor`, sharing one `store`.
pub fn register_builtins(executor: &mut Executor, store: Arc<Store>) {
    executor.register(
        "backfill",
        Box::new(BackfillHandler {
            store: store.clone(),
        }),
    );
    executor.register("backtest", Box::new(BacktestHandler { store }));
}

/// `backfill`: download candles for a symbol and persist them.
/// Params: `{ "symbol": "BTC-USD", "timeframe": "m1" }`.
pub struct BackfillHandler {
    store: Arc<Store>,
}

#[async_trait]
impl TaskHandler for BackfillHandler {
    async fn execute(&self, node: &TaskNode, _ctx: &TaskContext) -> Result<TaskOutput> {
        let symbol = Symbol::new(require_str(node, "symbol")?);
        let timeframe = parse_timeframe(node.params.get("timeframe"));
        let count = Ingestor::backfill_coinbase(&self.store, &symbol, timeframe).await?;
        Ok(serde_json::json!({
            "backfilled": count,
            "symbol": symbol.as_str(),
            "timeframe": timeframe_str(timeframe),
        }))
    }
}

/// `backtest`: run a strategy over stored candles.
/// Params: `{ "symbol": "BTC-USD", "timeframe": "m1", "strategy": "sma-cross" }`.
pub struct BacktestHandler {
    store: Arc<Store>,
}

#[async_trait]
impl TaskHandler for BacktestHandler {
    async fn execute(&self, node: &TaskNode, _ctx: &TaskContext) -> Result<TaskOutput> {
        let symbol = Symbol::new(require_str(node, "symbol")?);
        let timeframe = parse_timeframe(node.params.get("timeframe"));
        let strategy_name = node
            .params
            .get("strategy")
            .and_then(|v| v.as_str())
            .unwrap_or("sma-cross");

        // Read everything we have stored for this symbol/timeframe.
        let range = TimeRange {
            start: DateTime::<Utc>::from_timestamp(0, 0).expect("epoch is valid"),
            end: Utc::now(),
        };
        let candles = self.store.candles(&symbol, timeframe, range).await?;
        if candles.is_empty() {
            return Err(anyhow!(
                "no stored candles for {symbol}; run a backfill task first"
            ));
        }

        let mut strategy = StrategyRegistry::with_builtins()
            .build(strategy_name)
            .ok_or_else(|| anyhow!("unknown strategy '{strategy_name}'"))?;

        let config = quant_backtest::BacktestConfig {
            position_fraction: node
                .params
                .get("fraction")
                .and_then(|v| v.as_f64())
                .unwrap_or(1.0),
            allow_short: node
                .params
                .get("allow_short")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            ..Default::default()
        };
        let report = quant_backtest::Backtester::with_config(config).run(
            strategy.as_mut(),
            &candles,
            Decimal::from(100_000),
        )?;

        let mut out = serde_json::to_value(report)?;
        if let Some(obj) = out.as_object_mut() {
            obj.insert("candles".into(), serde_json::json!(candles.len()));
            obj.insert("strategy".into(), serde_json::json!(strategy_name));
        }
        Ok(out)
    }
}

/// Read a required string parameter, with a clear error if it's missing.
fn require_str(node: &TaskNode, key: &str) -> Result<String> {
    node.params
        .get(key)
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .ok_or_else(|| {
            anyhow!(
                "task '{}' is missing required string param '{}'",
                node.id,
                key
            )
        })
}

/// Parse a timeframe from an optional JSON value, defaulting to 1-minute.
fn parse_timeframe(value: Option<&serde_json::Value>) -> Timeframe {
    value
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or(Timeframe::M1)
}

fn timeframe_str(tf: Timeframe) -> String {
    serde_json::to_value(tf)
        .ok()
        .and_then(|v| v.as_str().map(String::from))
        .unwrap_or_else(|| "m1".into())
}
