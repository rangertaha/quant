# quant

[![CI](https://github.com/Rangertaha/quant/actions/workflows/ci.yml/badge.svg)](https://github.com/Rangertaha/quant/actions/workflows/ci.yml)

> An event-driven algorithmic trading system in Rust. Bots are sandboxed Rhai
> scripts. One process, zero required services.

> **Status: design, not implementation.** This repository currently contains a
> specification — `PLAN.md` and [`docs/`](docs/index.md). Commands shown below
> are the intended surface, not things you can run today. Implementation starts
> at M0 ([roadmap](docs/roadmap.md)).
>
> That disclaimer is deliberate. The previous version's README described a
> working backtester that in fact ran on generated sine waves. Nothing here
> claims to work until the code earns it.

## What it is

A single process runs an event loop on one thread. Market data, signals, fills,
timers, and operator commands all enter that loop as events, in a defined total
order, and are appended to a log. Bots are sandboxed Rhai scripts that emit
**target positions** — never orders. Targets are scaled by each bot's capital
sleeve, sized into orders, checked against per-bot and portfolio-level risk
limits, and only then routed to a venue.

Swapping the clock and the broker turns the same program into a backtester, a
paper trader, or a live trader, with no change to bot code.

```
  DataSource ──┐                                    ┌── Broker
  SignalSource ┤   event loop → bots → allocator    │   simulated
  Indicator ───┤   → sizer → RISK GATE → execution ─┤   paper
  Bot (*.rhai) ┘        (single thread)             └   coinbase
```

## Design principles

1. **One risk gate, structurally unavoidable** — bots cannot construct orders
2. **Same code, three modes** — backtest / paper / live differ only by clock + broker
3. **Deterministic single-threaded core** — replayable; async only at I/O edges
4. **Commands and signals are events** — replay reproduces manual intervention
5. **Append-only log; state is a projection** — verified against replay
6. **Rigid core, pluggable edges** — plugins touch the world, the core enforces
7. **Write indicators once** — the live struct is wrapped as a DataFusion UDWF

## Documentation

Start with [docs/index.md](docs/index.md).

| Document | Covers |
|---|---|
| [architecture](docs/architecture.md) | Event loop, plugin ports, what is *not* pluggable |
| [bots](docs/bots.md) | Rhai API, sleeves, netting, signals, commands |
| [storage](docs/storage.md) | Parquet + SQLite + DataFusion, event sourcing |
| [backtest](docs/backtest.md) | Fill model, portfolio backtest, validation |
| [cli](docs/cli.md) | Command surface, UX conventions, exit codes |
| [api](docs/api.md) | HTTP control plane |
| [config](docs/config.md) | Locations, first run, plugin config loading |
| [status-codes](docs/status-codes.md) | Lifecycles and the code catalogue |
| [security](docs/security.md) | Credentials, risk tiers, the kill switch |
| [ui](docs/ui.md) | Dashboard and Tauri app (Lightweight Charts) |
| [testing](docs/testing.md) | Coverage policy, invariant catalogue, mutation testing |
| [extending](docs/extending.md) | Recipes: adding a venue, indicator, risk check, job |
| [rust](docs/rust.md) | Guided tour of the Rust patterns used |
| [roadmap](docs/roadmap.md) | M0–M9, with explicit done-criteria |

## Intended CLI

```bash
# data
quant backfill BTC-USD --tf 1h --from 2020-01-01
quant backfill verify

# the promotion ladder — flat verbs, so `quant live` is unmistakable
quant validate strategies/btc_sma.rhai
quant backtest strategies/btc_sma.rhai --from 2023-01-01 --to 2024-01-01
quant foretest strategies/btc_sma.rhai --from 2024-01-01 --to 2025-01-01
quant paper    strategies/btc_sma.rhai
quant live     strategies/btc_sma.rhai

# a registered bot runs with its configured instrument, sleeve and params
quant bot add strategies/btc_sma.rhai --alloc 0.4
quant bot backtest btc_sma

# management nests by noun
quant bot list · quant run compare · quant plugin test · quant secret set

# emergency — flat, never prompts
quant flatten --all
quant kill
```

A bot:

```rhai
fn config() {
    #{ instrument: "BTC-USD", timeframe: "1h",
       indicators: #{ fast: ema(12), slow: ema(26), rsi: rsi(14) } }
}

fn on_bar(ctx) {
    if ctx.fast > ctx.slow && ctx.rsi < 70 { ctx.target(1.0) }
    else if ctx.fast < ctx.slow           { ctx.target(0.0) }
}
```

`target()` is a fraction of the bot's capital sleeve. A script cannot place an
order, size a position, name a broker, or reach the network, disk, or
credentials — so a bad script is a bad trade, never a blown account.

## Development

There is **no crate yet** — v1's workspace was removed and archived. `make`
currently offers the documentation checks; the cargo targets start working at
M0.

```bash
make help          # list every target
make docs-check    # fence balance, status codes, links, stale refs — works today
make check         # fmt + clippy + test + docs (cargo parts land at M0)
```

`make docs-check` is not decoration: it verifies every referenced status code
exists in the catalogue, every internal link resolves, and no renamed surface
lingers. It runs in CI.

## Prior version

v1 — a 24-crate workspace — is archived at tag `archive/v0`:

```bash
git show archive/v0:crates/quant-data/src/lib.rs
```

It reached live paper trading over a real Coinbase websocket, and its Coinbase
client, backtest position simulation, and incremental indicator trait are worth
salvaging. It was replaced because the abstractions were built before anything
worked end to end: `quant backtest` scored a sine wave while real candles sat
unused in the database, and every strategy order bypassed the risk engine.
`PLAN.md` has the full post-mortem.

## License

MIT OR Apache-2.0.
