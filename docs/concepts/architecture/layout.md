# Architecture — Layout

> Part of the [architecture](index.md) section. See the [docs index](../../index.md).

## Layout

Start as **one crate with modules**. v1's 24 crates were the disease, not the
cure — split a module out when compile time or genuine reuse demands it, not
before.

What exists today (`‡` marks designed-but-absent):

```
src/
  core/         no dependencies — the vocabulary everything else speaks
    types.rs      Price, Quantity, Symbol, Bar, Venue, Timeframe
    event.rs      Event enum (Bar, Fill, Signal), total ordering, Tick, Side
    error.rs      Error + exit-code mapping
    signal.rs     SignalValue, SignalSource port, SignalBook (M7)
    status.rs     Severity + severity_of(code) — the alerting policy
    ports.rs    ‡ no shared ports module — each port lives with its user
    secret.rs   ‡ the Secret newtype is in server/secrets.rs

  store/        event store (SQLite ∣ PostgreSQL): append-only log, projections
  data/         Parquet catalog, DataFusion query, indicators, udwf, signals
  plugins/      the pluggable adapters, grouped by data direction, each behind a port:
    ingress/     data IN
      data_source/   coinbase, kraken, binance, massive (REST/ws); source (DataSource, for_venue); stream_trades (live-feed dispatcher)
      signal_source/ HTTP + ws + channel + webhook sources, publish bookkeeping (M7)
    egress/      data OUT
      broker/        coinbase (HMAC live broker) — implements the engine::broker port
      notifier/      Notifier, severity-routed; webhook sink (M7)
    process/     transform
      strategy/      the Strategy trait and the built-in sma_cross
  backtest/     the backtest run loop, metrics, parity

  engine/       the fixed core
    clock.rs      TestClock | LiveClock
    broker.rs     Broker trait, Simulated/Paper/Scaled, BrokerRouter
    allocator.rs  targets → sleeve-scaled targets
    sizer.rs      targets → orders (net, delta, buying power, round, deadband)
    risk/         the gate: mandatory prelude + plugin checks
    portfolio.rs  positions, P&L
    loop.rs     ‡ the loop lives in backtest/ and inline in main.rs/server/
    execution/  ‡ not a module — see below
    recovery.rs ‡ no replay-on-startup, no instance lock

  script/       Rhai host API, bot runtime, sandbox limits
  server/       axum control plane, supervisor, runner, commands, secrets, jobs/, docs
  cli/          pure CLI logic lifted out of main.rs (arg parsing, formatting, parity replay)
  main.rs       the quant binary
  tui.rs        the full-screen terminal monitor
```

`engine/` was previously one box holding seven responsibilities — the shape
that let v1's `quant-api` end up depending on seven crates. Each file above has
one job.

> **The `execution/` privacy trick is not implemented.** The design calls for
> `pub(in crate::engine::execution) struct Executor` so that a second call site
> reaching `Broker::submit` is a *compile* error. Today `Broker` is a public
> trait and `submit` is called directly from `main.rs` and `server/runner.rs`.
> Both call sites do route through the risk gate, so the invariant holds by
> convention — but convention is exactly what failed in v1, where the gate
> existed and guarded nothing. Restoring the privacy boundary is open work.

### The dependency rule

**Dependencies point inward. `core` depends on nothing.**

```mermaid
flowchart RL
    CLI["cli · server"] --> ENG["engine · script"]
    ENG --> IO["store · data · plugins"]
    IO --> CORE["core"]
```

| Layer | May import | May **not** import |
|---|---|---|
| `core` | nothing (std + serde only) | everything else |
| `store` `data` `plugins` | `core` (plus the `Broker` port, for a broker adapter) | `engine` internals, `server`, `cli` |
| `engine` `script` | `core`, `store`, `data` | `plugins`, `server`, `cli` |
| `server` `cli` | anything | — |

Two consequences worth stating, because they are the ones that decay first:

- **The adapters import only ports, never the engine's internals.** A
  `data_source` or `strategy` knows nothing of the loop, risk, or sleeves. The
  one inward reference is a `broker` adapter implementing the `Broker` *port* —
  which lives in `engine::broker` — so `plugins::broker` imports that trait and
  nothing else of the engine. If a data-source or strategy module ever needs an
  engine type, the port is wrong.
- **`engine` never imports `plugins`.** It holds `Box<dyn Broker>`, not
  `CoinbaseBroker`. This is what lets `SimulatedBroker` substitute cleanly, and
  it is the whole basis of backtest/live parity.

v1 stated no rule and produced a CLI that reached fifteen crates. The rule here
holds today — `engine` does not import `plugins` — but **by inspection, not by a
check**. The intended guard is a test that greps the module tree and fails CI on
a violation:

```rust
#[test]  // designed, not yet written
fn dependencies_point_inward() {
    assert_no_import("src/core",   &["crate::engine", "crate::store", "crate::plugins"]);
    assert_no_import("src/plugins/ingress/data_source", &["crate::engine", "crate::script"]);
    assert_no_import("src/engine", &["crate::plugins", "crate::server", "crate::cli"]);
}
```

Until it exists, this is the same kind of aspirational rule that decayed in v1 —
worth writing precisely *because* an unenforced boundary is only a comment.

### When to split into crates

Not yet. Split a module into its own crate when **one** of these is true, and
say which in the commit:

- Compile time is measurably hurting the edit-test loop
- Something outside this repo genuinely needs to depend on it
- It needs a different release cadence or license

"It feels cleaner" is not on the list. That is the reasoning that produced
twenty-four crates and ~3k lines of working code.

See **[extending.md](../../build/guide/extending.md)** for what to touch when adding a venue,
indicator, risk check, job, notifier, or signal source.

## A note on traits and timing

v1 defined `MarketData` with two implementors, and the MCP one was never
called — the trait existed to have a second implementor rather than because two
callers needed to vary. Write the Coinbase adapter concretely, add a second
venue, and let the trait shape fall out of what the two genuinely share. Venues
differ in pagination, timeframe menus, symbol formats, tick sizes, and auth in
ways that are hard to guess in advance.

This document was written before the code, so several sections above still
describe the guess rather than the result. The list below is the standing
difference; it should shrink, not grow.
