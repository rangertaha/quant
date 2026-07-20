# Bots — Lifecycle, restart, and validation

> Part of the [bots](index.md) section. See the [docs index](../../index.md).

## Restart and warm-up

Indicator state and Rhai bot state are in-memory and are **not** events — so
"state is a projection of the log" does not cover them without help.

**Failure if left implicit:** a bot restarts at 14:30. Before the crash its
EMA(12) had consumed 500 live bars and sat just above EMA(26) — long. Re-warmed
from the Parquet catalog it lands just below, the bot flips to `target(0.0)`,
and sells the position **purely because the process restarted**. Nothing in the
log distinguishes that from a genuine signal.

So:

- **Periodic `BotSnapshot` events** keyed by `(bot_id, script_hash, seq)`
  capture indicator and script state. Restore from the latest snapshot, then
  replay forward from `seq`.
- **Re-warm is the fallback**, used only when no snapshot exists. When both are
  available they are compared, and disagreement beyond tolerance emits
  `DATA.WARMUP_DIVERGENCE`.
- **Warm from the log's own bar events** where possible, not the catalog. The
  catalog is mutated out-of-band by backfill jobs; warming a live bot from it
  can silently swap correctly-warmed state for state derived from stale data,
  mid-position.
- **Re-warm events record the catalog manifest hash** they read, so replay can
  detect a changed catalog rather than silently producing different results.

### Convergence, not just "has a value"

`Indicator::update` returns `Some` after `period` samples, but for recursive
indicators (EMA, Wilder's RSI, ATR) that is not convergence — seed bias decays
geometrically and takes roughly `5 × period` to become negligible.

EMA(200) declared warm at bar 200 can sit 1–2% off its converged value. On BTC
at 61,200 that is $600–1,200 — many multiples of a typical fast/slow gap, so the
first crossovers are pure noise, and the backtest's earliest and
cheapest-looking trades are fictional.

`Indicator` therefore exposes `is_converged()` distinct from "produces a value";
the `WARMING → RUNNING` transition uses it, warm-up draws from data strictly
*before* `--from`, and `VALIDATION.INSUFFICIENT_HISTORY` checks against
`k × max(period)` with `k ≥ 5`.

## Lifecycle and isolation

A script error, a Rhai timeout, or an operation-limit breach affects **that bot
only**. But "flatten immediately" is too blunt a response to a transient
condition:

> Handler budget 20ms. During a volatility spike — peak event rate, worst
> possible moment — a handler takes 24ms once. Force-selling a $40k position
> into that spike means a 4ms scheduling hiccup cost real money and left the
> strategy flat at the bottom.

So failures escalate rather than liquidating on first offence:

| Condition | Response |
|---|---|
| First `SCRIPT.TIMEOUT` | `PAUSED`, position held, protective orders intact |
| Repeated timeouts, or a failure while the position is **unprotected** | `FAILED` + flatten |
| `SCRIPT.RUNTIME_ERROR`, `SCRIPT.OPERATION_LIMIT` | `FAILED` + flatten — structurally broken, not slow |

Auto-flatten is reserved for "the bot is broken," not "the bot was slow once."

**Wall-clock timeouts do not apply in backtest.** A timing-dependent decision
that reaches an order is nondeterminism inside the deterministic core, and it
would break byte-identical replay. Backtests enforce only the Rhai operation
counter, which is deterministic. Where a timeout does fire, it is appended as an
event *before* the resulting flatten, so replay reproduces the decision rather
than re-deciding it.

### Validating `target()`

```rust
// ORDER MATTERS: NaN must be caught before the range check.
if !x.is_finite() { return Err(SCRIPT.BAD_TARGET); }   // NaN, +inf, -inf
if x > 1.0 + EPS || x < -1.0 - EPS { return Err(SCRIPT.BAD_TARGET); }
let x = x.clamp(-1.0, 1.0);                            // absorb float dust
```

A script computing `ctx.target(ctx.fast / ctx.slow - 1.0)` yields `NaN` during
warm-up when `slow` is 0.0. **Every IEEE-754 comparison with NaN is false**, so
a naive `if x > 1.0 || x < -1.0 { reject }` passes it straight through — into
the allocator, where the target notional becomes `NaN` and the `Decimal`
conversion either panics inside the event loop (taking down the process while
positions are open) or yields zero, which reads as "flatten this bot."

Conversely, a benign `1.0000000001` from float rounding should not
force-liquidate a healthy bot — hence the epsilon and clamp.

Replace semantics: `POST /bots` on an existing name is rejected. `DELETE
?flatten=true` then create. Hot-swapping a script under an open position is the
problem that ate v1's streaming control plane; a clean restart is a legitimate
answer.

## Validation at submission

Before a bot ever sees a bar, the server checks:

- the script compiles
- config matches the schema
- the requested instrument and timeframe exist and are supported by the venue
- enough historical data exists to backtest
- every subscribed signal exists, with enough history
- no publish/subscribe cycle is created

This is the benefit of declaration over discovery: every mismatch becomes a
submission error instead of a runtime surprise while holding a position.
