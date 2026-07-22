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
## Key decisions

This section records **what was decided and why**. The descriptions live in
`docs/` — each fact has one home, so a rename does not have to be made twice.

| Decision | Rationale | Detail |
|---|---|---|
| Bots emit **target positions**, never orders | Makes the risk gate unbypassable by construction rather than convention. v1's gate only ever saw LLM proposals while every strategy order went straight to a broker. | [bots.md](docs/build/bots/index.md) |
| **Single-threaded deterministic core**, async only at I/O edges | Replayability. Independently scheduled engines on a work-stealing runtime make interleaving nondeterministic and live bugs unfalsifiable. | [architecture.md](docs/concepts/architecture/index.md#threading) |
| Backtest / paper / live differ **only by clock + broker** | Any mode-specific path is where live silently diverges from what was validated. Live-only knobs (`size_multiplier`, `dry_run`) are brokers, not flags. | [architecture.md](docs/concepts/architecture/parity.md#backtest--paper--live-parity) |
| **Commands and signals are events** | Replay reproduces manual intervention. A side channel mutating state breaks reproducibility invisibly. | [architecture.md](docs/concepts/architecture/event-loop.md#the-event-loop) |
| **Append-only log; state is a projection** | Crash-only recovery with no trusted in-memory bookkeeping. Reconciliation results are themselves events, or replay is not exact. | [storage.md](docs/concepts/data/storage.md) |
| **Parquet for bars, SQLite for state, DataFusion over both** | Orders are OLTP (mutable, transactional, point lookups); bars are OLAP. One store cannot serve both well. DataFusion is the query layer, not a store. | [storage.md](docs/concepts/data/storage.md#why-not-one-store) |
| Indicators **written once**, wrapped as a DataFusion UDWF via blanket impl | A second implementation is inexpressible, so research and live are the same arithmetic by construction rather than by test. | [bots.md](docs/build/bots/sleeves.md#indicators) |
| **Rhai**, not Lua or Python | Pure Rust (no C toolchain), sandboxed by default, operation limits and timeouts built in — a runaway loop must not stall the event loop while positions are open. | [bots.md](docs/build/bots/index.md) |
| **The server is optional** | Discovery reuses the instance lock that already prevents two engines racing one account. No command requires a daemon. | [cli.md](docs/interfaces/cli/commands.md#the-server-is-optional) |
| Flat verbs for the ladder, nouns for management | `quant live` must be unmistakable; emergency commands must be short. | [cli.md](docs/interfaces/cli/index.md#structure) |
| **HTTP/axum** for the control plane, not nng/NATS | A monitoring UI eventually needs it; `curl` matters most when things are wrong; pure Rust; the hot path never touches a socket. | [api.md](docs/interfaces/api/index.md) |
| **One crate with modules**, dependencies pointing inward | v1's 24 crates were the disease. Splitting is justified by compile time or external reuse, not by feeling cleaner. | [architecture.md](docs/concepts/architecture/layout.md#layout) |
| **Lightweight Charts**, not TradingView Trading Terminal | Apache-2.0 vs licensed; TT still needs a separate datafeed; its Broker API is order-centric, which fits awkwardly onto a target-centric engine. | [ui.md](docs/planning/ui.md) |

## Corrections from the design audit

Three independent adversarial reviews of the first draft. The findings that
changed the architecture, kept here because the *reasoning* is the valuable
part:

- **Bar timestamps.** Venues key candles by bucket *start*, so a `ts <= now`
  guard admitted a full future bar — a Sharpe-4 backtest that every downstream
  gate would have passed, and that `quant compare` would have blamed on
  slippage. Bars now carry `ts_open` and `ts_close`; the event time is
  `ts_close`.
- **Durability ordering.** The loop dispatched orders and *then* logged. A crash
  between the two leaves a live order with no record. Log and fsync first.
- **The missing sizer.** The loop went allocator → risk with nothing between.
  Netting, delta-vs-position, buying power, rounding, deadband and min-notional
  had no home; six separate findings were consequences.
- **Named exemptions.** `flatten` was exempt from the gate *by name* — but under
  netting, flattening a short-notional bot buys, so the carve-out could increase
  exposure during a kill-switch event. Exemptions are now computed from the
  post-netting delta.
- **An empty gate is not a gate.** `RiskCheck` was a plugin, and plugins are
  disableable, so `disable_plugin` on the concentration check silently emptied
  it. A compiled-in mandatory prelude now cannot be removed.
- **Books advance on fills, not intent.** The spot clamp otherwise manufactured
  P&L on shorts that were never filled — and a promotion gate reading per-bot
  Sharpe would have sized up a track record made of clamp artifacts.

Full detail in the documents linked above.

### Corrections from the improvement loop

A later multi-pass adversarial review of the built system. Same discipline, same
reason for keeping them: the *reasoning* generalizes.

- **Fill timing is a mode difference, not a bug — but it must be priced, not
  hidden.** Real-time paper/live act on the just-closed bar at ~its close (there
  is no future bar to wait for); the backtest defers to the next bar's open (the
  first price not used to decide). This stays inside "clock + broker" — the
  reference price the broker is handed encodes the timing — and *decisions* stay
  identical (`verify-parity` is timing-independent). The consequence is
  deliberate: `quant compare` reports the close→next-open move as slippage. See
  [parity.md](docs/concepts/architecture/parity.md#fill-timing-by-mode).
- **A documented invariant that nothing enforces is not an invariant.** The risk
  gate's `Reduce` verdict was documented "never raise a size, never flip sign"
  but no code checked it, so a buggy plugin check could put an up-sized or
  sign-flipped order past a prelude that only ever saw the original size —
  re-introducing sizing into the gate, the exact thing principle 1 forbids. The
  gate now rejects a malformed reduction (`RISK.INVALID_REDUCE`).
- **"Built and tested" is not "wired."** Bot-to-bot signals — publish/subscribe,
  the one-bar lag, and `SignalGraph` cycle rejection — were fully implemented and
  unit-tested, but `quant serve` never registered a bot's publications, so the
  whole feature was silently inert in production (publications dropped,
  subscriptions read `()`, cycles never checked). Wiring must be tested at the
  seam it lives in, not only in the unit that owns the logic.
- **Money-path config that skips validation can silently disable a safety.** A
  bad `--equity` fell through `try_from(x).unwrap_or(default)` to the default or
  to a non-positive value; at `equity <= 0` the daily-loss and concentration
  checks short-circuit to `Allow`, so a fat-fingered starting balance ran a live
  session with two gate checks off. Every starting-balance input is now validated
  through one shared function.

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
- [ ] Coverage: **100% line+branch on `core/` and `engine/`** (the money paths),
      tiered floors elsewhere, enforced in CI and never allowed to decrease.
      Uncovered lines carry `// COVERAGE: <reason>`. See docs/operate/testing.md.
- [ ] Broker conformance: **every** `Broker` impl passes the same 21-case suite —
      simulated, paper and live alike. If the simulator passes a case a venue
      fails, the backtests model a broker that does not exist. A venue without a
      recorded pass cannot be enabled for live trading.
- [ ] Mutation: **zero surviving mutants** in `engine/risk/`, `engine/sizer.rs`,
      `engine/portfolio.rs`. 100% coverage with surviving mutants in the risk
      gate is worse than an honest 80% — it produces confidence, not caution.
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
- Deferred: execution algos (TWAP/VWAP), LLM agent as signal
  source, web UI, nng/gRPC transports, WASM bots, walk-forward automation

### Backlog — brokers

Each implements the `Broker` port. The first non-Coinbase one is what forces
the port to be honest; the rest should then be additive.

| Broker | Notes |
|---|---|
| Coinbase | **Done (M6, dry-run)** — HMAC signing + arming gates; real submission deliberately unbuilt |
| Kraken | Spot crypto. Closest shape to Coinbase, so the cheapest second venue |
| Binance | Spot crypto, largest venue; region-gated, needs a base-URL switch |
| Kalshi | **Event contracts, not spot.** Positions are yes/no contracts settling at 0 or 1 — a target in `[-1, 1]` does not obviously map onto them. Resolve that before implementing |
| Polymarket | Event contracts, on-chain settlement. Adds a wallet/signing path no other broker needs |
| Robinhood | Equities + crypto. No official trading API; assess whether a supported path exists at all |
| eToro | Social/CFD. API access is partner-gated — check availability before scheduling |
| Uphold | Multi-asset. Simple REST, but confirm it exposes the order types the sizer emits |

Two of these are not merely "another venue": **Kalshi and Polymarket are
event-contract venues**, and the target-centric engine assumes a continuous
position. That mapping is a design question, not an adapter — it belongs in a
plan of its own rather than being discovered mid-implementation.

### Backlog — data source plugins

| Source | Notes |
|---|---|
| Polygon.io | Equities/options/crypto aggregates + historical. Would exercise `DataSource` against a non-venue provider — data with no broker attached |
| Massive | Confirm which service this is and what it offers before scoping |

A data provider that is not also a broker is the useful test of the
`DataSource`/`Broker` split: today Coinbase implements both, which lets the two
ports blur together without anything failing.
