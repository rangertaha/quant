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
| **Lightweight Charts**, not TradingView Trading Terminal | Apache-2.0 vs licensed; TT still needs a separate datafeed; its Broker API is order-centric, which fits awkwardly onto a target-centric engine. | — |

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