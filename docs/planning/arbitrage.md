# Arbitrage strategies

> **Status: ○ design.** Nothing here is built. The decision pipeline today is
> **single-instrument, single-target-per-bar**: a bot sees one instrument's
> bars, returns one target in `[-1, 1]`, and the sizer turns that into one order
> for one venue. Arbitrage breaks both halves of that shape — it needs
> *simultaneous* data for the **same** instrument across venues and *coordinated
> multi-leg* execution. This document is the plan to get there, built on the
> multi-position [`Portfolio`](../concepts/architecture/process.md#the-portfolio)
> (done) and the L1/L2/L3 feed model
> ([market-data-levels.md](market-data-levels.md)). Part of
> [planning/](roadmap.md); see the [docs index](../index.md).

## The problem

An arbitrage is a bet that a **pricing relationship** — not a price — is
mispriced: the same thing costs less here than there, or a cycle of conversions
does not close at one. Two properties make it a poor fit for the current
pipeline, and both are structural:

- **It needs synchronized data for the same instrument from more than one
  feed.** A bot's `on_bar(&mut self, bar)` sees exactly one instrument's stream
  ([process.md](../concepts/architecture/process.md#strategy-intent-in-target-out)).
  Cross-venue arbitrage compares `BTC-USD@coinbase` against `BTC-USD@binance`
  *at the same instant* — two feeds, one asset — and a bar-close comparison is
  useless when the edge lives in the top-of-book spread and decays in
  milliseconds. This is why it belongs to the L1/L2/L3 **real-time feed**, kept
  deliberately separate from the ordered decision `Event` stream
  ([market-data-levels.md](market-data-levels.md)), not to the bar path.
- **It needs coordinated multi-leg execution.** A `Strategy` returns one target
  and "has no way to express an order, a size, or a venue"
  ([process.md](../concepts/architecture/process.md#strategy-intent-in-target-out));
  the sizer emits one `Order`. An arb is *n* legs that are only a position
  together — buy leg A, sell leg B — and half an arb is not a smaller arb, it is
  naked directional risk. The intent the bot must express is a **basket**, not a
  target, and the risk gate must judge the basket, not each leg alone.

So arbitrage is not a new bot; it is a new **shape of intent and execution** the
pipeline does not currently have a channel for.

## Kinds

Three standard forms, in rough order of how well the current building blocks
already reach them:

| Kind | The relationship | Legs | Needs |
|---|---|---|---|
| **Cross-venue** | same instrument, price gap across venues (`BTC-USD` cheaper on A than B) | 2 (buy A, sell B) | two synchronized L1 feeds for **one entity-resolved asset**; inventory on both venues |
| **Triangular** | a currency cycle within one venue that does not close at 1 (`USD→BTC→ETH→USD`) | 3, one venue | three synchronized books on one venue; **multi-currency** cash ([multi-asset.md](multi-asset.md)) |
| **Funding / basis** | spot vs. perpetual (or spot vs. future) — the basis and the funding rate | 2, often two venues | a perp/future instrument model ([multi-asset.md](multi-asset.md)) + a funding-rate feed |

Cross-venue is the natural first target: it needs no new asset class, only two
feeds for an asset the (planned) entity layer already resolves as one. Triangular
waits on real per-currency cash balances; funding/basis waits on the futures leg
of the multi-asset domain.

## The model

Nothing below is built. The design point is that each piece is an *additive
shape* alongside the existing pipeline, in the same spirit as the market-data
levels — new vocabulary that nothing dispatches on until a phase consumes it.

**Synchronized multi-feed consumption.** A detector subscribes to the L1 (later
L2) feed for the *same asset* on two or more venues, each arriving on its own
`mpsc` channel exactly as `stream_quotes` delivers a single venue today
([market-data-levels.md](market-data-levels.md#ingestion)). Because the two
feeds are asynchronous, a spread is only actionable against **synchronized,
fresh** quotes: each leg carries the `Quote`'s `ts`, a quote past its freshness
budget is `DATA.STALE_FEED`, and a `Quote::is_crossed` book is discarded rather
than mistaken for free money. The two venues price one **entity-resolved** asset
— `BTC-USD@coinbase ≡ XBTUSD@kraken` is precisely the canonical-symbology
problem the [data-platform](data-platform.md#entity-resolution-a-canonical-symbology-layer)
design owns; arbitrage is its first hard consumer.

**A multi-leg order.** The intent an arb bot produces is a set of `Order`s that
must be reasoned about — and, as far as the venue allows, submitted — *together*:

```rust
struct ArbLeg { order: Order }       // carries its own Venue, as every Order does

struct MultiLegOrder {
    legs: Vec<ArbLeg>,               // the basket; each leg names its venue
    // the basket is the unit of risk and (as far as possible) of execution
}
```

Execution across venues **cannot be atomic** — the same honesty the supervisor
already applies to `flatten_all`, which is "atomic *as a decision* … though
execution cannot be atomic across venues"
([process.md](../concepts/architecture/process.md#the-supervisor)). So a leg can
fill while its partner is rejected or slips, leaving a residual directional
position. The model must make that first-class: legs route through the existing
`BrokerRouter` (venue → `Box<dyn Broker>`, an unregistered venue is
`VENUE.NOT_CONFIGURED`, [egress.md](../concepts/architecture/egress.md#the-broker-port)),
and a partial fill is a state to unwind, not an error to ignore.

**Net-position risk.** The risk gate's whole safety argument is that it reasons
about **post-netting exposure**, not per-command names
([process.md](../concepts/architecture/process.md#the-risk-gate)) — and that is
exactly the property arbitrage needs, pointed at the basket. A market-neutral
two-leg arb is *long A, short B* of the same asset: leg-by-leg each looks like a
large concentrated position, but the **net** exposure is near zero. A gate that
judged legs independently would reject the arb under `RISK.GLOBAL_CONCENTRATION`
while a naked single leg passed — backwards. The gate must evaluate the
`MultiLegOrder` as one unit, netting offsetting legs of the same asset before
comparing to the concentration cap, and refuse to let a basket be *split* such
that only the risk-adding leg survives. This extends the existing
`ProvisionalState` netting from per-symbol to **per-asset-across-venues**.

**Latency and slippage in backtest.** Arb PnL is **execution-dominated**: the
gross edge is small and paid away in fees, slippage, and the time between seeing
the spread and both legs filling. A backtest that fills both legs at the
observed mid would manufacture profit that does not exist — the same lie the
`SimulatedBroker` already guards against by filling at the *next* bar's open with
pessimistic default fees and slippage
([egress.md](../concepts/architecture/egress.md#broker-implementations)). Arb
backtesting needs that discipline sharpened: per-venue latency, per-leg slippage,
and the risk that one leg fills and the other does not, all modelled and recorded
in run metadata so a promotion gate can hold the realized spread to a budget
(the `COMPARE.SLIPPAGE_EXCEEDED` tolerance already exists for exactly this kind
of guard).

## How it composes

Arbitrage is mostly an *assembly* of pieces that already exist or are already
planned — its value here is naming the seams:

- **Multi-position `Portfolio` (done).** The book is already a `Position` per
  `Symbol` over one shared cash balance
  ([portfolio.rs](../concepts/architecture/process.md#the-portfolio)), so both
  legs of an arb can live in **one book** and net against each other for
  exposure and equity. This is the single most important prerequisite, and it is
  built.
- **Entity resolution ([data-platform.md](data-platform.md)).** "The same asset
  from many sources/brokers" is the platform's canonical-symbology layer; a
  cross-venue detector is meaningless without it, and is its first real
  requirement rather than a nice-to-have.
- **`BrokerRouter` ([egress.md](../concepts/architecture/egress.md)).** Per-venue
  routing already exists — an `Order` carries its `Venue`, the router dispatches
  on it, and the same `dyn Broker` seam that gives backtest/live parity is what
  lets a two-leg arb hit two venues. Multi-leg is new *coordination* on top of an
  existing *routing* primitive, not new routing.
- **Multi-asset / multi-currency ([multi-asset.md](multi-asset.md)).** Triangular
  arb needs per-currency cash balances and an FX view; funding/basis needs the
  futures/perp instrument model. Both are phases of the multi-asset work, so
  those kinds of arbitrage are downstream of it.
- **L1/L2/L3 feeds ([market-data-levels.md](market-data-levels.md)).** The
  synchronized-book substrate. Cross-venue starts on L1 (top of book); sizing an
  arb to available depth is an L2 concern and waits on it.

## Phased build order

Each phase lands behind the compiler and the full test gate, and every phase but
the last places **no real orders** — the same staged-arming discipline the live
broker already enforces.

1. **Design (this document).** Name the shapes — synchronized multi-feed
   consumption, the `MultiLegOrder` basket, per-asset net-exposure risk,
   execution-aware backtest — and their dependencies. Nothing built.
2. **Cross-venue detector as a read-only signal.** Consume two L1 quote feeds
   for one entity-resolved asset, compute the fee-adjusted spread, and **publish
   it as a signal** — no orders, no `MultiLegOrder`, no broker. It is an ingress
   + analysis exercise that reuses the quote stream and the signal bus, so the
   detector can be observed and validated against live data long before it is
   trusted to trade. Freshness (`DATA.STALE_FEED`) and crossed-book handling live
   here.
3. **Paper multi-leg execution.** Introduce the `MultiLegOrder` basket, the
   per-asset net-exposure risk check, and partial-fill/unwind handling, executing
   the legs through the `PaperBroker` across venues via the `BrokerRouter` — real
   prices, simulated fills, no venue contact. This is where the execution-aware
   backtest model (latency, per-leg slippage, one-leg-fills risk) is built and
   its assumptions are recorded in run metadata. Still no real orders.
4. **Live.** Armed multi-leg placement across venues. This is gated behind the
   same arming machinery as any live order and inherits its current floor:
   armed submission is deliberately unbuilt (`LIVE.NOT_IMPLEMENTED`), so this
   phase cannot close before live single-leg placement does.

## Non-goals (for now)

- **Statistical / mean-reversion "arb"** (pairs trading, cointegration) — that
  is a *directional* strategy the existing bar pipeline already fits; this
  document is about **execution arbitrage** on a near-riskless pricing
  relationship.
- **Cross-venue inventory management and rebalancing** — moving coins between
  venues to keep both legs fundable is a real operational problem, out of scope
  until a detector and paper execution exist.
- **A cross-venue consolidated order book** — folding many venues' depth into one
  synthetic book is already a non-goal of
  [market-data-levels.md](market-data-levels.md#non-goals-for-now); arbitrage
  compares books, it does not merge them.
- **Sub-millisecond / co-located latency arbitrage** — the single-threaded,
  bar-and-event core is not an HFT engine and will not pretend to be one. The
  target is spreads that survive realistic latency and fees, not the ones that
  do not.
