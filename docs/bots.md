# Bots

> **Status: mixed.** The Rhai host, `config()`/`on_bar()`, sleeves, and the
> indicator API are implemented (`src/script/`). **Signals are now wired into
> the live loop** (M7): `subscribe:` in `config()`, `ctx.signal(name)`,
> `ctx.signal_or(name, default)`, and `ctx.publish(name, value)` all work; the
> supervisor stages subscribed signals through the one-bar visibility lag before
> `on_bar` and drains publications after, and an optional `on_signal(ctx, sig)`
> fires on arrival for an immediate reaction. What remains is `on_command` and
> `on_timer`, which depend on `Command`/`Timer` events that the loop does not
> carry yet, and `ctx.target(x)`/`ctx.current_target()` — a handler still sets a
> target by **returning a bare float**, not by calling `ctx.target()`.
> See [index.md](index.md).

A bot is a sandboxed [Rhai](https://rhai.rs) script plus a config entry. The
same script runs unchanged in backtest, paper, and live.

## Anatomy

```rhai
fn config() {
    #{
        instrument: "BTC-USD",       // resolves to a venue via deploy config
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

fn on_signal(ctx, sig) {          // optional — react immediately
    if sig.name == "funding_rate" && sig.value > 0.01 { ctx.target(0.0) }
}

fn on_command(ctx, cmd) {         // optional — operator commands
    if cmd.name == "half" { ctx.target(ctx.current_target() * 0.5) }
}
```

> **What runs today is close, with two differences.** A handler **returns a bare
> float** rather than calling `ctx.target(x)`; a non-float return means "no
> change," and the value is clamped to `[-1, 1]`. `ctx` exposes the declared
> indicators, `close`, and — since M7 — `ctx.signal(name)` / `ctx.signal_or` /
> `ctx.publish`. Handlers: `config()`, `on_bar(ctx)`, and the optional
> `on_signal(ctx, sig)`. The only indicators are `sma` and `ema`. Still not
> built: `on_command`, `on_timer`, and `ctx.current_target()`. The two runnable
> examples below use only what exists.

### Runnable examples

Two verified strategies live in [`strategies/`](../strategies/); both are what
`docs/quickstart.md` runs against real data.

**`btc_sma.rhai`** — the minimal bot. All-or-nothing on an SMA crossover:

```rhai
fn config() {
    #{ instrument: "BTC-USD", timeframe: "1h",
       indicators: #{ fast: sma(20), slow: sma(50) } }
}

fn on_bar(ctx) {
    if ctx.fast > ctx.slow { 1.0 } else { 0.0 }
}
```

**`btc_ema_band.rhai`** — three exposure tiers from one EMA spread, showing a
*fractional* target and that a bot is a stateless function of the bar (it never
reads its own position):

```rhai
fn on_bar(ctx) {
    let spread = (ctx.fast - ctx.slow) / ctx.slow;
    if      spread >= 0.01 { 1.0 }   // strong trend — full
    else if spread >  0.0  { 0.5 }   // weak trend — half
    else                   { 0.0 }   // flat
}
```

Run either with `quant backtest BTC-USD --bot strategies/<file>.rhai`.

## `target()`, not `buy()`

`ctx.target(x)` sets the desired position as a fraction of **this bot's capital
sleeve** — not total equity, not an order.

A script **cannot** place an order, size a position, name a broker, see other
bots' positions, or touch the network, disk, or credentials. It states intent;
everything downstream is Rust.

This is what makes accepting submitted scripts into a live process defensible:
a bad script is a bad trade, never a blown account.

## Protective orders

A scalar target cannot express "with a stop at 58000." Making bots manage stop
orders themselves would put order lifecycle back inside scripts, undoing the
constraint that makes the risk gate unavoidable.

Instead, protective orders are **declarative and engine-maintained**:

```rhai
fn on_bar(ctx) {
    if ctx.fast > ctx.slow {
        ctx.target(1.0);
        ctx.stop_loss(#{ pct: 0.02 });        // or #{ price: 58000 }
        ctx.take_profit(#{ pct: 0.05 });
        ctx.trail(#{ pct: 0.03 });            // optional trailing stop
    } else {
        ctx.target(0.0);                       // protective orders auto-cancel
    }
}
```

The engine owns the lifecycle: places the protective order once the entry
fills, moves it on a trailing update, cancels it when the position closes or
the target changes, and re-establishes it after a restart. A bot declares
intent; it never tracks an order id.

Protective orders pass the same risk gate. A stop is exposure-reducing, so it
is permitted even when the kill switch is engaged — the same carve-out as
`flatten`.

Backtests simulate protective orders against bar highs/lows using the
configured fill model, with the conservative assumption that **stop before
target** when a single bar touches both.

## Capital sleeves

The problem multiple bots forces: if three bots each `target(1.0)`, one of what?

```toml
[bots.btc_sma]    script = "btc_sma.rhai"  instrument = "BTC-USD@coinbase"  allocation = 0.4
[bots.eth_mr]     script = "eth_mr.rhai"   instrument = "ETH-USD@coinbase"  allocation = 0.3
[bots.experiment] script = "exp.rhai"      instrument = "BTC-USD@coinbase"  allocation = 0.1
# 20% cash buffer
```

`target(0.5)` in `btc_sma` means half of its 40% sleeve — 20% of equity. Bots
reason inside their own scaled world and never see total equity, so **adding a
bot cannot silently change what existing bots do.**

## Netting: two bots, one instrument

`btc_sma` targets +0.5 of its sleeve; `experiment` targets −0.3 of its. Both
valid, both pass risk. What do we hold?

**Policy: net at the portfolio level, attribute proportionally, keep shadow
books.**

Sleeves: `btc_sma` 0.4, `experiment` 0.1 of equity.

```mermaid
flowchart TB
    A["btc_sma<br/>target +0.5 of sleeve<br/>= +0.20 equity"] --> N["net<br/>+0.17 equity"]
    B["experiment<br/>target −0.3 of sleeve<br/>= −0.03 equity"] --> N
    N --> R["sizer → risk gate"] --> V["ONE venue order"]
    V --> F["fill"]
    F -.->|"books advance ON FILL"| A
    F -.->|"books advance ON FILL"| B
```

- **One venue order.** Offsetting intents cross internally rather than paying
  the spread twice.
- **Shadow books.** Each bot's *notional* position is tracked separately from
  the venue position. Per-bot P&L is computed against its notional book, so
  attribution stays meaningful.
- **Books advance on fills, never on intent.** This is the rule that keeps the
  invariant true; see below.

### The invariant, stated correctly

```
sum(bot notional positions) == venue position        // always, after every fill
```

Two mechanisms would break this if left implicit, and both bit an earlier draft:

**The spot clamp.** If the aggregate target goes negative on spot, it clamps to
zero (`RISK.NET_SHORT_CLAMPED`) — you cannot sell what you do not hold. If books
advanced on *intent*, a bot targeting −0.20 would book a short that does not
exist: on a 10% price drop it would report thousands in profit against an
account that made nothing, and a promotion gate reading per-bot Sharpe would
size up a track record made entirely of clamp artifacts.

Because books advance only on fills, the unfilled portion simply never lands.
Each affected bot receives `TargetPartiallyUnfilled { shortfall }`, its P&L on
that portion is exactly zero, and the gap is surfaced on `GET /bots/:name`
rather than counted as skill.

**Internal crosses.** The crossed portion never reaches the venue, so it has no
venue fill price and pays no venue fee. Attributing it pro-rata against the real
fill would charge the offsetting bot the wrong half of the spread and invent
fees that were never paid. Instead:

| Portion | Price | Fee |
|---|---|---|
| Crossed internally | Decision-bar mid | Half the modeled spread each side, **no venue fee** |
| Residual to venue | Actual fill price | Full actual fee, to the bots on that side |

```
assert!(sum(attributed_fees) == venue_fee);      // exact, per fill
assert!(sum(bot_books)       == venue_position); // exact at 8dp
```

Both are hard invariants with tests. Residual rounding uses largest-remainder
with the remainder to the largest contributor, so the quantity invariant holds
exactly rather than approximately.

Consequence worth knowing: a bot's notional book can hold a position the
account does not visibly have, because another bot offsets it. That is correct,
and it is why per-bot P&L must never be derived from venue position — and why
`flatten` on a single bot is not automatically exposure-reducing.

## Two risk tiers

Per-bot limits do not compose — three bots independently long BTC is exactly
the scenario the global tier exists for.

```
bot:     max 1 TARGET CHANGE/sec        (orders aren't per-bot after netting)
         max 50% of sleeve in one instrument   (multi-instrument bots only)

GLOBAL:  max 30% of TOTAL equity in one instrument
         max 5% daily loss -> flatten all, halt
         kill switch
```

Three details that are easy to get wrong:

**The rate limit counts target changes, not orders.** After netting there is one
venue order per instrument per tick, not attributable to a single bot — so a
per-bot orders/sec limit has no countable object. Target changes are countable
pre-netting.

**The per-bot instrument cap binds multi-instrument bots.** A single-instrument
bot at `target(1.0)` uses its whole sleeve by design; that is what a sleeve is.

**A sleeve larger than the global cap makes a bot unfillable.** With
`allocation = 0.4` and a 30% global cap, `target(1.0)` is rejected every single
bar — the bot can never act on its own signal. Validation catches this at
submission (`VALIDATION.SLEEVE_EXCEEDS_GLOBAL_CAP`) rather than letting it
manifest as an inexplicable stream of rejections.

### Daily loss: defined precisely

"Max 5% daily loss" has three unspecified dimensions, each of which is a way to
lose money through a control you believed you had:

| Dimension | Rule |
|---|---|
| **Metric** | Mark-to-market equity, not realized-only. An unrealized −25% must trip it. |
| **Boundary** | Versus a snapshot at a configured UTC hour — **plus** a rolling 24h drawdown limit, so losing 4.9% before midnight and 4.9% after cannot straddle the reset. |
| **Frequency** | Evaluated on *every* portfolio-mutating event, not at bar close. On a 1h timeframe a 12% intrabar move would otherwise blow through a 5% limit before the check ever runs. |

After a halt, re-arming is an explicit operator command with its own event —
never automatic at midnight.

## Indicators

Declared in `config()`, computed in Rust, delivered as fields on `ctx`.

Each indicator is written **once** as an incremental struct and wrapped as a
DataFusion window function, so the value a bot sees live and the value a
research SQL query produces are the same arithmetic.

"Provably" requires that a second implementation be *inexpressible*, not merely
discouraged — so the wrapper is a blanket impl and registration emits both from
one submission:

```rust
pub trait Indicator: Send {
    fn update(&mut self, v: f64) -> Option<f64>;
    fn reset(&mut self);
    fn is_converged(&self) -> bool;
}

/// TEACHES (Rust): a blanket impl applies to EVERY type satisfying the bound.
/// Writing a divergent hand-rolled UDWF is not "discouraged" — there is no
/// place to put one, because this impl already covers the whole trait.
// The real type is NOT generic: it holds a `fn(usize) -> Box<dyn Indicator>`
// builder, so one non-generic wrapper serves every indicator. See udwf.rs.
impl WindowUDFImpl for IncrementalUdwf {
    fn evaluate_all(&mut self, values: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
        self.inner.reset();                       // per PARTITION, see below
        Ok(Arc::new((0..rows)
            .map(|i| self.inner.update(values[0].as_primitive::<Float64Type>().value(i)))
            .collect::<Float64Array>()))
    }
}

// ONE submission registers the incremental form AND the SQL form.
register_indicator!("ema", Ema);
```

Three details that make the claim hold:

- **`reset()` is called at every partition boundary**, and only there. The live
  struct never crosses a partition; the UDWF must behave as if each
  `PARTITION BY symbol` group were a fresh instance. Leaving this to the
  implementor is how the two paths silently diverge across symbols.
- **The equality test is generic over the registry**, iterating
  `inventory::iter::<IndicatorPlugin>()` — so a newly registered indicator is
  covered automatically and cannot ship untested.
- **Comparison is exact, not tolerance-based.** Both paths run identical `f64`
  operations in identical order, so bit-equality is the correct assertion. A
  tolerance would quietly permit the divergence the test exists to catch.

```sql
-- same code, research surface
SELECT ts, ema(close, 12) OVER w AS fast, rsi(close, 14) OVER w AS rsi
FROM bars WINDOW w AS (PARTITION BY symbol ORDER BY ts)
```

A test asserts equality between the two paths over real bars.

## Signals

Beyond market data, bots subscribe to named signal streams — funding rates,
sentiment, on-chain metrics, an inbound webhook, or signals published by other
bots.

**A signal a bot subscribes to must have recorded history, or that bot cannot
be backtested.** History accrues only forward, so start recording a signal
before you have a bot that needs it. Signal values persist to the same Parquet
catalog as bars.

### Point-in-time correctness

Every signal value carries two timestamps:

| Field | Meaning |
|---|---|
| `ts_event` | what the value refers to |
| `ts_available` | when it could actually have been known |

Backtests filter on `ts_available`. A figure for Monday published Wednesday
must not be visible on Monday. Getting this wrong yields excellent backtests
and no live performance, and it is nearly invisible once introduced.

```mermaid
flowchart LR
    subgraph mon["Monday's bar"]
        M["value refers to Monday<br/>ts_event = Mon"]
    end
    subgraph wed["Wednesday's bar"]
        W["published Wed<br/>ts_available = Wed"]
    end
    M -. "the figure exists but<br/>was NOT knowable yet" .-> W
    W ==> READ["a backtest on Wed<br/>reads it — filtered on ts_available"]
    M -.->|"reading it on Mon<br/>would be lookahead"| X(("✗"))
```

`SignalBook::visible_at` enforces this with a strict `<` on `ts_available`, so a
value is never visible on the bar that produced it — the same rule whether the
source is an external feed or another bot.

### Bot-to-bot

```rhai
fn on_bar(ctx) {
    ctx.publish("regime", if vol > threshold { "risk_off" } else { "risk_on" });
}
```

Two rules keep this deterministic:

- **Publish at end of bar, consume from the next** — a one-bar lag. Without it,
  whether bot B sees bot A's signal depends on execution order within the bar.
- **Cycles are rejected at submission.** Subscribe/publish declarations form a
  DAG, validated when a bot is submitted.

## Commands

Operator commands enter the event loop as events, so they are logged, ordered,
and replayable.

| Level | Mechanism |
|---|---|
| Lifecycle | `pause`, `resume`, `flatten`, `stop` — supervisor, script not involved |
| Parameters | `set fast=15` — see state handling below |
| Custom | `on_command` in the script, validated against its declaration |
| Ad-hoc eval | Behind an explicit `--unsafe-eval` flag, if at all |

**Commands never bypass the risk gate — including `flatten`.** There is no
name-based exemption, because under netting `flatten` is not reliably
exposure-reducing: with `btc_sma` at +0.20 notional and `experiment` at −0.03,
the venue holds +0.17. Flattening `experiment` alone requires **buying** 0.03,
increasing real exposure — through a carve-out that would exist precisely to
prevent that during a kill-switch event.

Instead, every order carries a computed `reducing` flag —
`|position_after| < |position_before|` evaluated *after* netting — and each
check declares whether it applies to reducing orders. The kill switch and
concentration checks pass reducing orders; the spot clamp and order state
machine still run. This also fixes the converse: `set_target 0.0` on the
operator bot is genuinely reducing and now passes, where a verb-based rule
would have blocked the natural command mid-incident.

Rejected commands are logged with a reason. When debugging "why didn't my
flatten work," the absence of a record is the worst outcome.

### Parameter changes with warmed state

Changing `fast: 12 → 15` is not a variable assignment — there is a warmed EMA
behind it.

| Approach | Behavior |
|---|---|
| **Re-warm** (preferred) | Rebuild from the Parquet catalog, resume with correct state |
| Reset | Start fresh; the bot is blind until warmed |
| Carry over | Keep the current value, apply the new constant forward — slightly wrong |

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
