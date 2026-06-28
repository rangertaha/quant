# Layer · Compute / logic

[↑ system](../ARCHITECTURE.md) · [telescope index](README.md)

> The trading brains: strategies, indicators, risk, and the backtester.

## Where it sits
```
   MarketEvent ──► strategy ──Signal──► engine (risk/size) ──Order──► Broker
        │                       ▲
        └──► ta indicators      │ scripts (Lua) can supply strategies
   candles ──► backtest (simulated fills) ──► P&L / Sharpe / drawdown
```

## Crates
| Crate | Role | Key public API |
|---|---|---|
| **quant-strategy** [src](../../crates/quant-strategy/src/lib.rs) | `Strategy` impls + registry. | `StrategyRegistry`, `SmaCross` |
| **quant-ta** [src](../../crates/quant-ta/src/lib.rs) | ~20 incremental indicators (yata catalog + native sma/rsi) behind one trait. | `Indicator`, `IndicatorRegistry`, `compute_series` |
| **quant-script** [src](../../crates/quant-script/src/lib.rs) | Embedded **Lua** strategies (vendored, in-process). | `LuaStrategy` (`impl Strategy`) |
| **quant-engine** [src](../../crates/quant-engine/src/lib.rs) | Deterministic risk gate, sizing, routing; the `PaperBroker`. | `evaluate(limits, proposal)`, `Engine`, `RiskLimits`, `Decision`, `PaperBroker` |
| **quant-backtest** [src](../../crates/quant-backtest/src/lib.rs) | Long/short backtester with a simulated fill engine. | `Backtester`, `BacktestConfig`, `Report` |

## Parity & safety
Strategies are venue-agnostic (emit `Signal`s only). The engine is the *only*
place that turns intent into orders, and `evaluate` is a pure function (testable,
no broker needed) — used by both `Engine` and the agent. The backtester uses a
signed target-position model (`position_fraction`, `allow_short`).

## Data in / out
- **in:** `MarketEvent`s (candles), `RiskLimits`, `TradeProposal`s.
- **out:** `Signal`s, `Decision`s, `OrderRequest`s, `Report`s.

## Zoom in
`cargo doc -p quant-strategy -p quant-ta -p quant-engine -p quant-backtest -p quant-script --open`.
