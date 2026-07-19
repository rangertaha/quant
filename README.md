# quant

[![CI](https://github.com/Rangertaha/quant/actions/workflows/ci.yml/badge.svg)](https://github.com/Rangertaha/quant/actions/workflows/ci.yml)

> An event-driven algorithmic trading system in Rust. Bots are sandboxed Rhai
> scripts. One process, zero required services.

> **Status: M0–M5 implemented, M6 in dry-run.** Backtesting, Rhai bots, paper
> trading on a live feed, the risk gate, and the control plane all run today.
> Live order submission does **not** — the Coinbase broker signs, arms, and
> refuses at the last step by design ([roadmap](docs/roadmap.md)).
>
> `docs/` began as a specification and parts of it still describe the intended
> surface rather than the built one. Each document says which it is; ["What
> runs today"](#what-runs-today) below is the authoritative list.
>
> That care is deliberate. The previous version's README described a working
> backtester that in fact ran on generated sine waves. Nothing here claims to
> work until the code earns it.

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

Principles 1, 2, 3 and 7 are enforced by tests today — including a parity check
that the SQL and live forms of an indicator agree bit-for-bit, and one that
replayed ticks produce an identical decision sequence. Principles 4 and 5 are
**not yet wired in**: the event log exists and is tested, but no runnable
command appends to it, so the diagram above describes the target loop rather
than the one that runs. [architecture](docs/architecture.md#where-the-code-differs)
tracks the gap.

## Quickstart

Clone to a backtest on real Coinbase data in five commands — no config, no
services, no keys:

```bash
cargo build --release
export QUANT_DATA_DIR="$PWD/.quant-data"
quant backfill run BTC-USD --tf 1h --from 30d   # fetch real candles
quant backfill verify                           # no gaps, no bad OHLC
quant backtest BTC-USD --tf 1h --fast 10 --slow 30
```

```
  BTC-USD 1h · sma_cross(10,30) · 720 bars · 2026-06-19 .. 2026-07-19 · 440.70µs

     return       -8.14%        Sharpe        -4.87
     max DD        8.14%        trades            6
     fees        345.38         costs           74% of gross

  ⚠  costs are 74% of gross P&L — the edge is thin relative to fees
```

The full walkthrough — running your own strategy, querying with SQL, paper
trading — is in **[docs/quickstart.md](docs/quickstart.md)**.

## What runs today

```bash
# data — fetch, inspect, and query the catalogue with SQL
quant backfill run BTC-USD --tf 1h --from 2y
quant backfill verify
quant backfill bars --sql "select * from bars where close > 60000 limit 10"

# backtest, either the built-in sma_cross or a Rhai bot
quant backtest BTC-USD --from 2023-01-01 --to 2024-01-01 --fast 20 --slow 50
quant backtest BTC-USD --bot strategies/btc_sma.rhai

# paper-trade on the live Coinbase feed; record ticks for later replay
quant paper BTC-USD --bot strategies/btc_sma.rhai --record ticks.jsonl

# prove backtest and live make the SAME decisions from the same ticks
quant verify-parity --ticks ticks.jsonl --bot strategies/btc_sma.rhai

# control plane: supervises many bots, exposes commands and secrets
quant serve --bind 127.0.0.1:8088 --bot btc=strategies/btc_sma.rhai:0.4
```

`--from` accepts absolute dates and relative offsets (`2y`, `30d`).

Live trading is **not** reachable from the CLI. The Coinbase broker exists and
is fully disarmed; see [security](docs/security.md#arming-gates).

## Still designed, not built

The [cli](docs/cli.md) document specifies a much larger surface — the promotion
ladder (`validate`, `foretest`, `live`), the `bot`/`run`/`secret`/`plugin`
nouns, `flatten`, `kill`, `top`, and the embedded-vs-client dispatch. None of
that is implemented yet. Treat it as the target, not the manual.

## Bots

A bot is a sandboxed [Rhai](https://rhai.rs) script. `on_bar` returns a
**target** — a fraction of the bot's capital sleeve — never an order:

```rhai
fn config() {
    #{ instrument: "BTC-USD", timeframe: "1h",
       indicators: #{ fast: sma(20), slow: sma(50) } }
}

fn on_bar(ctx) {
    if ctx.fast > ctx.slow { 1.0 } else { 0.0 }
}
```

A script cannot place an order, size a position, name a broker, or reach the
network, disk, or credentials — so a bad script is a bad trade, never a blown
account. Two runnable examples are in [`strategies/`](strategies/); the full
API is in [bots](docs/bots.md).

## Documentation

Start with [docs/index.md](docs/index.md), which marks each document as built,
mixed, or design — several below still specify more than exists.

| Document | Covers |
|---|---|
| [quickstart](docs/quickstart.md) | Clone → backfill → backtest, with real captured output |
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
| [contributing](CONTRIBUTING.md) | Build, the CI gate, the doc-status convention |

## Development

A single crate, `quant`. 204 tests pass.

```bash
make help          # list every target
make test          # cargo test
make check         # fmt + clippy + test + coverage + docs — what CI runs
make docs-check    # fence balance, status codes, links, stale refs
make run ARGS="backfill status"
```

`make docs-check` is not decoration: it verifies every referenced status code
exists in the catalogue, every internal link resolves, and no renamed surface
lingers. It runs in CI.

Its blind spot is why the docs drifted: it checks documents against each other,
never against `src/`. A claim can be internally consistent and still false.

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
