# Architecture — Core Types & Recovery

> Part of the [architecture](index.md) section. See the [docs index](../../index.md).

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
