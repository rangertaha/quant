# How the bot works & how to add/mix strategies

[↑ docs](index.md) · [architecture](ARCHITECTURE.md) · [telescope](levels/README.md)

## 1. How a trading bot actually works here

Every "bot" is the same loop — only the **data source** and the **broker** change:

```
   market data ──► STRATEGY ──Signal──► ENGINE ──Order──► BROKER ──► position
   (candles/ticks)  (your logic)        (risk + sizing)   (sim/paper/real)
        ▲                                                        │
        └──────────────────── equity / fills ────────────────────┘
```

1. **Data in.** A `Candle` (or live `Tick` aggregated into a candle) arrives.
2. **Strategy decides.** Your `Strategy::on_event` looks at the data and emits
   `Signal`s (`Buy`/`Sell` + strength). Strategies are **venue-agnostic** — they
   never place orders.
3. **Engine gates + sizes.** `quant_engine::evaluate` applies risk limits
   (kill switch, min confidence, max notional) and turns intent into an
   `OrderRequest` with an explicit `OrderSize` (quote notional or base units).
4. **Broker executes.** Behind the `Broker` trait sits a simulated matcher
   (backtest), a `PaperBroker` (paper), or the gated `CoinbaseBroker` (live).

Because step 2's strategy and step 4's broker are **traits**, the *exact same
strategy code* runs in all four execution models (see
[execution-models.svg](execution-models.svg)):

| Mode | data | broker | command |
|---|---|---|---|
| Backtest | stored candles | simulated fills | `quant backtest --strategy sma-cross` |
| Forward (paper) | live websocket | `PaperBroker` | `quant forward --strategy sma-cross` |
| Live (gated) | live websocket | `CoinbaseBroker` (dry-run default) | `quant live --strategy sma-cross` |
| Streaming graph | live websocket | paper sink operator | `quant graph` |

The **LLM agent** is a separate path: it reads indicators, asks an LLM for a
`{side, confidence}` view, sizes it, and runs the *same* engine gate — it
proposes, it never trades. (`quant agent --symbol BTC-USD`.)

## 2. How to add a new strategy

A strategy is anything that implements the `Strategy` trait (in `quant-core`) and
is registered by name. Three ways, easiest first:

### (a) Lua — no recompile
Write `on_close(close)` in Lua; positive = long, negative = short:
```lua
function on_close(close)
  if close > 30000 then return 1 else return -1 end
end
```
Load it with `quant_script::LuaStrategy::new("my-strat", lua_source)`. Good for
quick experiments.

### (b) Rust — implement + register
In `crates/quant-strategy/src/lib.rs`:
```rust
pub struct MyStrategy { /* state */ }

impl Strategy for MyStrategy {
    fn name(&self) -> &str { "my-strategy" }
    fn on_event(&mut self, _ctx: &mut Ctx, event: &MarketEvent) -> Vec<Signal> {
        let MarketEvent::Candle(c) = event else { return vec![] };
        // ...decide...
        vec![Signal { symbol: c.symbol.clone(), side: Side::Buy, strength: 1.0, ts: c.ts }]
    }
}
```
Then add one line to `StrategyRegistry::with_builtins`:
```rust
registry.register("my-strategy", || Box::new(MyStrategy::new()));
```
That's it — `quant backtest --strategy my-strategy`, `quant forward`, the graph,
and the agent's strategy slot all see it. Indicators from `quant-ta` are reusable
inside a strategy (see `RsiReversion`, which wraps `quant_ta::Rsi`).

## 3. How to **mix** strategies (ensembles)

To blend strategies, wrap them in **`Composite`** — it forwards each event to every
child and trades only when a **majority agree** (its `strength` is the agreement
fraction). The built-in **`combo`** mixes `sma-cross` + `rsi-reversion`:

```rust
let combo = Composite::new("combo", vec![
    Box::new(SmaCross::new(10, 30)),
    Box::new(RsiReversion::new(14, 30.0, 70.0)),
]);
// already registered: `quant backtest --strategy combo`
```

Run it:
```bash
quant backtest --strategy combo --short          # backtest the ensemble
quant forward  --strategy combo                  # paper-trade it live
quant strategies                                 # sma-cross · rsi-reversion · combo
```

To make your own mix, build a `Composite` with whatever children you like and
register it under a new name. Change the voting rule (e.g. require *unanimity*, or
weight by `strength`) by editing `Composite::on_event` — it's ~15 lines.

## Where to look next
- `crates/quant-strategy/src/lib.rs` — `SmaCross`, `RsiReversion`, `Composite`.
- `crates/quant-engine/src/lib.rs` — the risk gate (`evaluate`) + `PaperBroker`.
- `crates/quant-backtest/src/lib.rs` — the simulated fill engine.
- [levels/compute.md](levels/compute.md) — the whole logic layer.
