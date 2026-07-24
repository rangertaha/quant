# Multi-feed / multi-venue concurrency (task #35)

> **Forward pointer:** the dataflow engine
> ([dataflow-engine/plan.md](dataflow-engine/plan.md)) has since built a
> deterministic multi-source **frontier merge** plus live service reconcile
> (`src/dataflow/frontier.rs`); it is the forward design for this problem. This
> document still describes the real gap in the LEGACY `server/runner.rs` path
> (line references have drifted with refactors).

**Status:** tracked, not scheduled. Large, money-path-critical — deferred here
with a concrete plan rather than crammed. Owner: `src/server/runner.rs`,
`src/server/main.rs` wiring, `src/plugins/egress/broker/`.

## What works today

- **Multiple process plugins (bots)** run concurrently: N bots share one feed via
  the `Supervisor`, each with its own sleeve (`runner.rs` `drive_bar` fans one bar
  to every bot; tests at `runner.rs` `three_bots_run_concurrently_with_distinct_sleeves`).
- **Multiple signal-source ingress plugins** are supported
  (`sources: Vec<Box<dyn SignalSource>>`, `runner::run`).
- The **egress `BrokerRouter`** can already hold many venues (`router.register`).

## What is single today (the gap)

1. **Data-source ingress is single and instrument-hardcoded.** `runner::run` takes
   one `symbol: Symbol` / `tf: Timeframe` and spawns exactly one
   `stream_trades_resilient(Venue::Coinbase, &feed_symbol, tx)`
   (`runner.rs:754-761`). `last_price` and the aggregation buffer are single.
2. **`serve` rejects a multi-instrument fleet** (`main.rs:1199-1218`): if the bots
   span >1 instrument it errors out, because only the first instrument would get a
   feed and a signal reaction would size a bot on the wrong instrument's price.
3. **The L1 quote feed is single** (`main.rs:1228-1334`): one
   `stream_quotes_resilient(Coinbase, &quote_symbol, …)` for the first instrument,
   feeding one `/quote` cache + alert evaluation.
4. **The broker is registered single** (`runner.rs:696-699`): only
   `Coinbase -> PaperBroker`. A bot pinned to another venue has no broker to route
   to.
5. **The run artifact is per-symbol** (`LiveRecorder::new(store, &symbol, tf, …)`,
   `runner.rs:705-708`) — one equity/fills stream per session.

## Why it is money-path-critical

The core risk is **misrouting**: a fill or a mark applied to the wrong
instrument/venue is a real money bug (wrong position, wrong equity, wrong gate
decision). Any change here must keep three invariants:

- A bar for instrument X only ever drives bots pinned to X.
- An order from a bot pinned to (venue V, symbol S) is routed to V's broker and
  filled at S's price — never another feed's last price.
- The event-store money path stays coherent per instrument across restarts.

## Plan (staged, each stage independently shippable + gated)

### Stage 1 — model the fleet as a set of instruments
- Introduce `Instrument { venue: Venue, symbol: Symbol, tf: Timeframe }` (or reuse
  the bot's existing instrument fields) and have `serve` compute the **distinct
  set** of instruments across the fleet (it already collects+dedups symbols at
  `main.rs:1207-1209`; extend to the full (venue,symbol,tf) key).
- Keep the single-instrument guard **as a fallback** but flip it: allow N
  instruments, only error if an instrument names a venue with no available feed
  adapter (fail loud on an unroutable instrument, not on plurality).

### Stage 2 — multi-feed ingestion in `runner::run`
- Change `run` to take `instruments: Vec<Instrument>` instead of `symbol`/`tf`.
- Spawn **one `stream_trades_resilient` per distinct (venue, symbol)**, all funneling
  `Tick`s into a single `mpsc` channel **tagged with the instrument** (wrap the tick
  or send `(Instrument, Tick)`).
- Make `last_price` and the aggregation buffer **per-instrument**
  (`HashMap<Instrument, …>`). On each tick, aggregate within that instrument's
  buffer and, on a closed bar, call `drive_bar` for **only the bots pinned to that
  instrument** (the `Supervisor` already keys bots by instrument).
- Reuse the paper dual-buffer pruning (already landed) per instrument.

### Stage 3 — per-venue broker registration
- In `run`, register a broker for **each venue present in the fleet**
  (`router.register(venue, broker_for(venue))`) instead of hardcoding Coinbase.
  Paper mode registers a `PaperBroker` per venue; live mode (Phase 5, gated)
  registers the real broker per venue.
- Gate ordering enforced by the router: an order's venue must have a registered
  broker or the order is rejected with a clear code (`LIVE.NOT_WIRED` exists).
- **The load-balancing / smart-order-routing layer this stage feeds is already
  BUILT** (`src/engine/routing.rs`, `[routing]` config; commits 497be64 +
  928905a): once brokers are registered per venue here, an operator's `[routing]`
  route across those venues activates automatically (today it fails over to the
  single Coinbase broker). best-price's real per-venue quotes come from Stage 4.
  See [[smart-order-routing]].

### Stage 4 — per-instrument L1 quote feeds (`main.rs`)
- Spawn one `stream_quotes_resilient` per distinct (venue, symbol), each writing the
  `/quote` cache keyed by uppercased symbol (already the key) and feeding alert
  evaluation. Alert eval is already symbol-scoped, so this is fan-out only.

### Stage 5 — run artifacts per instrument
- Either one `LiveRecorder` per instrument (N artifacts, simplest, matches the
  per-symbol model) or a multi-series artifact. Prefer **per-instrument recorders**
  first: no artifact-schema change, and the dashboard already lists runs.
- Event-store money path: `record_money_path` already carries the order's symbol;
  confirm the projection keys positions by symbol (it does) so a multi-instrument
  log replays coherently. No schema change expected.

### Stage 6 — remove the guard, document, load-test
- Drop the `main.rs` single-instrument error, update `docs/operate/` +
  `docs/reference/status-codes.md`, and add an integration test driving two
  instruments through one `serve` with interleaved ticks, asserting no
  cross-instrument routing.

### Stage 0 (config prerequisite) — instance-keyed plugin config
Multiple instances of one plugin type (two Coinbase feeds, two InfluxDB sinks)
need config keyed by **instance**, not type. Extend the config layer:
- Key overrides + `conf.d` by `<type>` (singleton, backward-compatible) or
  `<type>.<instance>` (named instance). The `ConfigStore`, the form, and
  `GET/PUT /plugins/{name}/override` (all built for the single-instance case,
  commit 140f0cd) extend by **resolving the schema from the type** (strip the
  `.instance` suffix → `descriptor(type)`) while keying storage by the full
  instance key. `quant plugin config coinbase.backup` already takes a free-form
  name — it becomes the instance key.
- Then serve enumerates configured instance keys per type and instantiates one
  plugin each (stages 1-3 above). Decided (2026-07-22) to do instance-keying HERE,
  as part of #35, rather than ahead of the runtime that consumes it. See
  [[config-overrides-surrealdb]].

## Test strategy
- Unit: per-instrument aggregation isolation (a tick on X never advances Y's
  buffer); routing (an order from a Y-bot hits Y's broker at Y's price).
- Integration: two-instrument fleet, interleaved feeds, assert equity/fills are
  attributed to the correct instrument and the event log replays coherently.
- Regression: a single-instrument fleet behaves byte-identically to today.

## Sequencing
Stages 1-2 are the bulk and unlock the rest. 3-5 are mechanical fan-out once the
tick is instrument-tagged. Do 6 last. Estimated multi-session; each stage lands
green on its own.
