# Architecture — Parity

> Part of the [architecture](index.md) section. See the [docs index](../../index.md).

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

### Fill timing by mode

All three modes share one slippage/fee model (`FillConfig`), but the *reference
price* a fill is computed against follows the mode's time-domain:

| Mode | Reference price | Why |
|---|---|---|
| Backtest | **next** bar's open | In historical replay, filling at the close you decided on is lookahead; the next open is the first price genuinely available after the decision. |
| Paper / Live | **same** bar's close | In real time the decision and the fill are contemporaneous — you act on the just-closed bar at ~its price. There is no future bar to defer to. |

The consequence is deliberate and measured, not hidden: `quant compare` between
a backtest and a paper/live run of the same strategy reports the close→next-open
move as slippage. Decisions are unaffected: bots today are pure functions of the
bar stream — the host exposes no position or equity accessor — so the *decision*
sequence cannot depend on when fills land. "Same code, same decisions" stays a
checked property; the fill-timing difference stays a *priced* one.

Two edges of that guarantee are worth knowing:

- **A decision on the session's final bar** fills in paper/live (same-bar close)
  but is dropped by the backtest — its order sits in the `pending` slot and no
  next bar ever arrives to fill it. `quant compare` on such a pair reports a
  fill-count mismatch (`Diverged`), not slippage, even though the decision
  traces are identical. Compare over a range that does not end on a
  position-changing decision, or expect that one-fill discrepancy.
- **If the bot API ever grows position/equity access**, decisions stop being
  fill-timing-independent (state would update same-bar in real time but
  next-bar in replay), and the replay diff below becomes the guard that
  surfaces it.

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
each bot produced.

**What runs today:**

```bash
quant verify-parity --ticks ticks.jsonl --bot strategies/btc_sma.rhai
```

takes the ticks a paper session recorded (`quant paper --record`), aggregates
them into bars, replays them **twice** through the backtest runner, and
byte-diffs the two decision traces. A diff, not a statistic — it exits non-zero
with `DATA.PARITY_DIVERGENCE` on any mismatch. This pins *scripted determinism
over real recorded data*: the same ticks must produce the same decisions, every
time, or replay-based validation means nothing.

**The designed extension** is to diff the replay against the *session's own
recorded decision trace* (runs already persist `DecisionPoint`s, so the data
exists — the wiring does not yet): that is the check that would make "same
code, same decisions across modes" a directly asserted property, and — should
bots ever gain position/equity access — the guard that catches a
position-branching bot double-entering in one mode and not the other. Because
bots today are pure functions of the bar stream, the two-replay determinism
check plus identical aggregation is what makes the property hold structurally.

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
