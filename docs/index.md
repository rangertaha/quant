# quant — documentation

> **Status: design, not implementation.** These documents specify a system
> being built. Nothing here describes working software yet. Commands shown are
> the intended surface, not things you can run today.
>
> This distinction is deliberate. The previous version's README described a
> working backtester that in fact ran on generated sine waves. Docs claim
> nothing until the code earns it.

## What this is

A plugin-centric, event-driven trading system in Rust. Trading bots are Rhai
scripts submitted to a long-running server. One process, zero required
services.

## Read in this order

| Document | Covers |
|---|---|
| [architecture.md](architecture.md) | Core design, invariants, the event loop, plugin ports |
| [bots.md](bots.md) | Writing bots: the Rhai API, sleeves, signals, commands |
| [storage.md](storage.md) | Parquet + SQLite + DataFusion, and why the split |
| [api.md](api.md) | HTTP control plane: submission, commands, jobs |
| [cli.md](cli.md) | CLI surface, UX conventions, exit codes |
| [config.md](config.md) | Config/data locations, first-run, plugin config loading |
| [backtest.md](backtest.md) | Fill model, portfolio backtest, validation, metrics |
| [status-codes.md](status-codes.md) | Bot lifecycle FSM and the status code catalogue |
| [security.md](security.md) | API keys, credentials, risk tiers, the kill switch |
| [ui.md](ui.md) | Dashboard + Tauri desktop app, Lightweight Charts (post-M5) |
| [roadmap.md](roadmap.md) | Build order and what "done" means per milestone |
| [testing.md](testing.md) | Coverage policy, the invariant catalogue, mutation testing |
| [extending.md](extending.md) | Recipes: adding a venue, indicator, risk check, job… |
| [rust.md](rust.md) | Guided tour of the Rust patterns this design uses |

The full plan, including the v1 post-mortem that motivates these choices, is
in [../PLAN.md](../PLAN.md).

## Keeping these documents honest

`make docs-check` runs four checks, and CI runs them too:

| Check | Verifies |
|---|---|
| `docs-fences` | Every ` ``` ` fence is closed |
| `docs-codes` | Every referenced `NAMESPACE.CODE` exists in [status-codes.md](status-codes.md) |
| `docs-links` | Every internal `.md` link resolves |
| `docs-stale` | No references to renamed or removed surfaces |

`docs-codes` and `docs-stale` earn their place: a design this size drifts, and
both caught real inconsistencies during the audit — a status code referenced
but never catalogued, and endpoints that survived a rename in one document but
not another.

## The one-paragraph version

A single process runs an event loop on one thread. Market data, signals, fills,
timers, and operator commands all enter that loop as events, in timestamp
order, and are appended to a log. Bots are sandboxed Rhai scripts that consume
events and emit *target positions* — never orders. Targets are scaled by each
bot's capital sleeve, checked against per-bot and portfolio-level risk limits,
and only then converted to orders and routed to a venue. Swapping the clock and
the broker turns the same program into a backtester, a paper trader, or a live
trader, with no change to bot code.

## Design principles

1. **One risk gate, structurally unavoidable** — bots cannot place orders
2. **Same code, three modes** — backtest / paper / live differ by clock + broker
3. **Deterministic single-threaded core** — replayable, async only at I/O edges
4. **Commands and signals are events** — replay reproduces manual intervention
5. **Append-only log; state is a projection** — restart replays, then reconciles
6. **Rigid core, pluggable edges** — plugins touch the world, the core enforces
7. **Write indicators once** — the live struct is wrapped for research SQL

## Prior version

v1 is archived at tag `archive/v0` and on `origin/feat/quant-trading-system`.
Retrieve any of it with `git show archive/v0:<path>`. See [../PLAN.md](../PLAN.md)
for what's worth salvaging and why the rest is being discarded.
