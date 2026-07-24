# quant — documentation

![Top-level architecture: one API over ingress, process and egress; a shared secret store; one database per concern.](diagrams/00-architecture.svg)

*The system at a glance — start here, then drill into any block. One API fronts
**ingress** (feeds in), **process** (the decision pipeline), and **egress**
(orders/alerts out); secrets are shared; each stage is backed by its own store
(market data · analysis · orders). Every block below has its own diagram and
description.*

> **Status: M0–M5 built, M6 in dry-run, M7 partial.** These documents began as a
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

## Architecture by block

The system is the [top-level diagram](diagrams/00-architecture.svg) above. Start
from a block, open its zoom, then read the docs behind it. Each block drills down
to its components.

| Block | What it does | Zoom | Reference |
|---|---|---|---|
| **API** | one façade over every stage — REST · Sockets | [00](diagrams/00-architecture.svg) | [interfaces/api](interfaces/api/) |
| **Ingress** | feeds in — `DataSource` / `SignalSource` adapters → bars, quotes, books, signals | [08](diagrams/08-ingress.svg) | **[ingress components](concepts/architecture/ingress.md)** · [market-data-levels](planning/market-data-levels.md) |
| **Process** | the decision pipeline — bots → allocator → sizer → risk | [16](diagrams/16-process-pipeline.svg) | **[process components](concepts/architecture/process.md)** |
| **Egress** | orders/alerts out — `Broker` / `Notifier` ports; fills return | [17](diagrams/17-broker-port.svg) | **[egress components](concepts/architecture/egress.md)** |
| **Secrets** | shared `SecretStore` — names in config, values `0600`/keyring | — | [operate/config](operate/config.md) |
| **Market Data store** | Parquet catalogue + DataFusion over a pluggable object store | [10](diagrams/10-market-data-db.svg) | **[stores components](concepts/architecture/stores.md)** |
| **Analysis store** | *(partly built)* SurrealDB — entities · relations · news · config · secrets built; RAG planned | [11](diagrams/11-analysis-db.svg) | [stores components](concepts/architecture/stores.md) |
| **Orders store** | append-only event store (SQLite \| PostgreSQL) → projections | [12](diagrams/12-orders-db.svg) | [stores components](concepts/architecture/stores.md) |
| **Desktop UI** | a consumer, not a stage — registry-driven TradingView-style client over the API | [18](diagrams/18-ui-registries.svg) · [19](diagrams/19-ui-shell.svg) | [ui architecture](concepts/architecture/ui.md) · [ui components](concepts/architecture/ui-components.md) |

## Documentation map

The docs are grouped into five scopes — **concepts** (how it's designed),
**build** (writing and extending bots), **interfaces** (the CLI and HTTP
surfaces), **operate** (running it safely), and **reference** (lookup) — plus
**planning** for where it's going. Each is marked **● built** · **◐ mixed** ·
**○ design** — read that mark before trusting a signature. Split areas have an
`index.md` overview plus the component files listed beside them. Architecture
diagrams live in [diagrams/](diagrams/).

**Shortest path in:** [quickstart](build/guide/quickstart.md) →
[architecture](concepts/architecture/index.md) → [bots](build/bots/index.md). Everything else
is reference you reach for when you need it.

**concepts/** — how the system is designed

| Area | Covers | |
|---|---|---|
| [concepts/architecture/](concepts/architecture/index.md) | [event-loop](concepts/architecture/event-loop.md) · [pipeline](concepts/architecture/pipeline.md) · [parity](concepts/architecture/parity.md) · [ports](concepts/architecture/ports.md) · [recovery](concepts/architecture/recovery.md) · [layout](concepts/architecture/layout.md) · [divergences](concepts/architecture/divergences.md) | ◐ |
| [concepts/data/backtest.md](concepts/data/backtest.md) | Fill model, portfolio backtest, validation, metrics | ● |
| [concepts/data/storage.md](concepts/data/storage.md) | Parquet + SQLite + DataFusion, event sourcing | ● |

**build/** — write and extend bots

| Area | Covers | |
|---|---|---|
| [build/guide/quickstart.md](build/guide/quickstart.md) | Clone → backfill → backtest, with real output | ● |
| [build/bots/](build/bots/index.md) | anatomy (index) · [sleeves](build/bots/sleeves.md) · [netting](build/bots/netting.md) · [signals](build/bots/signals.md) · [commands](build/bots/commands.md) · [lifecycle](build/bots/lifecycle.md) | ◐ |
| [build/guide/extending.md](build/guide/extending.md) | Recipes: adding a venue, indicator, risk check, job | ◐ |

**interfaces/** — the CLI and HTTP surfaces

| Area | Covers | |
|---|---|---|
| [interfaces/cli/](interfaces/cli/index.md) | [ladder](interfaces/cli/ladder.md) · [commands](interfaces/cli/commands.md) · [ux](interfaces/cli/ux.md) · [exit-codes](interfaces/cli/exit-codes.md) | ◐ |
| [interfaces/api/](interfaces/api/index.md) | [routes](interfaces/api/routes.md) · [commands](interfaces/api/commands.md) · [plugins](interfaces/api/plugins.md) | ◐ |

**operate/** — run it safely

| Area | Covers | |
|---|---|---|
| [operate/security.md](operate/security.md) | Credentials, arming gates, risk tiers, the kill switch | ◐ |
| [operate/testing.md](operate/testing.md) | Coverage policy, the invariant catalogue, mutation testing | ◐ |
| [operate/config.md](operate/config.md) | Config/data locations, first run | ○ |

**reference/** — lookup

| Area | Covers | |
|---|---|---|
| [reference/status-codes.md](reference/status-codes.md) | Bot lifecycle FSM and the status-code catalogue | ◐ |
| [reference/rust.md](reference/rust.md) | Guided tour of the Rust patterns this design uses | ● |

**planning/** — where it's going — [planning/](planning/roadmap.md)

| Area | Covers | |
|---|---|---|
| [planning/roadmap.md](planning/roadmap.md) | M0–M11, done-criteria, and where each milestone stands | ● |
| [planning/completion.md](planning/completion.md) | The active completion roadmap — converge → control surface → cutover → operator-gated money boundary | ● |
| [planning/backend-plan.md](planning/backend-plan.md) | Forward plan for the API / backend / CLI surfaces — the built-but-unwired backlog, phased | ◐ |
| [planning/training.md](planning/training.md) | Model-driven bots: train as a job, serve as a signal | ○ |
| [planning/ui.md](planning/ui.md) | Dashboard + Tauri desktop app (post-M5) | ○ |
| [planning/desktop-app-plan.md](planning/desktop-app-plan.md) | The Tauri desktop client — phased plan | ○ |
| [planning/data-platform.md](planning/data-platform.md) | Heterogeneous dimensional storage — InfluxDB model, per-shape stores, entity resolution | ○ |
| [planning/dataflow-engine/](planning/dataflow-engine/plan.md) | The typed live-DAG microkernel refactor — one Event bus, plugin nodes, reconcile-from-DB, live mutation, frontier merge; 12 diagrams. Kernel + no-money pipeline built | ◐ |
| [planning/console/](planning/console/plan.md) | Operator console — the [plan](planning/console/plan.md) (forward), the i3-copied [tiling spec](planning/console/tiling.md) (keys/scripting/security), and [research + widget data sources](planning/console/design.md). User builds their own UI from widgets; base console built, tiling on hold | ◐ |
| [planning/multi-asset.md](planning/multi-asset.md) | Multi-asset domain model — Crypto/Forex/Futures/Options; phased | ○ |
| [planning/market-data-levels.md](planning/market-data-levels.md) | L1/L2/L3 market data — model built, Coinbase L1 live; phased | ◐ |
| [planning/prediction-markets.md](planning/prediction-markets.md) | Kalshi + Polymarket (US/Intl) venues — Kalshi book engine built; phased | ◐ |
| [planning/arbitrage.md](planning/arbitrage.md) | Arbitrage strategies — cross-venue/triangular/basis; synchronized feeds + multi-leg execution; phased | ○ |
| [planning/decentralized-exchanges.md](planning/decentralized-exchanges.md) | DEX support — AMM pools + on-chain CLOBs; on-chain settlement/signing; phased | ○ |

● built — describes code that exists.
◐ mixed — partly built; the document flags which parts are not.
○ design — specifies something with no implementation yet.

What exists today, concretely: the catalogue and DataFusion query layer, the
backtest engine and its metrics, Rhai bots, incremental indicators wrapped as
SQL window functions, the sizer and both risk tiers, paper trading on a live
Coinbase **or Binance** feed (`quant paper --venue` picks the source, and
`data_source::stream_trades` maps the venue to its websocket), backtest/live decision
parity, the supervisor and control plane with a full-screen `quant tui` terminal
operator view over it — and a Coinbase live broker that is fully disarmed. M7 added point-in-time
signals wired into the live loop (subscribe/publish from bots, the one-bar
visibility lag, plus an `on_signal` immediate path), external HTTP signal
sources loaded from conf.d TOML, two more venues behind the `DataSource` port —
Kraken (batch candles only) and Binance (batch klines plus a live trade feed;
the first *pure* data provider, wired for backfill and never as a broker),
severity-routed notifiers, jobs (`backfill`/`verify`/`reconcile`/`backtest`/`sweep`/`compare`/`parity` via
`POST /jobs`, the `backtest` job recording a dashboard-renderable run artifact),
and all three signal transports — an HTTP poller (`--signal-source`), a websocket
(`--ws-signal-source`), and a webhook received at `POST /signals/:name`
(`--webhook-signal`).

Built since then: a `config.toml` plus a pluggable object store (local · S3 · GCS);
the durable event log wired into `serve` (append + verified replay-on-boot behind
`[state].enabled`); a **SurrealDB analysis store** — runtime config overrides,
at-rest-encrypted secrets, an RSS/Atom **news** feed with sentiment, and an
**entity/profile database** (groups · people · places · things · assets) with a
runtime meta-schema and typed relationships; **multi-user auth** with RBAC and
YubiKey 2FA on safety-critical operations; Prometheus `/metrics`; smart order
routing across venues; **Polymarket** wired for paper trading with gated,
vector-verified EIP-712 order signing; and the first stages of the
**[dataflow engine](planning/dataflow-engine/plan.md)** — a typed live-DAG
microkernel (`src/dataflow/`): one InfluxDB-shaped Event, plugin nodes
(compiled and directory-loaded Rhai), reconcile-from-the-entity-DB, live
mutation via SurrealDB live queries, and a deterministic multi-source frontier
merge. What still does not exist is **live order submission**: every broker
either stays disarmed (Coinbase) or signs but deliberately refuses to send
pending operator sandbox validation (Polymarket).

The full plan, including the v1 post-mortem that motivates these choices, is
in [../PLAN.md](../PLAN.md).

## Keeping these documents honest

`make docs-check` runs four checks, and CI runs them too:

| Check | Verifies |
|---|---|
| `docs-fences` | Every ` ``` ` fence is closed |
| `docs-codes` | Every referenced `NAMESPACE.CODE` exists in [status-codes.md](reference/status-codes.md) |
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
