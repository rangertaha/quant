# quant

[![CI](https://github.com/Rangertaha/quant/actions/workflows/ci.yml/badge.svg)](https://github.com/Rangertaha/quant/actions/workflows/ci.yml)

> An event-driven algorithmic trading system in Rust. Bots are sandboxed Rhai
> scripts. One process, zero required services.

> **Status: M0–M6 built (dry-run), M7 mostly landed — plus post-M7 work:**
> SurrealDB stores (entities · config · secrets · news), multi-user auth +
> YubiKey 2FA, Polymarket paper trading with gated EIP-712 signing, smart order
> routing, Prometheus metrics, and the dataflow-engine kernel
> (docs/planning/dataflow-engine/). Backtesting, Rhai bots,
> point-in-time signals, more venues (Kraken · Binance · Kalshi · Polymarket),
> background jobs, the risk gate,
> and the control plane all run today. Live order submission does **not** — the
> Coinbase broker signs, arms, and refuses at the last step by design
> ([roadmap](docs/planning/roadmap.md)).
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

```mermaid
flowchart LR
    subgraph edges["pluggable edges"]
        direction TB
        DS["DataSource<br/>coinbase · kraken · binance<br/>kalshi · polymarket"]
        SS["SignalSource"]
        BOT["Bot (*.rhai)"]
    end
    subgraph core["fixed core — single thread"]
        direction LR
        L["event loop"] --> AL["allocator"] --> SZ["sizer"] --> RG{{"RISK GATE"}} --> EX["execution"]
    end
    DS --> L
    SS --> L
    BOT --> L
    EX --> BR["Broker<br/>simulated · paper · coinbase"]
```

Same core, three modes — you swap exactly two components:

| Mode | Clock | Broker |
|---|---|---|
| **backtest** | `TestClock` (historical) | `SimulatedBroker` |
| **paper** | `LiveClock` | `PaperBroker` (real prices, sim fills) |
| **live** | `LiveClock` | `CoinbaseBroker` (dry-run today) |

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
replayed ticks produce an identical decision sequence. Signals became first-class
events in the running loop with M7, so principle 4 is now live for signals
(commands still route through the API). Principle 5 is the standing gap: the
append-only log exists and is tested, but no runnable command appends to it yet,
so restart-from-log replay is not reachable.
[architecture](docs/concepts/architecture/divergences.md#where-the-code-differs) tracks it.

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
trading — is in **[docs/build/guide/quickstart.md](docs/build/guide/quickstart.md)**.

## What runs today

```bash
# data — fetch from either venue, inspect, query the catalogue with SQL
quant backfill run BTC-USD --tf 1h --from 2y --venue coinbase   # or --venue kraken
quant backfill verify
quant backfill bars --sql "select * from bars where close > 60000 limit 10"

# backtest, either the built-in sma_cross or a Rhai bot
quant backtest BTC-USD --from 2023-01-01 --to 2024-01-01 --fast 20 --slow 50
quant backtest BTC-USD --bot strategies/btc_sma.rhai

# paper-trade on the live Coinbase feed; record ticks for later replay
quant paper BTC-USD --bot strategies/btc_sma.rhai --record ticks.jsonl

# prove backtest and live make the SAME decisions from the same ticks
quant verify-parity --ticks ticks.jsonl --bot strategies/btc_sma.rhai

# control plane: supervises many bots, feeds them external signals,
# exposes commands, secrets, and background jobs (POST /jobs)
quant serve --bind 127.0.0.1:8088 \
            --bot btc=strategies/btc_sma.rhai:0.4 \
            --signal-source strategies/signals/funding_rate.toml
```

`--from` accepts absolute dates and relative offsets (`2y`, `30d`). `--venue`
selects the data source (`coinbase`, `kraken`, `binance`, `kalshi`, `polymarket_us`…).

Live trading is **not** reachable from the CLI. The Coinbase broker exists and
is fully disarmed; see [security](docs/operate/security.md#arming-gates).

## Still designed, not built

The [cli](docs/interfaces/cli/index.md) document specifies a much larger surface — the promotion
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
account. Bots can also `subscribe` to external signals and `publish` their own
(`ctx.signal(name)` / `ctx.publish(name, value)`), with a one-bar visibility lag
that makes lookahead unbuildable. Two runnable examples are in
[`strategies/`](strategies/); the full API is in [bots](docs/build/bots/index.md).

## Documentation

[docs/index.md](docs/index.md) is the full map, grouped by task and marking each
document **● built · ◐ mixed · ○ design**. Shortest path in:
[quickstart](docs/build/guide/quickstart.md) → [architecture](docs/concepts/architecture/index.md) →
[bots](docs/build/bots/index.md).

| Document | Covers | |
|---|---|---|
| [quickstart](docs/build/guide/quickstart.md) | Clone → backfill → backtest, with real captured output | ● |
| [architecture](docs/concepts/architecture/index.md) | Event loop, the risk gate, plugin ports, parity | ◐ |
| [bots](docs/build/bots/index.md) | Rhai API, sleeves, netting, signals | ◐ |
| [storage](docs/concepts/data/storage.md) | Parquet + SQLite + DataFusion, event sourcing | ● |
| [backtest](docs/concepts/data/backtest.md) | Fill model, portfolio backtest, validation | ● |
| [cli](docs/interfaces/cli/index.md) | Command surface, the ladder, exit codes | ◐ |
| [api](docs/interfaces/api/index.md) | HTTP control plane, jobs, secrets | ◐ |
| [config](docs/operate/config.md) | Locations, first run, conf.d signal sources | ○ |
| [status-codes](docs/reference/status-codes.md) | Lifecycles, severity, the code catalogue | ◐ |
| [security](docs/operate/security.md) | Credentials, arming gates, the kill switch | ◐ |
| [ui](docs/planning/ui.md) | Dashboard and Tauri app (Lightweight Charts) | ○ |
| [testing](docs/operate/testing.md) | Coverage policy, invariant catalogue, mutation testing | ◐ |
| [extending](docs/build/guide/extending.md) | Recipes: adding a venue, indicator, risk check, job | ◐ |
| [rust](docs/reference/rust.md) | Guided tour of the Rust patterns used | ● |
| [roadmap](docs/planning/roadmap.md) | M0–M9, done-criteria, and where each stands | ● |
| [contributing](CONTRIBUTING.md) | Build, the CI gate, the doc-status convention | ● |

## Development

A single crate, `quant`. 338 tests pass.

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

## Changelog

Notable changes are recorded in [CHANGELOG.md](CHANGELOG.md).

## License

GPL-3.0-or-later — see [LICENSE](LICENSE).
