# quant — documentation

> **Status: M0–M5 built, M6 in dry-run.** These documents began as a
> specification written before the code. Much of it now exists; some of it
> still does not. **Every document is marked below with which it is** — read
> that column before trusting a signature or a command.
>
> This distinction is deliberate. The previous version's README described a
> working backtester that in fact ran on generated sine waves. Docs claim
> nothing until the code earns it.

## What this is

A plugin-centric, event-driven trading system in Rust. Trading bots are Rhai
scripts submitted to a long-running server. One process, zero required
services.

## Start here

New to the project? **[quickstart.md](quickstart.md)** takes you from a clone to
a backtest on real data in five commands. Then read in the order below.

## Read in this order

| Document | Covers | Status |
|---|---|---|
| [quickstart.md](quickstart.md) | Clone → backfill → backtest, with real output | ● built |
| [architecture.md](architecture.md) | Core design, invariants, the event loop, plugin ports | ◐ mixed |
| [bots.md](bots.md) | Writing bots: the Rhai API, sleeves, signals, commands | ◐ mixed |
| [storage.md](storage.md) | Parquet + SQLite + DataFusion, and why the split | ● built |
| [api.md](api.md) | HTTP control plane: submission, commands, jobs | ◐ mixed |
| [cli.md](cli.md) | CLI surface, UX conventions, exit codes | ◐ mixed |
| [config.md](config.md) | Config/data locations, first-run, plugin config loading | ○ design |
| [backtest.md](backtest.md) | Fill model, portfolio backtest, validation, metrics | ● built |
| [status-codes.md](status-codes.md) | Bot lifecycle FSM and the status code catalogue | ◐ mixed |
| [security.md](security.md) | API keys, credentials, risk tiers, the kill switch | ◐ mixed |
| [ui.md](ui.md) | Dashboard + Tauri desktop app, Lightweight Charts (post-M5) | ○ design |
| [roadmap.md](roadmap.md) | Build order and what "done" means per milestone | ● current |
| [testing.md](testing.md) | Coverage policy, the invariant catalogue, mutation testing | ◐ mixed |
| [extending.md](extending.md) | Recipes: adding a venue, indicator, risk check, job… | ◐ mixed |
| [rust.md](rust.md) | Guided tour of the Rust patterns this design uses | ● built |

● built — describes code that exists.
◐ mixed — partly built; the document flags which parts are not.
○ design — specifies something with no implementation yet.

What exists today, concretely: the catalogue and DataFusion query layer, the
backtest engine and its metrics, Rhai bots, incremental indicators wrapped as
SQL window functions, the sizer and both risk tiers, paper trading on a live
Coinbase feed, backtest/live decision parity, the supervisor and control plane,
and a Coinbase live broker that is fully disarmed. What does not: config files,
the event log wired into any runnable command, jobs, the UI, and live order
submission.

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

**All four compare documents to each other, never to `src/`.** That is exactly
how these documents drifted from the code while CI stayed green: a signature
can be internally consistent, correctly linked, and still describe a trait that
no longer exists. The status column above is a manual stand-in for the check
that would catch it.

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
