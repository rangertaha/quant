# Quant — v2 Architecture Plan

> A plugin-centric, event-driven trading system in Rust. Bots are Rhai scripts
> submitted to a long-running server. One process, zero required services.

## Context

- **Problem / need:** v1 grew to 24 crates and ~3k lines of real logic without
  ever producing an honest backtest. `quant backtest` ran on generated sine
  waves (`100 + 20*sin(i/8)`) and ignored the real candles that `quant ingest`
  had written to the store. Strategy orders bypassed the risk engine entirely —
  `Engine::evaluate` only ever saw LLM proposals — and sizing was reimplemented
  at four call sites.
- **Trigger:** the abstractions were built before anything worked end to end,
  so nothing forced them to be honest.
- **Desired outcome:** a system where backtest, paper, and live are the same
  program with a different clock and broker, where every order structurally
  passes through one risk gate, and where new venues/indicators/bots are
  plugins rather than architecture changes.

## Goals

- [ ] Real Coinbase candles on disk, queryable, gap-verified
- [ ] Event-driven backtest on that real data with fees + slippage
- [ ] A bot written in Rhai that runs **unchanged** in backtest, paper, and live
- [ ] Every order passes the risk gate — no second path exists
- [ ] Multiple bots in one process with capital sleeves and portfolio-level risk
- [ ] `quant compare <live-run> <backtest-run>` shows realized vs expected slippage
- [ ] Crash → restart → state rebuilt from event log → reconciled with venue

## Non-Goals

- Multi-venue at launch (Coinbase spot only; the second venue defines the trait)
- Sub-millisecond latency (bar-based strategies; ~100ms tolerance)
- Distributed anything — one process, one box
- LLM agent (deferred; it plugs in as a signal source later)
- Equities, futures, perps, prediction markets
- A web UI *at launch* (arrives at M8, after live trading works)

## Constraints & Assumptions

- Single operator, single account, headless VPS deployment
- Must restart unattended (rules out interactive secret unlock)
- Rust stable, no C toolchain dependency where avoidable
- Historical data volume is small (years of hourly bars = megabytes)
- Order volume is low (hundreds/day) — durability matters, throughput doesn't

## Core Principles

These are the invariants. Everything else is negotiable.

1. **One risk gate, structurally unavoidable.** A bot expresses a *target
   position*; it cannot place an order. Sizing, sleeve scaling, and risk checks
   are downstream and cannot be bypassed.
2. **Same code, three modes.** Backtest / paper / live differ only in the
   `Clock` and the `Broker` impl. Any shortcut that makes one mode special is a
   place where live silently diverges from what was validated.
3. **Deterministic single-threaded core.** One event loop, defined order,
   replayable. Async lives only at I/O edges and feeds the loop over channels.
4. **Commands and signals are events.** Anything that influences a decision
   enters the same loop and lands in the same log — so replay reproduces
   manual interventions too.
5. **Append-only event log; state is a projection.** Restart replays the log,
   then reconciles against the venue. No trusted in-memory state.
6. **Rigid core, pluggable edges.** Things that touch the outside world are
   plugins. Things that enforce invariants are not.
7. **Write indicators once.** The incremental struct is the source of truth;
   the DataFusion UDWF wraps it. Research and live are provably the same math.

## Architecture

```
              +-- DataSource --+     +--- Broker ---+     +- SignalSource -+
              | coinbase       |     | simulated    |     | funding_rate   |
              | (kraken later) |     | coinbase     |     | fear_greed     |
              +-------+--------+     +------+-------+     +-------+--------+
                      |                     |                     |
        +-------------v---------------------v---------------------v---------+
        |                          FIXED CORE                               |
        |  event loop · clock · order state machine · risk gate             |
        |  allocator · portfolio accounting · event log                     |
        +--+-----------+-----------+-----------+-----------+----------------+
           |           |           |           |           |
      Indicator    Bot (rhai)   Job type   Notifier   SecretStore
      ema/rsi/..   *.rhai      backfill/   telegram/  env/file/
                               backtest    discord    keyring
```

**Plugin ports (traits):** `DataSource`, `Broker`, `SignalSource`, `Indicator`,
`Job`, `Notifier`, `RiskCheck`, `SecretStore`, `ControlTransport`.

**Never pluggable:** the event loop, the clock, the order state machine, the
risk *gate* (individual checks are a plugin list; the gate is not), portfolio
accounting, the event log.

Registration is compile-time via `inventory` — a plugin self-registers where
it's defined, no central match statement, full type safety, no ABI problem.

### The event loop

```rust
enum Event {
    Bar(Bar),
    Tick(Tick),
    Signal(SignalValue),
    Fill(Fill),
    Timer(TimerId),
    Command(BotCommand),
}

// deterministic: one thread, defined order, replayable
for event in source {            // history OR live feed OR merged with signals
    log.append(&event);                              // 1. DURABLE FIRST
    data.handle(&event);
    for bot in bots_in_id_order(&mut bots) {         // 2. fixed iteration order
        bot.on_event(&event);                        //    -> targets
    }
    allocator.scale(&mut targets);                   // 3. sleeve bounds
    let mut orders = sizer.plan(&targets, &state);   // 4. TARGET -> ORDER
    risk.evaluate(&mut orders, &mut provisional);    // 5. the gate
    log.append_orders(&orders).fsync();              // 6. DURABLE BEFORE DISPATCH
    exec.dispatch(&orders);                          // 7. only now touch the venue
}
```

### Storage

| Data | Store | Why |
|---|---|---|
| Historical bars | Parquet | Immutable, bulk-scanned, compresses well |
| Signal history | Parquet | Same shape; required or bots are unbacktestable |
| Event log | SQLite (append-only) | Durability under crash; fsync per txn |
| Open orders, positions, bot state | SQLite | Mutable, transactional, point lookups |
| Archived terminal orders/fills | Parquet | Immutable once terminal |
| **Query layer over all of it** | **DataFusion** | One SQL surface, joins across sources |

The join that justifies DataFusion — execution quality, i.e. why a live bot
underperformed its backtest:

```sql
SELECT f.bot_id, AVG((f.fill_px - b.close)/b.close) AS slippage
FROM fills f JOIN bars b
  ON b.symbol = f.symbol AND b.ts_close = ceil(f.ts, '1h')   -- ts_close, not bucket start
GROUP BY f.bot_id
```

Point-in-time correctness: every signal carries `ts_event` (what it refers to)
and `ts_available` (when it could have been known). Backtests filter on
`ts_available`. Getting this wrong produces excellent backtests and no live
performance.

### The bot model

```rhai
fn config() {
    #{
        instrument: "BTC-USD",          // resolves to a venue via deploy config
        timeframe:  "1h",
        indicators: #{ fast: ema(12), slow: ema(26), rsi: rsi(14) },
        subscribe:  ["funding_rate", "regime"],
    }
}

fn on_bar(ctx) {
    if ctx.signal("regime") == "risk_off" { ctx.target(0.0); return; }
    if ctx.fast > ctx.slow && ctx.rsi < 70 { ctx.target(1.0) }
    else if ctx.fast < ctx.slow           { ctx.target(0.0) }
}

fn on_command(ctx, cmd) {           // optional
    if cmd.name == "half" { ctx.target(ctx.current_target() * 0.5) }
}
```

- `target(x)` = fraction of **this bot's sleeve**, not total equity.
- A script cannot place an order, size a position, name a broker, see other
  bots, or touch network/disk/secrets. A bad script is a bad trade, never a
  blown account — which is what makes accepting submissions defensible.
- Bot-to-bot signals: publish at end of bar, consume next bar (one-bar lag).
  Cycles rejected at submission.

**Capital sleeves** — the problem multiple bots forces:

```toml
[bots.btc_sma]    script = "btc_sma.rhai"  instrument = "BTC-USD@coinbase"  allocation = 0.4
[bots.eth_mr]     script = "eth_mr.rhai"   instrument = "ETH-USD@coinbase"  allocation = 0.3
[bots.experiment] script = "exp.rhai"      instrument = "BTC-USD@coinbase"  allocation = 0.1
```

**Two risk tiers**, because per-bot limits don't compose:

```
bot:    max 1 order/sec · max 50% of sleeve in one instrument
GLOBAL: max 30% of TOTAL equity in one instrument
        max 5% daily loss -> flatten all, halt
        kill switch (flatten always permitted, even when engaged)
```

### Control plane — HTTP (axum)

Reads are REST; mutations are commands.

```
GET  /bots                        list + status
GET  /bots/:name                  detail, P&L, positions
GET  /bots/:name/logs
GET  /jobs/:id                    status, progress, result
GET  /events                      SSE stream (from the in-process bus)

POST /bots      {name, script, config}     submit — validate, compile, start
POST /jobs      {type, params}             backfill | verify | backtest | sweep
POST /commands  {action, select, ...}      ALL mutations
```

```json
POST /commands
{
  "action": "flatten",
  "select": { "all": true },
  "reason": "manual — volatility spike",
  "idempotency_key": "01J8X...",
  "atomic": true,
  "dry_run": false
}
```

- **Selectors**, not bare lists: `{bots:[..]} | {all:true} | {tags:[..]} | {venue:..} | {status:..}`
- **Per-item results**, `207 Multi-Status` on mixed outcomes. A blanket 200
  hiding a failed flatten is the worst outcome.
- **Idempotency keys** — a timeout on `flatten` must be safely retryable.
- **`dry_run`** — show which bots match and what notional would close.
- `flatten` is exposure-reducing and works even with the kill switch engaged.

Transport is a plugin (`ControlTransport`) over a transport-agnostic envelope,
so nng/gRPC/Unix-socket can be added later without touching handlers.

Read surface: `/account`, `/positions`, `/orders`, `/fills`, `/trades`, `/pnl`,
`/performance`, `/instruments`, `/venues`, `/reconcile`. Positions and balances
always return **both** the internal (event-derived) and venue-reported values
with a sync timestamp — a single number lies during the incident where truth
matters.

**Manual trading: the operator is a bot.** A `POST /orders` endpoint would be a
second route to the broker, and second routes bypass risk — the v1 mistake. A
`kind = "operator"` bot with no script takes targets from the API and flows
through the identical allocator → risk → router pipeline, inheriting sleeve
bounds, every risk check, P&L attribution, audit, and the kill switch.

**Plugin config is settings + secret-marked fields**, driven by a schema each
plugin declares (`FieldSpec { kind, required, default, apply }`). `Secret`
fields route to the `SecretStore`, never round-trip through `GET`, and surface
as fingerprints. `apply: Live | Reconnect | Restart` tells the server whether
to hot-apply or cycle the adapter. Disabling a plugin bots depend on is refused
(`PLUGIN.IN_USE`) unless forced, which flattens them first.

**CLI**: nouns mirror API routes (`/bots` ↔ `quant bot`, `/commands` ↔
`quant ctl`). Three shapes, each deliberate — management nests by noun
(`quant backfill`, `quant bot logs`, `quant ctl pause`); the promotion
ladder stays flat (`quant validate|backtest|foretest|paper|live <script>`) so
`quant live` is unmistakable; emergency commands are flat and never prompt
(`quant flatten --all`, `quant kill`, `quant panic`) because hesitation is the
larger risk. Exit codes map to status namespaces (10 validation, 20 risk,
30 venue, 40 live gate) so scripts branch on *why*. `quant live` always
confirms and `--yes` does not suppress it.

**Status codes** are namespaced stable strings (`RISK.GLOBAL_CONCENTRATION`)
carrying severity, retryability, and halt policy as metadata — so alerting is a
lookup rather than a regex, and the audit log is queryable. Bots, jobs, and
orders each have an explicit state machine. See `docs/status-codes.md`.

### Validation at submit

Compile the script, check config against schema, verify requested data exists,
check venue capabilities (timeframe supported? instrument tradeable? tick size?),
verify subscribed signals exist with enough history to backtest, reject
publish/subscribe cycles. All answerable *before* the bot ever sees a bar.

### Secrets

`SecretStore` plugin; default `File` (0600) or `Env`. Unattended restart rules
out interactive unlock, which caps what encryption-at-rest buys on one box.

Controls that actually matter, in order:
1. **Venue-side scoping** — trade-only keys, no withdrawal, IP allowlist. Worth
   more than every other measure combined.
2. **Scripts never see secrets** — no binding is registered, so no path exists.
3. **`Secret` newtype** redacting on `Debug`/`Display`/`Serialize` — most leaks
   are a stray log line.
4. Separate keys for paper and live.

Managed over the API for **rotation without restart** — `POST /secrets` (set),
`GET /secrets` (names + metadata only), `DELETE`, `POST /secrets/:name/test`
(verify against the venue before arming live).

**Write-only: values can never be read back.** A read endpoint turns any auth
weakness into total compromise.

Consequence: **API authentication becomes an M5 blocker.** An unauthenticated
control plane that manages credentials is a credential endpoint. Bootstrap
token comes from file/env (never the API); refuse to bind `0.0.0.0` without
TLS; never log `/secrets` request bodies; audit rotations without values.

## The server is optional

**No command requires a running server.** The server is a deployment mode for
24/7 trading, not a dependency.

Discovery reuses the instance lock that already exists to stop two engines
racing one account — no separate daemon detection to get wrong:

| Command class | No engine running | Engine running |
|---|---|---|
| `backtest` `foretest` `validate` `research` `backfill` `data` | embedded, always | still embedded (run-scoped DB) |
| reads (`bot list`, `account`, `run`, `events`) | `state.db` read-only | queries the engine |
| `ctl *` `flatten` `kill` | `✗ no engine running` | sends the command |
| `paper` `live` | embedded, foreground (warns) | `LIVE.INSTANCE_LOCKED` |

Research never contends with a live engine: run-scoped databases, no lock.

## Configuration

Platform conventions via the `directories` crate, differing by user vs system:

| | Linux user | Linux system | Windows user |
|---|---|---|---|
| Config | `~/.config/quant` | `/etc/quant` | `%APPDATA%\quant` |
| Data | `~/.local/share/quant` | `/var/lib/quant` | `%LOCALAPPDATA%\quant` |
| State | `~/.local/state/quant` | `/var/lib/quant` | `%LOCALAPPDATA%\quant` |

Selection: `--config` > `$QUANT_CONFIG_DIR` > `euid == 0` → system > user.
`euid` rather than "does `/etc/quant` exist", because a systemd unit running as
a non-root `quant` user still needs system paths — set explicitly in the unit
rather than inferred from a directory's existence.

**First run creates everything and continues** — missing config is an expected
state, not an error. Generated with every option commented, `0700` on config
and state, `0600` on secrets, and live trading off (`kill_switch = true`,
`dry_run = true`). No secrets in `config.toml`; it holds secret *names*, values
come from the `SecretStore`.

**Plugin configs load at startup** from `conf.d/<name>.toml` drop-ins: enumerate
via `inventory` → load → validate against the declared `FieldSpec` → resolve
`Secret` fields by name from the store → apply defaults → construct. Validation
is **total before construction**, so startup reports every config error at once
rather than one per restart. Unknown fields are an error, not ignored. Disabled
plugins are still validated. Connectivity tests set `health` but never block
startup — a venue being down must not stop the engine managing open positions.

**Precedence:** flag > env > user config > system config > default, merged
per-key. **Safety settings ratchet one way only** — a user config may tighten a
risk limit or set `kill_switch = true`, never loosen. Otherwise system-wide
policy is advisory.

See `docs/config.md`.

## Layout

Start as **one crate with modules.** v1's 24 crates were the disease, not the
cure. Split a module into a crate when compile time or genuine reuse demands
it — not before.

```
src/
  core/        types, Event, ports (traits), Secret
  data/        Parquet catalog, DataFusion, indicators (incremental + UDWF)
  venues/      coinbase: REST, websocket, HMAC, broker
  engine/      event loop, clock, allocator, risk, portfolio, execution
  script/      Rhai host API, bot runtime
  store/       SQLite event log + projections
  server/      axum control plane, supervisor, job runner
  cli/         quant binary
```

Likely first split: `venues/` once there's a second one.

## Core Types

```rust
pub trait Clock: Send + Sync { fn now_ns(&self) -> u64; }   // TestClock | LiveClock

pub trait Indicator: Send { fn update(&mut self, v: f64) -> Option<f64>;
                            fn reset(&mut self); fn is_converged(&self) -> bool; }

#[async_trait] pub trait DataSource: Send + Sync {
    fn venue(&self) -> Venue;
    fn capabilities(&self) -> VenueCapabilities;
    async fn candles(&self, s: &Symbol, tf: Timeframe, r: TimeRange) -> Result<Vec<Bar>>;
    async fn subscribe(&self, s: &Symbol) -> Result<BoxStream<'static, MarketEvent>>;
}

#[async_trait] pub trait Broker: Send + Sync {
    fn venue(&self) -> Venue;
    async fn submit(&self, o: &Order) -> Result<VenueOrderId>;
    async fn cancel(&self, id: &VenueOrderId) -> Result<()>;
    async fn positions(&self) -> Result<Vec<Position>>;
    async fn balances(&self) -> Result<Vec<Balance>>;       // incl. amount on hold
    async fn open_orders(&self) -> Result<Vec<VenueOrder>>; // reconcile orders FIRST
    async fn cancel_all(&self, i: &InstrumentId) -> Result<()>;
}

pub trait RiskCheck: Send + Sync {
    fn applies(&self, reducing: bool) -> bool;   // exemptions are COMPUTED, not named
    fn check(&self, o: &Order, s: &ProvisionalState) -> Verdict;
}
```

- Fixed-point `Price`/`Quantity` with per-instrument precision — never floats
  for money.
- Typed IDs: `BotId`, `InstrumentId`, `ClientOrderId`, `VenueOrderId`. The
  client/venue split is what makes retries idempotent.
- FIX-style order state machine: `New → PendingNew → Accepted → PartiallyFilled
  → Filled | Canceled | Rejected | Expired`. Decades of edge cases, free.
- Nanosecond `u64` timestamps, UTC.

## Approach — build order

Deliberately front-loads the end-to-end path. **M1 is the milestone v1 never
reached**, and it comes before any server, plugin registry, or scripting.

1. **M0 — Data.** Coinbase REST → Parquet. `quant backfill` / `quant backfill status|verify`.
   Idempotent, incremental, gap detection. DataFusion queries it.
2. **M1 — Honest backtest.** Event loop, `TestClock`, one *hardcoded Rust*
   strategy, `SimulatedBroker`, real fees + slippage, metrics + tearsheet.
   `quant backtest`. **Gate: results come from real BTC data or this milestone
   is not done.**
3. **M2 — Rhai.** Same backtest, strategy now a script. Proves the host API and
   `target()` semantics. Assert UDWF output == incremental output on real bars.
4. **M3 — Risk, sleeves, log.** Allocator, both risk tiers, SQLite event log,
   state as projection, restart replay.
5. **M4 — Live feed + paper.** Websocket, `LiveClock`, `PaperBroker`, tick→bar
   aggregation. `quant paper` on the *same script* from M2.
6. **M5 — Server.** axum, supervisor, multiple bots, `/commands`, jobs. Bots
   loaded from a watched directory first; `POST /bots` after.
7. **M6 — Live.** Coinbase broker (HMAC), reconciliation on startup, gated:
   kill switch + explicit enable + dry-run default + size multiplier.
8. **M7 — Signals & plugins.** `SignalSource`, signal history recording,
   second venue (which defines the real `DataSource` shape), notifiers.
9. **M8 — Dashboard.** Single-page UI served by the same axum process, charts
   via **Lightweight Charts** (Apache-2.0). Because every run writes
   identically-shaped artifacts, **one dashboard renders backtest, paper, and
   live** — differing only by run id. Public API only; adds `GET /bars`,
   `GET /runs/*`.
10. **M9 — Desktop app (Tauri).** Same Lightweight Charts frontend packaged
    natively. **Always a client, never the engine** — a trading engine must
    outlive the window, so closing the app can never abandon a position. Remote
    mode attaches to a VPS `quant-server`; local mode supervises a bundled
    sidecar. Adds native notifications, a system tray with flatten-all always
    reachable, and OS keyring backing for `SecretStore`. CLI parity is
    mandatory — anything GUI-only cannot be scripted or used over SSH during an
    incident.

**Rejected:** TradingView Trading Terminal. Licensed rather than open source,
requires a separate datafeed implementation anyway, and its Broker API is
order-centric (`placeOrder`) which fits awkwardly onto a target-centric engine.
It earns its complexity only for chart-driven discretionary order entry — the
one capability this design deliberately makes secondary.

## Existing Code to Reuse

From v1 (`git show archive/v0:...` — everything is pushed to origin):

| v1 path | Value |
|---|---|
| `crates/quant-data/src/lib.rs` | Coinbase REST + websocket + HMAC + tick→bar aggregation — the real integration work, hardest to regenerate |
| `crates/quant-backtest/src/lib.rs` | Target-position sim with signed positions, entry tracking, flip handling — correct and non-trivial |
| `crates/quant-ta/src/lib.rs` | Incremental indicator trait shape — becomes the UDWF source of truth |
| `crates/quant-dag/src/lib.rs` | Topo sort + cycle detection — reuse for signal graph validation |
| `crates/quant-core/src/lib.rs` | `OrderSize::{Base,Quote}` + `base_units(price)` — a real bug class, caught |

## Risks & Open Questions

- **Risk: rebuilding the platform instead of the product.** v1's failure mode.
  Mitigation: M1 gate — a real backtest on real data before any server,
  registry, or scripting infrastructure.
- **Risk: silent backtest/live divergence.** Mitigation: same script from M2
  runs at M4 and M6 unchanged; `quant compare` on every promotion; UDWF vs
  incremental equality asserted in tests.
- **Risk: lookahead bias via signals.** Mitigation: `ts_available` filtering,
  enforced in the merge, not by convention.
- **Risk: durable tail loss on crash.** Mitigation: SQLite fsync per event
  before acting on it; never batch-buffer order events.
- **Open: hot-replace semantics.** Current answer — reject `POST /bots` on an
  existing name; `DELETE?flatten=true` then create. Revisit only if it chafes.
- **Open: parameter changes with warmed state.** Re-warm from the Parquet
  catalog is correct; confirm the cost is acceptable at M3.
- **Open: does the LLM agent return?** If so, as a `SignalSource`, never as an
  order path.

## Verification

- [ ] Build/lint: `cargo build && cargo clippy -- -D warnings && cargo fmt --check`
- [ ] Tests: `verify-parity` — same script, same ticks, **identical target
      sequence** in live and replay (a byte-diff, not a statistic)
- [ ] Tests: snapshot == replay-from-genesis, asserted before any truncation
- [ ] Tests: `Broker::submit` unreachable outside `engine::execution` (privacy
      error at compile time, CI grep as backstop)
- [ ] Tests: indicator UDWF output == incremental output over real bars, exact
      bit-equality, generic over the whole plugin registry;
      order state machine rejects illegal transitions; risk gate rejects
      over-limit orders; event-log replay reproduces final state exactly
- [ ] Manual: `quant backfill BTC-USD --from 2023-01-01 && quant backfill verify`
- [ ] Manual: `quant backtest strategies/btc_sma.rhai --from 2023-01-01` on **real** data
- [ ] Manual: same script under `quant paper`, then `quant compare` — slippage
      within tolerance of backtest assumption
- [ ] Manual: kill -9 mid-session → restart → positions match venue

## Rollout / Follow-ups

- v1 archived: all commits pushed to `origin/feat/quant-trading-system`;
  tag `archive/v0` before wiping so `git show archive/v0:<path>` still works
- Extract `quant-data`'s Coinbase client to a scratch file before the wipe
- Deferred: second venue, execution algos (TWAP/VWAP), LLM agent as signal
  source, web UI, nng/gRPC transports, WASM bots, walk-forward automation
