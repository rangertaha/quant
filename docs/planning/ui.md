# Dashboard (retired) & desktop app

> **Status: the static-HTML dashboard was RETIRED** in favour of the Tauri
> desktop app — the current, active plan is
> [desktop-app-plan.md](desktop-app-plan.md). The design below is kept only for
> the run-artifact + chart principles it records (one screen renders backtest /
> paper / live), which the desktop app reuses; the standalone static-HTML build
> is not happening. See [roadmap.md](roadmap.md).

A single-page dashboard served as static files by the same axum process.
Charts via [Lightweight Charts](https://www.tradingview.com/lightweight-charts/)
(Apache-2.0). No separate service, no licensing process, no build step required.

## The property that makes this cheap

Every run — backtest, paper, or live — writes identically-shaped artifacts
(`trades.parquet`, `equity.parquet`, `metrics.json`). So **one dashboard renders
all three modes.** Reviewing a backtest and watching live trading are the same
screen pointed at a different run id.

```mermaid
flowchart LR
    BT["backtest run"] --> ART["run artifacts<br/>trades · equity · metrics"]
    PP["paper run"] --> ART
    LV["live session"] --> ART
    ART --> UI["one dashboard"]
    SSE["/events SSE"] -.->|live only| UI
```

That falls out of the storage decision in [storage.md](../concepts/data/storage.md) — it is not
extra work.

## Layout

```
+---------------------------------------------------------------+
|  quant        [ BTC-USD 1h ]      equity $10,432   +2.4%   [!] |
+------------------------------------------+--------------------+
|                                          |  BOTS              |
|   candlestick chart                      |  btc_sma  RUNNING  |
|   + fill markers (buy/sell arrows)       |    sleeve 40% ·61% |
|   + position avg-price line              |    P&L +$212       |
|   + bot target overlay                   |  eth_mr   PAUSED   |
|                                          |  manual   RUNNING  |
+------------------------------------------+--------------------+
|   equity curve / drawdown                |  RISK              |
+------------------------------------------+  BTC 24% /30%      |
|   ORDERS · FILLS · EVENTS  (tabs)        |  daily P&L -0.8%   |
|                                          |  RECONCILE  ok 3s  |
+------------------------------------------+--------------------+
```

## Chart layer

Lightweight Charts covers what a trading view needs:

| Need | Mechanism |
|---|---|
| OHLC | Candlestick series |
| Trade entries/exits | Series markers (arrows at fill price/time) |
| Position average price | Price line |
| Risk limits | Price lines at collar bounds |
| Equity / drawdown | Second chart, time scale synced to the first |
| Indicators | Additional line series from the same values the bot sees |

Indicator values come from the engine, not recomputed in JS. Recomputing in
the browser would create a third implementation of every indicator — after the
incremental struct and the DataFusion UDWF — and the whole point of wrapping
one implementation twice was to avoid exactly that divergence.

> Pin the Lightweight Charts version and check the series-creation API against
> it — the v4→v5 transition changed how series are added, and examples online
> mix the two.

## Data it needs

Mostly endpoints already specified in [api.md](../interfaces/api/index.md), plus two:

```
GET /bars       ?instrument=&tf=&from=&to=     OHLC from the Parquet catalog
GET /runs                                       list runs, any mode
GET /runs/:id                                   metrics + config + meta
GET /runs/:id/trades                            fills for chart markers
GET /runs/:id/equity                            equity curve
```

Live mode additionally subscribes to `/events` (SSE) and applies updates
incrementally — the same stream that feeds every other consumer.

**The dashboard uses only the public API.** No privileged endpoints, no direct
database access. If the dashboard can show it, the CLI can query it, which
keeps the API honest by dogfooding.

## Controls

Read-first. Every mutation goes through the command envelope, exactly as the
CLI does — the UI is another client, not a special case.

| Control | Sends |
|---|---|
| Pause / resume bot | `POST /commands {action:"pause", select:{bots:[…]}}` |
| Flatten bot | `POST /commands {action:"flatten", select:{bots:[…]}}` |
| **Flatten all** | `{action:"flatten", select:{all:true}, atomic:true}` |
| Kill switch | `{action:"kill_switch"}` |
| Adjust parameter | `{action:"set", …}` |

Two rules for anything that trades:

- **Destructive actions preview first.** `dry_run: true`, show which bots match
  and what notional would close, then confirm. The API already supports it.
- **Kill switch and flatten-all are always reachable**, never behind a menu.
  They are the controls you need while panicking.

Discretionary order entry, if wanted, goes through the `manual` operator bot —
same allocator, same risk gate. See [api.md](../interfaces/api/commands.md#manual-trading-the-operator-is-a-bot).

## Reconciliation panel

Small, and the most important thing on the screen. Shows internal (event-derived)
position, venue-reported position, sync age, and the in-sync flag.

A dashboard displaying one position number is lying to you during precisely the
incident where you need the truth. On `VENUE.RECONCILE_MISMATCH` this panel goes
red and new orders are already halted by the engine.

## Implementation notes

- **Static files served by axum** — one process, consistent with zero required
  services.
- **Keep the frontend small.** Vanilla JS or Preact over a heavy framework; the
  interesting logic is in Rust, and a build pipeline is operational surface for
  a single-user tool.
- **Auth reuses the API token.** The dashboard is a client; it gets no bypass.
- **Degrade honestly.** If SSE drops, show a stale-data banner rather than a
  frozen chart that looks live. Silent staleness is worse than a visible gap.

## Desktop app (Tauri)

The same frontend, packaged natively with [Tauri](https://tauri.app). The web
dashboard and the desktop app share one codebase; Tauri adds native capabilities
a browser tab cannot provide.

### The engine is never inside the app

**A trading engine must outlive the window.** If the engine ran inside the
desktop process, closing the laptop would abandon open positions. So:

```mermaid
flowchart TB
    subgraph desktop["Tauri app — always a CLIENT"]
        UI["dashboard<br/>(same frontend as browser)"]
        TRAY["system tray"]
        NOTIF["native notifications"]
        KR["OS keyring"]
    end

    subgraph remote["remote mode"]
        VPS["quant-server<br/>on VPS · 24/7"]
    end

    subgraph local["local mode"]
        SIDE["quant-server sidecar<br/>spawned + supervised"]
    end

    UI -->|"HTTP + SSE"| VPS
    UI -->|"HTTP + SSE"| SIDE
    KR -.->|SecretStore| SIDE
```

| Mode | Engine runs | For |
|---|---|---|
| **Remote** | On a VPS, 24/7 | Live trading. The app attaches and detaches freely. |
| **Local** | Sidecar process the app spawns | Research, backtests, bot development |

In both modes the app speaks the same HTTP API. Local mode differs only in
*who started the server* — the app supervises a bundled `quant` binary as a
Tauri sidecar. **No special-cased in-process path**, so there is no second code
path to keep in sync and no configuration where closing a window abandons a
position.

Local mode must still leave the sidecar running (or refuse to exit) while any
bot holds a position. Quitting with open positions prompts: flatten, detach and
leave running, or cancel.

### What Tauri adds

| Capability | Why it matters here |
|---|---|
| **Native notifications** | OS-level alert when `RISK.DAILY_LOSS_HALT`, `VENUE.RECONCILE_MISMATCH`, or a bot enters `FAILED`. A browser tab you closed notifies nobody. |
| **System tray** | Bot count, aggregate P&L, connection state at a glance — and **flatten-all one click away, always**. |
| **OS keyring** | Backs the `Keyring` variant of `SecretStore` (Keychain / Credential Manager / Secret Service) instead of a 0600 file. |
| **Auto-update** | Ships fixes without a manual install — with the caveat below. |
| **Mobile (Tauri v2)** | A phone that can flatten and check state. Monitoring and the kill switch, not bot authoring. |

### Rules

- **Never required.** The engine, CLI, and API must be fully usable with the app
  never installed. It is a view, not a dependency.
- **CLI parity.** Anything doable in the app is doable via `quant cmd`. If a
  capability exists only in the GUI, it cannot be scripted, scheduled, or used
  over SSH during an incident.
- **Never auto-update the engine under live positions.** The app may update
  itself freely; updating a remote `quant-server` is an explicit, gated action
  that checks for open positions first.
- **Same auth.** The app holds an API token like any other client. No bypass,
  no privileged local channel.

## Later: Trading Terminal inside the Tauri app (M10)

Deferred, but worth capturing while the reasoning is fresh. The desktop app is
the one place Trading Terminal earns its complexity, because chart-driven
discretionary order entry is a desktop activity — you are sitting in front of it
with a mouse.

**What we already have that makes this cheap:** the
[`Broker` conformance suite](../operate/testing.md#the-broker-conformance-suite) is derived
from TradingView's `IBrokerTerminal` spec. So by the time this is built, our
`Broker` port already satisfies the contract their interface expects —
discovery of pre-existing orders, executions distinct from orders, every
`OrderStatus` reachable, partial fills as multiple executions. The adapter
becomes a translation layer rather than a redesign.

### The mapping

| TradingView | quant |
|---|---|
| `Position` (net) | Aggregate position per instrument |
| `individualPositions()` | Per-bot shadow books — set `supportPositionNetting` |
| `PlacedOrder` | `Order` (our FIX-derived state machine) |
| `Execution` | `Fill` |
| `placeOrder()` | `set_target` on the **operator bot** — never a direct broker call |
| `cancelOrder()` | `POST /commands {action:"cancel_order"}` |
| `closePosition()` | `POST /commands {action:"flatten", select:{…}}` |
| `symbolInfo()` | `GET /instruments` |
| `ordersHistory()` | `GET /orders?status=terminal` |
| host callbacks | The `/events` SSE stream |

Order status maps directly: `New`/`PendingNew` → `Placing`, `Accepted` and
`PartiallyFilled` → `Working`, then `Filled` / `Cancelled` / `Rejected`.

### The one thing to decide deliberately

TradingView's Broker API is **order-centric** (`placeOrder({symbol, side, qty,
type})`); this engine is **target-centric**. A naive implementation would be a
second route to the broker — the exact defect v1 had.

The resolution is the operator-as-bot pattern already in
[api.md](../interfaces/api/commands.md#manual-trading-the-operator-is-a-bot): `placeOrder` becomes a
target on the `manual` bot and flows through allocator → sizer → risk gate.

**The consequence you must accept: the risk gate can reject an order you placed
by hand on the chart.** That is correct, and TradingView models it natively —
`rejected` is a valid `OrderStatus`, and our rejection carries a domain code and
context so the UI can show *why*. But it means the chart is a client of your
risk gate, not a direct line to the exchange.

### Gates before starting

- **Trading Terminal is licensed**, not open source — application to TradingView
  required. Lightweight Charts (M8) stays the default; this is additive.
- **A datafeed implementation is also needed** — the Broker API covers trading
  only. Charts come from the Parquet catalog via `GET /bars`.
- **Depends on M5 + M8** — server, auth, and the shared frontend.

Sequence it read-only first: datafeed, then `positions`/`orders`/`executions`
with host callbacks. That is a live chart of the running system with **no new
order paths**. Add `placeOrder` last, once the rejection UX is right.

## Why not TradingView Trading Terminal *by default*

Considered and rejected. It is licensed rather than open source (application
required), covers trading only — charts still need a separate datafeed
implementation — and its Broker API is **order-centric** (`placeOrder({symbol,
side, qty, type})`), which fits awkwardly onto a target-centric engine where
nothing places orders directly.

It could have been made to work: `placeOrder` would route through the `manual`
operator bot, and risk rejections would surface as `OrderStatus.Rejected`. The
mapping was clean. But it earns its complexity only if chart-driven
discretionary order entry is a priority — and that is the one capability this
architecture deliberately makes secondary.

Lightweight Charts gives the visibility that actually matters here — seeing
fills on real bars, equity, drawdown, and reconciliation state — at a fraction
of the surface and with no licensing dependency.
