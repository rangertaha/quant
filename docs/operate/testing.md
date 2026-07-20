# Testing

> **Status: mixed.** 204 tests pass across unit tests and three integration
> suites (`tests/parity.rs`, `tests/recovery.rs`, `tests/supervisor.rs`). The
> `Broker` conformance suite described below **does not exist yet**, and neither
> does the `dependencies_point_inward()` architecture test.
> See [index.md](../index.md).

Two separate obligations. **Coverage** says every line ran. **Invariants** say
the system is correct. Coverage is necessary and nowhere near sufficient — a
test that executes a line and asserts nothing counts the same as one that would
catch a bug in it.

## What v1 got wrong

Not the amount of testing — the placement:

| v1 crate | Test lines | Carries |
|---|---|---|
| `quant-stream` | 221 | pure algorithms |
| `quant-engine` | 124 | pure algorithms |
| `quant-backtest` | 123 | pure algorithms |
| `quant-core` | **0** | every domain type |
| `quant-cli` | **0** (828 lines) | every real end-to-end path |
| `quant-handlers` | **0** | the only path touching real data |
| `quant-bus` | **0** | messaging |

Coverage was concentrated where testing was *easy*, not where being wrong was
*expensive*. The coverage policy below exists to make that inversion
impossible.

## Coverage policy

Enforced in CI via `cargo-llvm-cov`. Tiered, because a uniform target
incentivizes padding the cheap parts.

| Path | Line | Region | Why |
|---|---|---|---|
| `core/` | **100%** | 100% | Domain types and the status catalogue. Cheap to cover, and everything depends on them. |
| `engine/` | **100%** | 100% | The money paths — sizer, risk gate, portfolio accounting, recovery. Nothing here may be untested. |
| `store/` | **100%** | 95% | Durability and replay. A gap here is a lost order. |
| `data/` `script/` `plugins/process/strategy/` `backtest/` | 95% | 90% | Indicators, catalogue, Rhai host API, strategies, backtest engine. |
| `plugins/ingress/data_source/` `plugins/ingress/signal_source/` `plugins/egress/broker/` | 85% | 80% | Network error paths need fault injection; the rest must be covered. `signal_source/` is `http`/`ws` sources and `broker/` the live HMAC broker — network-bound like a venue. |
| `server/` `plugins/egress/notifier/` `main.rs` | 90% | 85% | Handlers, supervisor, jobs, notifiers, and the CLI dispatch. |

The gate is **per-module, not a flat workspace number** — `make coverage-check`
runs `scripts/coverage-check.sh`, which aggregates line/region counts per
top-level module — and per plugin *kind* under `plugins/`, so a network
`data_source` and a hand-written `strategy` keep their distinct tiers — and
checks each against its tier, so it names exactly which module is under rather
than hiding a money-path gap behind a padded average.

**No exemptions without a comment.** An uncovered line carries
`// COVERAGE: <reason>` or CI fails. In practice the only legitimate reasons are
unreachable panics and third-party error variants that cannot be constructed.

> **Current state (not yet met).** The tiers above are the target; several
> modules are under, chiefly where the fault-injection tests this document calls
> for are unwritten: `plugins/ingress/data_source/` (~74%), `server/` (~86%), `main.rs` (~24% — it is
> serve/paper I/O glue, and a candidate for extracting its logic into the lib so
> the tier becomes reachable). `make coverage-check` prints the full per-module
> table.

```bash
make coverage        # HTML report, opens locally
make coverage-check  # enforce the thresholds — what CI runs
```

## Invariants — the tests that actually matter

Line coverage would not demand a single one of these, and their absence is
invisible to it. Each is a named test that must exist.

### Parity

| Invariant | Test |
|---|---|
| Same script, same ticks → **identical target sequence** in live and replay | `verify_parity` — a byte-diff of the decision trace, not a statistic |
| All five ladder verbs reach the same `run()` | `all_verbs_share_one_runner` |
| Indicator UDWF output == incremental output | Generic over `inventory::iter::<IndicatorPlugin>()`, exact bit-equality, over real bars |
| Locally aggregated bars == the venue's official candle | Within tolerance; divergence raises `DATA.BAR_MISMATCH` |

### Accounting

| Invariant | Test |
|---|---|
| `sum(bot notional positions) == venue position` | After every fill, exact at 8dp |
| `sum(attributed fees) == venue fee` | Exact, per fill — pro-rata must not invent or lose fees |
| Realized + unrealized P&L reconciles to equity change | Property test over random fill sequences |
| A clamped or unfilled target moves **no** book | The spot-clamp phantom-P&L bug |

### Durability and recovery

| Invariant | Test |
|---|---|
| Snapshot == replay-from-genesis | Asserted before any truncation |
| `kill -9` at any point → restart → state matches | Fault injection at every await point in the order path |
| Every order is logged and fsynced **before** the broker is called | Injected crash between the two must leave a recoverable record |
| Replay never calls a broker | `Execution::Replay` has no broker to call — a compile-time property, asserted anyway |

### Safety

| Invariant | Test |
|---|---|
| `Broker::submit` is unreachable outside `engine::execution` | Module privacy makes it a compile error; CI greps as backstop |
| An empty **plugin** check list still rejects an over-limit order | The mandatory prelude cannot be disabled |
| Exposure-reducing orders are identified after netting, not by command name | Flattening a short-notional bot must be recognized as *increasing* |
| Dependencies point inward | `dependencies_point_inward` |
| A script cannot reach net, disk, env, or secrets | Sandbox escape attempts, each expected to fail |

### Determinism

| Invariant | Test |
|---|---|
| Same input → byte-identical `trades.parquet` | Run twice, diff |
| Event order is total | Property test: shuffle equal-timestamp events, assert identical output |
| Bot iteration order is stable across restarts | Sorted by `BotId` |

## The `Broker` conformance suite

*(Not yet implemented — designed below.)*

One suite, run against **every** `Broker` implementation — `SimulatedBroker`,
`PaperBroker`, `CoinbaseBroker`, and any venue added later.

That is the point. If `SimulatedBroker` passes a case that `CoinbaseBroker`
fails, **your backtest is modelling a broker that does not exist** — and that
divergence is exactly what the whole parity argument is meant to prevent. The
suite is the executable definition of the port; the trait signature is only its
shape.

Provenance: the cases below are derived from
[TradingView's Broker API](https://www.tradingview.com/charting-library-docs/latest/api/interfaces/Charting_Library.IBrokerTerminal/),
which enumerates what a broker contract must handle after many integrations.
We borrow the *checklist*, not the dependency — the vocabulary below is ours.

### Discovery — state that predates this process

The obligation v1 had no answer for. A broker must be able to report what
already exists, or restart and reconciliation are both blind.

| # | Case | Must hold |
|---|---|---|
| B1 | `open_orders()` after a restart | Returns orders placed by a previous process, including resting protective orders |
| B2 | `positions()` / `balances()` after a restart | Reflects venue truth, not our memory |
| B3 | An order we never placed appears | Surfaced, not ignored — adopted by `ClientOrderId` or reported as unknown |
| B4 | `balances()` with a resting stop | Reports the amount **on hold** separately from free balance |

### Lifecycle — every state reachable and reported

| # | Case | Must hold |
|---|---|---|
| B5 | Each `OrderStatus` is produced by some scenario | `New → PendingNew → Accepted → PartiallyFilled → Filled \| Canceled \| Rejected \| Expired` |
| B6 | Illegal transitions | Rejected, never silently applied |
| B7 | Partial fills | Emit **multiple** executions whose quantities sum exactly to the filled quantity |
| B8 | Cancel of a partially-filled order | The filled portion stays; only the remainder cancels |
| B9 | Fill and order updates are distinct events | An execution is its own record with its own price, qty and timestamp |

### Adversarial — what venues actually do

These are where adapters differ, and where money is lost.

| # | Case | Must hold |
|---|---|---|
| B10 | Ack arrives **after** our timeout | The order is not double-sent; `ClientOrderId` makes the retry idempotent |
| B11 | Duplicate fill delivered twice | Applied once — position does not double |
| B12 | Events arrive out of order (fill before ack) | Final state is correct regardless of arrival order |
| B13 | Reconnect mid-order | Order is rediscovered via `open_orders()`, not re-sent |
| B14 | Reject after partial fill | Filled portion retained, remainder rejected |
| B15 | Order below min notional | Rejected before submission, `RISK.BELOW_MIN_NOTIONAL` |
| B16 | Quantity finer than base precision | Rounded toward reducing exposure, never up |
| B17 | Price off tick size | Rounded to a valid tick, or rejected — never sent invalid |

### Accounting

| # | Case | Must hold |
|---|---|---|
| B18 | Fee reported with **currency** | A fee paid in base vs quote changes the resulting position |
| B19 | Fee in base asset | Position reflects the credited amount, not the ordered amount |
| B20 | `cancel_all(instrument)` | Cancels protective orders too, and acknowledges before the caller proceeds |
| B21 | Spot: sell exceeding free balance | Rejected locally, never sent |

### Running it

```rust
/// TEACHES (Rust): a generic test function over `B: Broker` runs the same
/// assertions against every implementation. Adding a venue means adding one
/// line here — and the suite immediately holds it to the same contract as
/// the simulator the backtests trust.
fn broker_conformance<B: Broker>(broker: B, caps: VenueCapabilities) { /* B1..B21 */ }

#[test] fn simulated() { broker_conformance(SimulatedBroker::new(), sim_caps()) }
#[test] fn paper()     { broker_conformance(PaperBroker::new(),     sim_caps()) }
#[test] #[ignore = "needs a paper API key"]
fn coinbase()          { broker_conformance(CoinbaseBroker::paper(), coinbase_caps()) }
```

The live-venue run is `#[ignore]`d so CI stays offline; it runs manually against
a paper key before any venue is promoted to live. **A venue that has not passed
the suite cannot be enabled for live trading** — `quant plugin test` checks for
a recorded pass.

Cases that a venue genuinely cannot exercise (no stop orders, say) are skipped
**via its declared `VenueCapabilities`**, never by editing the suite. A skip is
then a documented venue limitation rather than a hole someone opened.

## Property-based testing

Use `proptest` where the input space is large and the invariant is simple —
which is most of the accounting:

```rust
proptest! {
    /// TEACHES (Rust): a property test asserts a RELATIONSHIP over generated
    /// inputs rather than checking one example. Where an example test says
    /// "these three targets net to 0.17", this says "for ANY set of targets,
    /// the books sum to the venue position" — and prints the smallest failing
    /// case when it finds one.
    #[test]
    fn books_always_sum_to_venue_position(
        targets in prop::collection::vec(-1.0f64..1.0, 1..8),
        price in 1.0f64..100_000.0,
    ) {
        let (orders, books) = sizer.plan(&targets, price);
        prop_assert_eq!(books.iter().sum::<Decimal>(), venue_position(&orders));
    }
}
```

Good candidates: the sizer (netting, rounding, deadband, min-notional), fee
attribution, the order state machine (no illegal transition from any state),
and event ordering.

## Mutation testing

**This is what tells you whether the coverage number is real.** `cargo-mutants`
changes a `>` to `>=`, deletes a line, flips a boolean — then reruns the suite.
A mutant that survives is a line your tests execute but do not check.

```bash
make mutants   # engine/ and core/ only; the money paths
```

Target: **zero surviving mutants in `engine/risk/`, `engine/sizer.rs`, and
`engine/portfolio.rs`.** Elsewhere, surviving mutants are reviewed rather than
gated, since the runtime cost grows quickly.

A 100% coverage figure with surviving mutants in the risk gate is worse than an
honest 80%, because it produces confidence rather than caution.

## Fault injection

Network and crash paths cannot be covered by ordinary tests:

- **Venue faults** — a `FaultyBroker` decorator that injects timeouts, rejects,
  partial fills, duplicate fills, out-of-order events, and post-timeout
  acknowledgements. Every `VENUE.*` code needs a test that produces it.
- **Crash points** — a test harness that panics at each await in the order path
  and asserts recovery. This is how the log-before-dispatch ordering stays
  correct as the code changes.
- **Clock faults** — bars arriving late, out of order, or not at all
  (`DATA.STALE_FEED`).

## What is *not* tested

Stated explicitly so absence is a decision rather than an oversight:

- **Live venue behavior.** Tests that place real orders are `#[ignore]`d and run
  manually against a paper key. CI never touches a venue.
- **Rhai's own semantics.** We test our host API, not the interpreter.
- **DataFusion's SQL.** We test our UDWFs.

## Running it

```bash
make test            # unit + integration
make coverage-check  # tiered thresholds, fails CI on a regression
make mutants         # mutation testing, money paths
make check           # fmt + clippy + test + coverage + docs
```

Coverage may **never decrease** on a pull request. A drop is either a missing
test or a deliberate, commented exemption.
