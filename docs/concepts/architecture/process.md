# Process — the components

> **Status: built.** The decision pipeline runs end to end — bots emit a
> target, the allocator scales it, the sizer turns it into an order delta, and
> the risk gate approves or rejects — and every stage is covered by tests. The
> multi-position `Portfolio` is built; its cross-currency valuation
> (`equity_in`) is wired but unfed, waiting on the FX ingress source (see
> [multi-asset.md](../../planning/multi-asset.md)). The
> [top-level architecture](../../diagrams/00-architecture.svg) shows where this
> block sits; this page zooms into its components.

Process is the middle of the system — the only path from a *decision* to an
*order*. A bot hands back a **target position** and can express nothing else;
everything that turns that intent into something a venue can accept — sleeve
scaling, sizing, and the risk gate — lives downstream and cannot be bypassed,
because there is no channel through which to bypass it. This is the single most
important structural property of the block.

![Process pipeline](../../diagrams/16-process-pipeline.svg)

The stages compose in one direction: **bot → allocator → sizer → risk gate →
order**. An intent can quietly become *nothing* (the sizer's deadband) or a
hard *stop* (a risk reject) along the way, and both are visible in the tick's
output. The [pipeline](pipeline.md) and [event-loop](event-loop.md) docs walk
the same path in prose.

## Strategy: intent in, target out

`strategy/mod.rs` defines the `Strategy` trait — the contract every bot fills.
The return type *is* the design: `on_bar(&mut self, bar) -> Option<f64>` hands
back a target in `[-1, 1]` (a fraction of equity) and has no way to express an
order, a size, or a venue. `None` means "no change". A second path,
`on_signal(name, value)`, is the immediate-reaction hook — fired the instant a
subscribed signal arrives, between bars — and defaults to no reaction. The rest
of the trait is signal plumbing (`subscriptions`, `set_signal`,
`clear_signals`, `drain_published`) and desktop-app introspection (`source`,
`actions`, `run_action`, `reload_source`), all with no-op defaults so a
compiled-in Rust strategy costs nothing and stays unaware of the machinery.

`sma_cross.rs` is the reference strategy: two `Sma` indicators, long when fast
crosses above slow, flat otherwise. It emits only on a *change* of target, so
the sizer is never asked to re-plan a position it already holds, and it decides
nothing until both averages have converged — acting on a half-warmed indicator
is acting on seed bias.

## The Rhai scripting host

`script/host.rs` is where a user-authored bot becomes a `Strategy`. `RhaiBot`
compiles a script, reads its `config()` (instrument, timeframe, indicators,
`subscribe`, `publish`), and implements the same trait `SmaCross` does — so a
scripted bot and a compiled one are interchangeable to the supervisor.

The sandbox is the point. Rhai is default-deny for I/O, and `compile` bounds
*our own* bugs on top: `set_max_operations(500_000)`,
expression-depth/string/array/map caps. A runaway `loop {}` is stopped, not
hung (`SCRIPT.OPERATION_LIMIT` / `SCRIPT.RUNTIME_ERROR`); a script has no
binding through which to reach the filesystem, the network, or a broker. It can
read staged signals (`ctx.signal`, `ctx.signal_or`) and publish new ones
(`ctx.publish`), but those go through host-owned buffers the supervisor drains
— there is no path by which publishing here bypasses the one-bar visibility lag
or the cycle check. Everything checkable without market data is checked at
compile: a missing `on_bar` or `config` is `VALIDATION.MISSING_HANDLER`, an
unknown indicator is `VALIDATION.UNKNOWN_INDICATOR`, a syntax error is
`VALIDATION.SCRIPT_COMPILE_ERROR` — so a bad bot fails at submission, not at the
first bar. A non-finite or out-of-range return is caught in `finalize_target`
(`SCRIPT.BAD_TARGET`), clamped to `[-1, 1]`, and de-duplicated against the last
target. `reload` hot-swaps decision logic in place but refuses a change to the
deploy-time contract — the instrument or the signal wiring
(`SCRIPT.RELOAD_CONTRACT_CHANGED`).

## The Allocator

`allocator.rs` gives each bot a **sleeve** — a fraction of total equity. A
bot's `target(0.5)` means half of *its own* sleeve, never half the account, so
adding a bot cannot silently change what an existing bot does. `scale(bot,
target)` multiplies a target by the bot's sleeve; `allocate` rejects a fraction
outside `(0, 1]` (`VALIDATION.BAD_CONFIG`) and refuses to let the sleeves sum
past a `0.99` cap (`VALIDATION.ALLOCATION_EXCEEDED`) — the missing 1% is fee
headroom, so the last bot at `target(1.0)` can still pay a taker fee.

## The Sizer

`sizer.rs` is the stage an earlier design omitted, and the reason six separate
defects were possible: everything that converts *intent* into an executable
order belongs here. `plan(venue, symbol, target, price, portfolio) ->
Option<Order>` computes the delta against the currently held quantity and
returns `None` when no order should be sent. In order:

- **Non-finite guard** — NaN and infinity are rejected *before* any range
  comparison, because every IEEE-754 comparison with NaN is false and a naive
  range check passes it straight through into the arithmetic.
- **Target → quantity** — `equity × target / price` gives the target quantity;
  `equity` comes from `Portfolio::equity(mark)`, so a multi-position book values
  every leg. The order is the *delta* from what is held, never the absolute.
- **Deadband** — a delta smaller than `deadband_bps` of equity (default 50 bps)
  is dropped, so equity drift alone does not generate a fee-paying order every
  bar for a strategy that never changed its mind.
- **Min-notional** — a delta below the venue minimum (default $10) is dropped.
- **Exit-always-sizable** — a target of zero while a position is held is an
  *exit*, and an exit skips both the equity-positivity check and the deadband.
  A short that rallies drives equity negative; refusing to size then would mean
  the covering order can never be issued and the loss runs unbounded, so the
  exit is sized from the position itself.

The sizer reads the book through `Portfolio::position(&symbol)` and
`Portfolio::equity`, so it is unchanged whether the account holds one instrument
or many.

## The risk gate

`risk/mod.rs` and `risk/checks.rs` are the last stop before a broker. The safety
argument is "exactly one path to a broker, and it passes risk", made true by
three properties: a **mandatory prelude** that is compiled in and cannot be
disabled (an empty check list returning `Allow` is not a gate); exemptions
**computed from the post-netting delta**, never from a command's name (under
netting, "flatten" on one bot can *raise* real exposure); and **provisional
state that mutates between orders in a tick**, so two bots each adding 12%
against a frozen 10% snapshot cannot both compute "22%, under the 30% cap" and
together reach 34%.

`Gate::evaluate` runs a whole batch, returning a `Verdict` per order — `Allow`,
`Reduce(qty)` (monotonically non-increasing, never sign-flipping, so no check
can put sizing back in a plugin), or `Reject(code)` — and applies each approved
order to `ProvisionalState` before the next is judged. The mandatory checks are
uniform `RiskCheck` implementations, so they are compared rather than described
one by one:

| Check | Reject code | Applies to reducing orders? | Threshold (default) |
|---|---|---|---|
| `KillSwitch` | `RISK.KILL_SWITCH` | no — de-risking always passes | operator flag |
| `DailyLoss` | `RISK.DAILY_LOSS_HALT` | no | `max_daily_loss` 5% of day-start equity |
| `GlobalConcentration` | `RISK.GLOBAL_CONCENTRATION` | no | `max_concentration` 30% of equity, across every bot |
| `OrderRate` | `RISK.RATE_LIMIT` | **yes** — a runaway loop emitting sells is still runaway | `max_orders_per_second` 10 |
| `SleeveCap` | `RISK.SLEEVE_EXCEEDED` | no | per-bot notional, added as a *plugin* check |

- **`applies(reducing)`** is what makes an exemption safe: a check that skips
  reducing orders lets a position be *closed* under the kill switch or a daily-
  loss halt — precisely when you need to — while blocking anything that adds
  exposure. `OrderRate` is the exception; it applies to every order.
- **Reducing is computed, not named.** `ProvisionalState::is_reducing` compares
  post-order magnitude to pre-order magnitude and refuses to classify a
  sign-flip as reducing, so a "flatten" that would flip a long into a larger
  short does not inherit the carve-out.
- **Thresholds are configurable; membership is not.** `GateLimits` tunes the
  numbers (and `single_strategy()` relaxes concentration to 100% for a lone-bot
  backtest, where a portfolio cap is meaningless), but no configuration can
  produce a gate that always allows. Plugin checks *append*; they never replace
  the prelude.

## The Portfolio

`portfolio.rs` is the book: one cash balance plus a `Position` per `Symbol`
(signed quantity, average-price basis, realized P&L, fees). `apply(fill)` routes
a fill to the position for its symbol and moves the single cash balance by the
returned delta, splitting each fill into a closing portion (realized against the
basis) and an opening one — handling only the long side is a bug that hides
until the first short, where an unrealized figure would be off by the whole
notional and every downstream drawdown and daily-loss check inherits the error.

`position(&symbol)` returns a zeroed position for an untraded symbol so callers
read `.qty`/`.avg_price` without an `Option`; `equity(mark)` marks every leg
through a per-symbol closure (a single-instrument book passes `|_| price`);
`equity_in(mark, quote, base, fx)` converts into a reporting currency,
collapsing to `equity` when `quote == base` and returning `None` rather than
misreporting at an assumed rate when the FX rate is unknown. `seed_position`
reconstructs a holding directly (used by the supervisor's per-bot sleeve book)
without replaying fills. The book went single-instrument → multi-position in the
move toward a multi-asset account; the mixed-quote path arrives with the FX
ingress source ([multi-asset.md](../../planning/multi-asset.md)).

## The Clock

`clock.rs` makes time a capability rather than an ambient global. Strategy code
holds `&dyn Clock` and *cannot* call `Utc::now()`, because nothing ever hands it
that capability — so look-ahead is prevented structurally, not by discipline.
`TestClock` is advanced by the event stream and never reads the OS (deterministic
bar-close time for backtest and replay); `LiveClock` is the wall clock for paper
and live. The clock plus the broker trait object are the *only* things that
differ across the three run modes.

## The Supervisor

`server/supervisor.rs` runs many bots against one feed, and the reason they
share a process is that **risk must be portfolio-level** — per-bot limits do not
compose, so three bots each inside their own sleeve can collectively concentrate
the whole account. `on_bar(bar)` is the tick:

1. Iterate bots in a **fixed order** (by name) — iteration order decides which
   bot hits the rate limit first, and leaving that to hash order is
   nondeterminism.
2. For each running bot on this instrument, stage its subscribed signals from
   the book *as it stood at the start of the bar*, call `on_bar`, and size the
   returned target through its own sleeve (`size_target` builds a per-bot shadow
   `Portfolio` so the sizer reasons in sleeve-relative terms).
3. Only after every bot has decided, drain publications — stamped
   `ts_available = bar.ts_close` and observed forward, so a value one bot
   publishes this bar becomes visible to another only *next* bar, defeating any
   dependence on iteration order.
4. `realize` runs the whole batch of proposed orders through one `Gate` pass
   with shared `ProvisionalState`, seeded with every bot's current exposure, and
   sorts the verdicts into `Tick.orders` and `Tick.rejections`.

`on_signal` is the symmetric immediate path; `flatten_all` is atomic *as a
decision* (every bot selected and marked in one pass, though execution cannot be
atomic across venues); `pause`/`resume` gate participation; `reload_bot` and
`run_action` forward to the scripted bot. The supervisor also owns the
`SignalRegistry` and `SignalBook`, so a bot can never read a signal nobody
registered.

## The Broker port (belongs to egress)

`engine/broker.rs` defines the `Broker` **port** — `submit(order, reference, ts)
-> Result<Fill>` — plus `BrokerRouter` (venue → `Box<dyn Broker>`, an
unregistered venue is `VENUE.NOT_CONFIGURED`, never a silent drop),
`SimulatedBroker` (backtest fills, referenced to the next bar's open, with
pessimistic default fees and slippage), and `PaperBroker` (the same slippage/fee
logic driven by a live feed, referenced to the just-closed bar's close — the
live timing; see [parity](../architecture/parity.md#fill-timing-by-mode)).
The port *type* lives in `engine` because the sizer and risk gate produce an
`Order` for it, but order **execution is egress** — see [Plugin
ports](ports.md#broker) and the egress
[block](../../diagrams/09-egress.svg) / [port](../../diagrams/17-broker-port.svg)
diagrams. It is not documented in depth here.

## The event view

The component diagram above is the static shape; the single-event money path —
one bar or one signal traced from decision to fill and back — is the
[decision flow](../../diagrams/02-decision-flow.svg):

![Decision flow](../../diagrams/02-decision-flow.svg)

## Component index

| File | What it is |
|---|---|
| `plugins/process/strategy/mod.rs` | the `Strategy` trait — target out, no order channel |
| `plugins/process/strategy/sma_cross.rs` | the reference SMA-crossover strategy |
| `script/mod.rs` · `script/host.rs` | the sandboxed Rhai bot runtime (`RhaiBot`) |
| `engine/allocator.rs` | per-bot capital sleeves |
| `engine/sizer.rs` | target fraction → order delta (deadband, min-notional, exit-always-sizable) |
| `engine/risk/mod.rs` · `engine/risk/checks.rs` | the risk gate: verdicts + the mandatory prelude |
| `engine/portfolio.rs` | the multi-position book (`Position` per `Symbol`, `equity`, `equity_in`) |
| `engine/clock.rs` | time as a capability (`TestClock` · `LiveClock`) |
| `engine/broker.rs` | the `Broker` port + router (execution is [egress](ports.md#broker)) |
| `server/supervisor.rs` | the multi-bot supervisor: batched decisions, shared portfolio-level risk |
