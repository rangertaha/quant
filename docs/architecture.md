# Architecture

> **Status: mixed.** The principles here hold and the module boundaries are
> real, but many signatures below are still the *designed* shape rather than
> the built one. Divergences are flagged inline with a blockquote; the largest
> are collected under [Where the code differs](#where-the-code-differs).
> See [index.md](index.md).

## Contents

- [The shape](#the-shape) · [Threading](#threading) — the runtime model
- [The event loop](#the-event-loop) · [The pipeline: target → order](#the-pipeline-target--order) — how a bar becomes an order
- [Backtest / paper / live parity](#backtest--paper--live-parity) — one core, three modes
- [Plugin ports](#plugin-ports) · [BrokerRouter](#brokerrouter--many-brokers-one-engine) · [Deliberately not pluggable](#deliberately-not-pluggable) — the edges
- [Core types](#core-types) · [Crash-only](#crash-only) — data and recovery
- [Layout](#layout) · [The dependency rule](#the-dependency-rule) — where code lives, and what may import what
- [Where the code differs](#where-the-code-differs) — the standing gap between this document and `src/`

## The shape

```mermaid
flowchart TB
    subgraph edges["PLUGINS — touch the outside world"]
        DS["DataSource<br/>coinbase"]
        BR["Broker<br/>simulated · coinbase"]
        SS["SignalSource<br/>funding_rate · fear_greed"]
        IND["Indicator<br/>ema · rsi"]
        BOT["Bot<br/>*.rhai"]
        JOB["Job<br/>backfill · backtest"]
        NOT["Notifier<br/>telegram"]
        SEC["SecretStore<br/>env · file · keyring"]
    end

    subgraph core["FIXED CORE — enforces invariants"]
        EL["event loop · clock"]
        OSM["order state machine"]
        ALLOC["allocator"]
        RISK["risk gate"]
        PORT["portfolio accounting"]
        LOG["event log"]
    end

    DS --> EL
    SS --> EL
    IND --> EL
    BOT --> EL
    EL --> ALLOC --> RISK --> OSM --> BR
    OSM --> PORT --> LOG
    JOB -.-> core
    NOT -.-> core
    SEC -.-> core
```

Everything that touches the outside world is a plugin. Everything that enforces
an invariant is not.

## Threading

A **single-threaded core**. The event loop, all bot logic, the allocator, risk,
and execution dispatch run on one thread in a defined order. Network I/O,
Parquet writes, and venue adapters run on async runtimes and feed the loop over
channels.

```mermaid
flowchart TB
    subgraph async["ASYNC / THREADED — I/O only"]
        WS[websockets]
        REST[REST]
        DB[SQLite]
        PQ[Parquet I/O]
    end
    subgraph single["SINGLE THREAD — deterministic"]
        LOOP["event loop → bots → allocator → risk → exec"]
    end
    WS -->|mpsc| LOOP
    REST -->|mpsc| LOOP
    LOOP -->|mpsc| DB
    LOOP -->|mpsc| PQ
```

This is not a performance compromise, it is the point. A given sequence of
events always produces an identical sequence of orders, so a session can be
replayed bit-for-bit. Independently scheduled components on a work-stealing
runtime would make interleaving nondeterministic, and live bugs would become
unfalsifiable — you could never prove you fixed one.

## The event loop

```rust
enum Event {
    Bar(Bar),
    Tick(Tick),
    Signal(SignalValue),
    Fill(Fill),
    Timer(TimerId),
    Command(BotCommand),
}

for event in source {          // history | live feed | merged with signals
    log.append(&event);                              // 1. DURABLE FIRST
    data.handle(&event);
    for bot in bots_in_id_order(&mut bots) {         // 2. fixed iteration order
        bot.on_event(&event);                        //    -> targets
    }
    allocator.scale(&mut targets);                   // 3. sleeve bounds
    let mut orders = sizer.plan(&targets, &state);   // 4. TARGET -> ORDER  (see below)
    risk.evaluate(&mut orders, &mut provisional);    // 5. the gate
    log.append_orders(&orders).fsync();              // 6. DURABLE BEFORE DISPATCH
    exec.dispatch(&orders);                          // 7. only now touch the venue
}
```

Two orderings in that loop are load-bearing and were wrong in an earlier draft:

- **`log.append` precedes `exec.dispatch`, with an fsync between.** A crash
  between dispatching and logging leaves a live order at the venue with no
  record of it — unrecoverable by replay, and the exact failure
  [storage.md](storage.md) forbids. Orders are logged as intent *before* the
  broker is called; the `ClientOrderId` in that record is what makes recovery
  possible.
- **Bots iterate in a fixed order** (sorted by `BotId`, stable across
  restarts). Iteration order decides which bot hits a rate limit first and
  which publishes a signal first; leaving it to hash order is nondeterminism.

**Commands and signals are events.** An operator pausing a bot enters the same
loop as a market tick and lands in the same log — so replaying a session
reproduces manual interventions too. A side channel that mutates bot state from
another thread would silently break reproducibility.

### Total event order

Nanosecond timestamps collide — a `Bar` and a `Timer` at the bar boundary, a
`Command` arriving in the same nanosecond. "Timestamp order" is therefore not a
total order, and a partial order makes determinism undefinable.

The total order is `(ts_ns, kind_rank, seq)`, applied by the **same merge code
in all three modes**:

```
kind_rank:  Fill(0) < Bar(1) < Signal(2) < Timer(3) < Command(4)
seq:        monotonic, assigned at ingress, persisted in the log
```

`Fill` sorts first so a bot always observes its position before deciding on the
bar that arrives at the same instant.

> Today the enum carries `Fill(0) < Bar(1) < Signal(2)` — the first three ranks,
> the M7 `Signal` variant included. `Timer` and `Command` are not yet events,
> and there is no persisted `seq`.

### Replay is a fold, never a re-execution

Two different reconstruction paths, and conflating them is how a restart fires
historical orders. Positions and P&L are a **fold** over recorded outcome events
— no bot, no broker. Bot and indicator state is **not** re-derived by re-running
the loop; it is loaded from the latest snapshot and warmed forward over recent
bars.

```mermaid
flowchart TB
    subgraph log["append-only event log"]
        direction LR
        E1["Order*"] --- E2["Fill"] --- E3["CommandApplied"] --- E4["BotSnapshot"]
    end
    E2 --> FOLD["fold — pure, no side effects"]
    E3 --> FOLD
    FOLD --> STATE["positions · portfolio · P&L"]
    E4 --> WARM["load snapshot<br/>+ warm forward"]
    WARM --> BOTSTATE["bot & indicator state"]
    STATE -.->|"reconciled against venue on startup"| VENUE["venue truth"]
```

The `Broker` is absent from both paths — in replay the engine is constructed
with `Execution::Replay`, so "replay sent an order" is not a bug to test for; it
is code that does not compile:

```rust
/// TEACHES (Rust): the type system can make a whole category of mistake
/// unreachable. In replay the engine is constructed with no `Broker` at all —
/// not a broker that ignores writes, but `Option::None`. "Replay accidentally
/// sent an order" is then not a bug you test for; it is code that does not
/// compile.
pub enum Execution { Live(Box<dyn Broker>), Replay }
```

Replay folds `Order*`, `Fill`, and `CommandApplied` events into projections. It
**never invokes bots, the allocator, the sizer, risk, or execution.** Without
this rule, restarting after 90 days of logged bars would re-run the pipeline and
emit thousands of historical orders at current prices.

Bot and indicator state is *not* reconstructed by re-running the loop — it is
restored from periodic `BotSnapshot` events and warmed forward. See
[bots.md](bots.md#restart-and-warm-up).

### Target → order: the sizer

The stage between the allocator and the gate, and the one an earlier draft
omitted entirely. Six defects traced back to its absence, because this is where
every conversion from *intent* to *executable order* belongs:

```mermaid
flowchart TB
    T["targets<br/><i>fraction of sleeve, per bot</i>"]
    N["net across bots<br/>+ spot clamp"]
    D["delta vs current venue position"]
    BP["clip to buying power<br/><i>free quote − holds − fee headroom</i>"]
    RD["round to tick / precision<br/><i>toward reducing exposure</i>"]
    MN["min-notional + deadband gate"]
    O["orders"]
    T --> N --> D --> BP --> RD --> MN --> O
```

| Stage | Rule |
|---|---|
| **Net** | One venue order per instrument per tick; offsetting intents cross internally |
| **Spot clamp** | Aggregate target below zero on spot clamps to zero, `RISK.NET_SHORT_CLAMPED` |
| **Delta** | Order size is `target − current`, never `target` |
| **Buying power** | Clip to free quote minus holds minus fee headroom; `RISK.BUYING_POWER_CLIPPED` rather than a venue reject |
| **Rounding** | To tick size and base precision, always *toward* reducing exposure |
| **Deadband** | Emit only if `|delta| > max(band_bps × sleeve, min_notional)`. Without it, equity drift alone generates an order every bar — roughly 9.5%/yr in fees on a flat position |
| **Min notional** | Below the floor, accumulate the shortfall rather than rejecting forever; `RISK.BELOW_MIN_NOTIONAL` (Info) |

`band_bps` is recorded in `meta.json`; `quant compare` refuses runs that differ.

The sizer is **fixed core, not a plugin.** It is where sizing lives, and sizing
being unbypassable is the design's central claim.

## The pipeline: target → order

```mermaid
flowchart LR
    A["<b>bot</b><br/>ctx.target(0.5)<br/><i>intent only</i>"]
    B["<b>allocator</b><br/>× sleeve<br/><i>0.5 × 0.4 equity</i>"]
    C["<b>risk</b><br/>per-bot + global<br/><i>may reject</i>"]
    D["<b>router</b><br/>venue by config<br/><i>bot never names it</i>"]
    E["<b>broker</b><br/>Simulated · Coinbase"]
    A --> B --> C --> D --> E
```

A bot expresses a *target position* and cannot place an order. Sizing, sleeve
scaling, and risk are downstream and unbypassable. This is the single most
important structural property: in v1, `Engine::evaluate` only ever saw LLM
proposals while every strategy order went straight to a broker with sizing
inlined at four separate call sites.

The same path over time, for one bar — note where an intent can quietly become
*nothing* (deadband) or a hard *stop* (risk reject):

```mermaid
sequenceDiagram
    participant Bar
    participant Bot as Bot (Rhai)
    participant Alloc as Allocator
    participant Sizer
    participant Risk as Risk gate
    participant Router as BrokerRouter
    participant Broker

    Bar->>Bot: on_bar(ctx) — indicators + close
    Bot-->>Alloc: target 0.5 (intent, not an order)
    Alloc->>Sizer: 0.5 × sleeve → target notional
    Note over Sizer: net → delta → buying power →<br/>round → deadband → min-notional
    alt delta within deadband
        Sizer-->>Bar: no order — nothing to do
    else order produced
        Sizer->>Risk: Order{venue, symbol, side, qty}
        alt any check rejects
            Risk-->>Bar: Reject (RISK.*) — logged, no order
        else Allow / Reduce
            Risk->>Router: submit(order, reference, ts)
            Router->>Broker: dispatch by order.venue
            Broker-->>Bar: Fill (price, fee)
        end
    end
```

The bot appears once, at the top, and never again — it has no handle on any
participant below it. That is the structural claim made literal: there is no
arrow a script can draw to the broker.

## Backtest / paper / live parity

The three modes differ in exactly two components:

| | Clock | Broker | Event source |
|---|---|---|---|
| Backtest | `TestClock` (event-driven) | `SimulatedBroker` | Parquet replay |
| Paper | `LiveClock` | `PaperBroker` | Live websocket |
| Live | `LiveClock` | `CoinbaseBroker` | Live websocket |

Everything else — bot script, indicators, allocator, sizer, risk, execution
logic, event log schema — is identical. Any shortcut that makes one mode
special becomes a place where live diverges from what was validated.

**Live-only knobs are brokers, not flags.** `size_multiplier` and `dry_run` are
otherwise a third axis of difference, and one that changes which risk branches
fire — a strategy validated at full size and run at 0.1 exercises entirely
different sleeve and concentration paths. Instead they wrap:

```rust
ScaledBroker  { inner: Box<dyn Broker>, multiplier: Decimal }
DryRunBroker  { inner: Box<dyn Broker> }   // logs and acks, never sends
```

The difference stays exactly "clock + broker," and the multiplier is recorded
in `meta.json` so `quant compare` refuses a mismatch.

### Bar construction is the same code in all modes

An earlier draft had backtest reading pre-aggregated Parquet bars while
paper/live built bars locally from the trade websocket. That is a body of
code — bucket boundaries, late and out-of-order ticks, empty bars, reconnect
gaps — running in two of three modes and **exercised by no backtest**. It also
makes the two series genuinely different data:

> The websocket reconnects with a 5s gap at 14:59:56. The locally built 14:00
> bar closes at 61,180 instead of the venue's official 61,204. EMA(26) has
> infinite memory, so the error decays but never resolves — every subsequent
> crossover is displaced. `quant compare` reports the resulting price
> differences as *slippage*, so the paper→live gate passes or fails for the
> wrong reason.

Three rules close it:

**Aggregation is a pure function in the core**, driven by event timestamps
rather than the clock, so it is directly testable and identical everywhere:

```rust
/// TEACHES (Rust): a pure function of its inputs — no clock, no I/O, no `&mut
/// self`. That is what makes it trivially testable and impossible to behave
/// differently in backtest than in live. Purity is a correctness tool here,
/// not a style preference.
pub fn aggregate(ticks: &[Tick], tf: Timeframe) -> Vec<Bar>
```

**The venue's official candle is authoritative for indicator input.** After each
bar closes, the official candle is fetched and compared; divergence beyond
tolerance emits `DATA.BAR_MISMATCH` with the delta. Locally aggregated bars
drive intrabar reaction only — never indicator state. The mismatch rate is
recorded in `metrics.json` so it is separable from slippage.

**Ticks are recorded in live and paper runs**, which enables the parity test
below.

### Verifying parity — `quant verify-parity`

`quant compare` measures *outcomes* (slippage, P&L). It cannot detect the
failure that matters most: the same script making **different decisions** in
backtest than in live. Nothing asserted that property, so principle 2 was
unverifiable — and an unverifiable principle is not a principle.

Every run records a **decision trace**: the ordered `(bar, target)` sequence
each bot produced. Then:

```bash
quant verify-parity <live-run>
```

replays that run's recorded ticks through `TestClock` + `SimulatedBroker` and
**byte-diffs the target sequence** against what the live run produced. A diff,
not a statistic:

```
$ quant verify-parity 2026-07-19T14:22-a3f9

  8,760 bars · 247 decisions
  ✓ bar sequence      identical
  ✗ target sequence   1 divergence

    bar 4,102  2023-06-14T08:00Z
      live      target 1.0
      replay    target 0.0
      cause     ema_fast 61,204.11 vs 61,198.72  (DATA.BAR_MISMATCH at 07:00)
```

This is the test that makes "same code, three modes" a checked property. It
also catches fill-timing divergence — a simulated fill arriving at the next bar
open while a live fill arrives mid-bar changes what `ctx.position()` returns,
and a bot branching on position would double-enter in one mode and not the
other.

### Verifying the risk gate — principle 1

"Exactly one path to a broker" is a reachability property, and testing that the
gate *works* does not test that it is the only way through. Made structural:

```rust
// engine/execution/mod.rs — the ONLY module that owns a Broker.
pub(in crate::engine::execution) struct Executor { broker: Box<dyn Broker> }

// Everything outside gets this instead — reads only, no submit.
pub struct BrokerView<'a>(&'a dyn Broker);
```

A second call site reaching `Broker::submit` is then a **privacy error at
compile time**, not a code-review catch. A CI grep for `\.submit\(` outside
that module is the backstop.

### Preventing lookahead

- **Bots ask the clock for time; they never call `now()`.**
- **A bot can only see data at or before the current event's timestamp.**

That second rule is only sound if bar timestamps mean what the guard assumes.
Venues (Coinbase included) key candles by **bucket start**, so a 1h bar labelled
`14:00` passes a `ts <= now` guard at 14:00:00 while carrying the close, high,
low, and volume for the whole 14:00–15:00 hour. A bot would decide at 14:00
using the 14:00 close and, per the next-open fill model, transact at the 15:00
open — the price it already used to decide.

The failure is invisible: walk-forward, deflated Sharpe, and the paper-vs-backtest
gate all pass, because the bias is in the data plumbing rather than the strategy.
`quant compare` would report it as slippage.

**So bars carry both timestamps, and the event timestamp is `ts_close`:**

```rust
pub struct Bar {
    pub ts_open:  u64,   // bucket start — what the venue returns
    pub ts_close: u64,   // bucket end — THE EVENT TIMESTAMP
    pub open: Price, pub high: Price, pub low: Price, pub close: Price,
    pub volume: Quantity,
}
```

A test asserts that a bot handler invoked at clock `T` cannot reach any bar
with `ts_close > T`. Joins against fills use `ts_close`.

## Plugin ports

```rust
pub trait Clock: Send + Sync     { fn now_ns(&self) -> u64; }
pub trait Indicator: Send        { fn update(&mut self, v: f64) -> Option<f64>;
                                   fn reset(&mut self);
                                   fn is_converged(&self) -> bool; }
pub trait RiskCheck: Send + Sync {
    fn applies(&self, reducing: bool) -> bool;   // exemptions are COMPUTED
    fn check(&self, o: &Order, s: &ProvisionalState) -> Verdict;  // Allow|Reduce|Reject
}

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
    async fn balances(&self) -> Result<Vec<Balance>>;      // incl. amount on hold
    async fn open_orders(&self) -> Result<Vec<VenueOrder>>; // REQUIRED — see below
    async fn cancel_all(&self, instrument: &InstrumentId) -> Result<()>;
}

#[async_trait] pub trait SignalSource: Send + Sync {
    fn signals(&self) -> Vec<SignalSpec>;
    async fn stream(&self) -> BoxStream<'static, SignalValue>;
}

#[async_trait] pub trait Job: Send + Sync { fn kind(&self) -> &str; async fn run(&self, p: Params, c: Ctx) -> Result<Value>; }
#[async_trait] pub trait Notifier: Send + Sync { async fn send(&self, n: &Notification) -> Result<()>; }
pub trait SecretStore: Send + Sync { fn get(&self, key: &str) -> Result<Option<Secret>>; }
// Transports move bytes only. They hand the handler an AuthenticatedEnvelope
// carrying a verified principal; the handler refuses an unauthenticated one
// regardless of transport, so a transport plugin cannot remove auth.
#[async_trait] pub trait ControlTransport: Send + Sync {
    async fn serve(&self, h: Arc<CommandHandler>) -> Result<()>;
}
```

> **Most of the block above is design.** What exists in `src/`:
>
> - **`Broker`** is real but far smaller — synchronous, one method:
>   `fn submit(&mut self, order: &Order, reference: Price, ts: DateTime<Utc>) -> Result<Fill>`.
>   No `venue()`, `cancel`, `positions`, `open_orders`, or `cancel_all`; the
>   order carries its own venue. `balances()` and `open_orders()` exist as
>   inherent methods on `CoinbaseBroker`, not on the trait — which is why the
>   two-phase flatten and startup reconciliation described later are not yet
>   implementable as written.
> - **`Clock`** is real but returns `DateTime<Utc>`, not `u64` nanos.
> - **`RiskCheck`** is real, in `src/engine/risk/`.
> - **`SecretStore`** is a concrete struct (`src/server/secrets.rs`), not a trait.
> - **`DataSource`** (`src/venues/source.rs`), **`SignalSource`**
>   (`src/core/signal.rs`), and **`Notifier`** (`src/notify/`) now exist — added
>   in M7. The `DataSource` shape was derived from a second venue (Kraken)
>   rather than guessed from one, exactly as intended.
> - **`Job`** now exists too (`src/server/jobs/`), reachable at `POST /jobs`.
> - **`ControlTransport` and `Indicator` as a port** still do not exist.
>   Indicators are registered by a hand-written table (see
>   [extending.md](extending.md#add-an-indicator)), not through a trait object.

### `BrokerRouter` — many brokers, one engine

The router is what makes the pipeline's "router" box concrete. It holds a
`BTreeMap<Venue, Box<dyn Broker>>` and dispatches on `order.venue`:

```rust
router.register(Venue::Coinbase, Box::new(SimulatedBroker::default()));
router.submit(&order, reference, ts)?;   // routed by order.venue
```

Registering the same venue twice **replaces** rather than accumulating. An
order naming an unregistered venue is a hard error — `VENUE.NOT_CONFIGURED` —
never a silent drop, because a dropped order is indistinguishable from a bot
that chose not to trade.

`BTreeMap` rather than `HashMap` so iteration order is deterministic, which the
single-threaded-replay property depends on.

Two wrappers compose with any broker:

- **`PaperBroker`** — real prices, simulated fills. A test asserts it produces
  fills identical to `SimulatedBroker`.
- **`ScaledBroker<B>`** — multiplies order quantity by a constant. Deliberately
  a *broker* rather than a live-only flag, so "start at 10% size" stays inside
  the clock-plus-broker seam instead of becoming a branch in the engine.

### Deliberately not pluggable

| Fixed | Why |
|---|---|
| Event loop and clock | Determinism and replay |
| Order state machine | Every illegal transition allowed is a corrupted position |
| The risk **gate** | The safety argument is "exactly one path, and it passes risk" |
| Portfolio accounting | One definition of position and P&L, or the numbers are opinions |
| Event log | The audit trail cannot be optional |

The nuance that makes this workable: the risk *gate* is fixed, the risk
*checks* are a plugin list. You can add a check; you cannot remove the gate.

That claim only holds with three properties an earlier draft lacked — an empty
check list returning `Allow` unconditionally is not a gate:

```rust
/// The MANDATORY prelude is compiled in, not addressable by `disable_plugin`
/// or `set_plugin_config`. Plugin checks append to it, never replace it.
fn mandatory() -> Vec<Box<dyn RiskCheck>> {
    vec![KillSwitch, DailyLoss, GlobalConcentration, SleeveCap, SpotClamp,
         OrderStateMachine]
}

pub fn evaluate(
    orders: &mut [Order],
    provisional: &mut ProvisionalState,   // 1. MUTATES between orders
    plugins: &[Box<dyn RiskCheck>],
) -> Vec<Verdict> {
    let checks = mandatory().into_iter().chain(plugins.iter().cloned());
    orders.iter().map(|o| {
        let reducing = provisional.would_reduce_exposure(o);   // 2. computed, not named
        for c in &checks {
            if c.applies(reducing) {
                match c.check(o, provisional) {
                    Verdict::Reject(r) => return Verdict::Reject(r),
                    Verdict::Reduce(q) => { /* monotonic, never sign-flipping */ }
                    Verdict::Allow => {}
                }
            }
        }
        provisional.apply(o);              // 3. next order sees this one
        Verdict::Allow
    }).collect()
}
```

1. **A mandatory prelude.** `RiskCheck` is a plugin port, and plugins are
   disableable over the API — so without a compiled-in set, `disable_plugin` on
   the concentration check silently empties the gate. `disable_plugin` refuses
   `kind: RiskCheck` outright, and a startup assertion verifies the mandatory
   set is non-empty.
2. **Exemptions are computed, not named.** There is no "`flatten` is exempt"
   rule. A check declares whether it applies to exposure-*reducing* orders, and
   reducing is `|position_after| < |position_before|` **evaluated after
   netting** — not inferred from the command verb. Under netting, flattening a
   short-notional bot *buys*, so a name-based carve-out would let the kill
   switch be bypassed by the one command guaranteed to be used during an
   incident. It also fixes the converse: `set_target 0.0` on the operator bot
   is reducing and now passes, where a name-based rule would have blocked it.
3. **Provisional state mutates between orders in a tick.** Two bots each adding
   12% BTC against a frozen snapshot showing 10% both compute "22%, under the
   30% cap" and land at 34%. Exposure counts filled positions *plus* working
   orders *plus* resting protective orders.

The batch is evaluated in a deterministic order — exposure-reducing first, then
by `BotId` — so *which* order gets rejected is replayable.

## Registration

Compile-time via [`inventory`](https://docs.rs/inventory). A plugin
self-registers where it is defined — no central match statement, no dynamic
loading, no ABI problem, full type safety.

```rust
inventory::submit! {
    IndicatorPlugin { name: "ema", build: |p| Box::new(Ema::new(p.period)) }
}
```

Rust has no stable ABI, so "plugin" means a compiled-in trait impl in a
registry. Adding a venue is a module plus a registration plus a rebuild.

## Core types

- **Fixed-point `Price`/`Quantity`** with per-instrument precision. Never floats
  for money — accumulated error produces orders venues reject on tick size.
- **Typed IDs**: `BotId`, `InstrumentId`, `ClientOrderId`, `VenueOrderId`. The
  client/venue split is what makes retries idempotent.
- **Nanosecond `u64` timestamps**, UTC.

### Order state machine

FIX-derived — decades of edge cases, free. Illegal transitions are rejected,
not silently applied.

```mermaid
stateDiagram-v2
    [*] --> New
    New --> PendingNew : submitted
    PendingNew --> Accepted : venue ack
    PendingNew --> Rejected : venue reject
    Accepted --> PartiallyFilled : partial fill
    PartiallyFilled --> PartiallyFilled : more fills
    PartiallyFilled --> Filled : complete
    Accepted --> Filled : complete fill
    Accepted --> Canceled : cancel ack
    PartiallyFilled --> Canceled : cancel ack
    Accepted --> Expired : TIF elapsed
    Filled --> [*]
    Canceled --> [*]
    Rejected --> [*]
    Expired --> [*]
```

## Crash-only

The process is designed to be killed, not shut down gracefully. On restart it
replays the event log to rebuild state, then reconciles against the venue.

### Reconcile orders *before* positions

`open_orders()` is not optional, because on spot a resting protective order
**holds the base balance** — those coins are not sellable by another order.

> `btc_sma` is long 0.4 BTC behind an engine-placed stop-limit sell at 58,000.
> Volatility spikes, the operator runs `quant cmd flatten --all`, and the market
> sell is rejected: `INSUFFICIENT_FUNDS`, because all 0.4 BTC is on hold. The
> kill switch failed at the exact moment it existed for.

A second failure needs the same fix: crash after the venue accepts a stop but
before its `VenueOrderId` is logged. Positions reconcile clean, everything looks
healthy, and the engine cannot see the orphan — so it places a *second* stop.
Price hits 58,000 and one of them liquidates another bot's sleeve.

So startup reconciles in order:

1. **`open_orders()`** — adopt every order matching a known `ClientOrderId`,
   cancel every unknown one before anything else runs
2. **`positions()` / `balances()`** — compare against replayed state
3. Only then accept new orders

`flatten` is likewise two-phase: **cancel-all with acknowledgement** (including
protective orders) → verify free balance → market out. Protective orders carry
a `ClientOrderId` derived deterministically from `(bot_id, position_epoch)`, so
re-placing after a crash is idempotent rather than additive.

### Spot has balances, not positions

Coinbase spot reports balances. If the account also holds coins you did not put
there, naive reconciliation is unusable in both directions: it either halts
forever on a mismatch that is not an error, or — far worse — treats the balance
as the bot's position and `flatten --all` sells your long-term holdings and
books them as bot P&L.

A **`managed_baseline`** per asset is snapshotted when the venue is armed and
persisted in the event log. Reconciliation compares `venue_balance − baseline`
against internal position, and flatten means "trade down to baseline," never
"sell the balance." Changing the baseline is an explicit operator command with
its own event.

### Reconciliation writes to the log

State is a projection of the log — but a stop that triggered while the process
was dead produces a fill that is in *no* event. Without recording it, state is
really a projection of `log ⋈ venue`, replay is not exact, and the verification
test "replay reproduces final state" passes only when reconciliation was a
no-op. **The test would be green exactly when the failure it should catch is
absent.**

So reconciliation appends `ExternalFill` / `PositionAdjusted` events carrying
the venue snapshot *before* halting. State is then genuinely `f(log)`, replay is
exact, and an operator accepting the venue's number is itself an auditable
`reconcile_accept` command — which is also the documented exit from
`VENUE.RECONCILE_MISMATCH`, a state that otherwise has no way out.

### One engine per account

The global risk tier is only global within a process. Two `quant` processes
against one API key each enforce "max 30% of equity in one instrument" against
their own projection, and the account sits at 60% — reintroducing at the process
level exactly the composition failure sleeves exist to prevent.

An **exclusive advisory lock on `state.db`** is acquired before any broker is
constructed; a second instance refuses to start with `LIVE.INSTANCE_LOCKED`.
Backtest and foretest runs use run-scoped databases and are unaffected.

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

  store/        SQLite: append-only log, projections
  data/         Parquet catalog, DataFusion query, indicators, udwf, signals
  venues/       adapters: coinbase (REST/ws/broker), kraken, source (DataSource)
  notify/       Notifier, severity-routed; webhook sink (M7)
  signals/      SignalStore wiring, HTTP + channel sources, publish bookkeeping (M7)
  backtest/     the backtest run loop, metrics, parity
  strategy/     the Strategy trait and the built-in sma_cross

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
  server/       axum control plane, supervisor, runner, commands, secrets, jobs/ (M7)
  main.rs       the quant binary (a single file, not a cli/ module)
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
    ENG --> IO["store · data · venues"]
    IO --> CORE["core"]
```

| Layer | May import | May **not** import |
|---|---|---|
| `core` | nothing (std + serde only) | everything else |
| `store` `data` `venues` | `core` | each other, `engine`, `script` |
| `engine` `script` | `core`, `store`, `data` | `venues`, `server`, `cli` |
| `server` `cli` | anything | — |

Two consequences worth stating, because they are the ones that decay first:

- **`venues` never imports `engine`.** An adapter implements a port and knows
  nothing about the loop, risk, or sleeves. If a venue module ever needs an
  engine type, the port is wrong.
- **`engine` never imports `venues`.** It holds `Box<dyn Broker>`, not
  `CoinbaseBroker`. This is what lets `SimulatedBroker` substitute cleanly, and
  it is the whole basis of backtest/live parity.

v1 stated no rule and produced a CLI that reached fifteen crates. The rule here
holds today — `engine` does not import `venues`, `venues` does not import
`engine` — but **by inspection, not by a check**. The intended guard is a test
that greps the module tree and fails CI on a violation:

```rust
#[test]  // designed, not yet written
fn dependencies_point_inward() {
    assert_no_import("src/core",   &["crate::engine", "crate::store", "crate::venues"]);
    assert_no_import("src/venues", &["crate::engine", "crate::script"]);
    assert_no_import("src/engine", &["crate::venues", "crate::server", "crate::cli"]);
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

See **[extending.md](extending.md)** for what to touch when adding a venue,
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

## Where the code differs

| Section | Designed | Actual |
|---|---|---|
| Event loop | `Event` has `Tick`, `Signal`, `Timer`, `Command`, and a `seq` | `Event` is `Bar`, `Fill`, `Signal`; no `Timer`/`Command`/`seq`; `Tick` is a separate struct |
| Total order | 5 kind ranks | 3 ranks: `Fill(0) < Bar(1) < Signal(2)` |
| Event log | loop appends every event, fsyncs orders | loop never touches the log; `store/` is unused outside its own tests |
| Timestamps | `u64` nanos | `chrono::DateTime<Utc>` throughout |
| Typed IDs | `BotId`, `InstrumentId`, `ClientOrderId`, `VenueOrderId` | only `Symbol`; ids are `String` |
| Order lifecycle | an `OrderState` machine | flat `Order` struct, no lifecycle |
| `Broker` | async, 7 methods | sync, 1 method (`submit`) |
| `Execution` enum | `Live(Box<dyn Broker>) \| Replay` | does not exist |
| `aggregate` | `(ticks, tf)`, pure | `(ticks, tf, venue, now)` — takes a clock reading |
| Risk prelude | `+ SleeveCap, SpotClamp, OrderStateMachine` | `+ OrderRate`; `SleeveCap` exported but not mandatory |
| Registration | compile-time via `inventory` | hand-written `registry()` in `data/udwf.rs`; `inventory` is not a dependency |
| Reconciliation | writes `ExternalFill` / `PositionAdjusted` records | those record variants do not exist |
| `managed_baseline` | specified | not implemented |
| Dependency rule | `#[test] fn dependencies_point_inward()` | no such test; the rule currently holds by inspection only |

The last row is the one worth acting on first: an unenforced architectural rule
is a comment. `make docs-check` compares documents to each other and never to
`src/`, which is how everything in this table drifted while CI stayed green.
