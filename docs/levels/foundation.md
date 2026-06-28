# Layer · Foundation

[↑ system](../ARCHITECTURE.md) · [telescope index](README.md)

> The shared vocabulary and settings every other crate is built on. No I/O.

## Where it sits
```
   everything ────depends on────►  quant-core
   cli / serve ───reads──────────►  quant-config
```

## Crates
| Crate | Role | Key public API |
|---|---|---|
| **quant-core** [src](../../crates/quant-core/src/lib.rs) | Domain types + the **mode-parity traits** that give backtest/paper/live parity. | `MarketData`, `MarketStream`, `Broker`, `Strategy`, `DataStore`; `Candle`, `Tick`, `OrderRequest`/`OrderSize`, `TradeProposal`, `Side`, `Symbol`, `Error/Result` |
| **quant-config** [src](../../crates/quant-config/src/lib.rs) | Layered config: defaults → `/etc/quant` → user dir → `-c FILE` (deep-merged). | `Config::load(Option<&Path>)`; sections: `surreal`, `mcp`, `llm`, `risk`, `api`, `nats`, `live` |

## Key idea — `OrderSize`
Order quantity is an explicit `OrderSize::{ Base, Quote }` so *base units* (0.5 BTC)
and *quote notional* ($100) are never confused. The engine emits quote-notional;
brokers convert to base units at price. This closes a real live-trading footgun.

## Data in / out
- **in:** config files + env; nothing else (pure types).
- **out:** types + traits consumed by every layer above.

## Zoom in
`cargo doc -p quant-core -p quant-config --open` — module-level docs for `types`,
`traits`, `storage`, and each config section.
