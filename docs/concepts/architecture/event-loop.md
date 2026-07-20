# Architecture — The Event Loop

> Part of the [architecture](index.md) section. See the [docs index](../../index.md).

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
  [storage.md](../data/storage.md) forbids. Orders are logged as intent *before* the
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
[bots.md](../../build/bots/lifecycle.md#restart-and-warm-up).
