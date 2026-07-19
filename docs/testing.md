# Testing

> Status: design. See [index.md](index.md).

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

| Path | Line | Branch | Why |
|---|---|---|---|
| `core/` | **100%** | 100% | Domain types and the status catalogue. Cheap to cover, and everything depends on them. |
| `engine/` | **100%** | 100% | The money paths — sizer, risk gate, portfolio accounting, recovery. Nothing here may be untested. |
| `store/` | **100%** | 95% | Durability and replay. A gap here is a lost order. |
| `data/` `script/` | 95% | 90% | Indicators, catalogue, Rhai host API. |
| `venues/` | 85% | 80% | Network error paths need fault injection; the rest must be covered. |
| `server/` `cli/` | 90% | 85% | Handlers and argument parsing. |

**No exemptions without a comment.** An uncovered line carries
`// COVERAGE: <reason>` or CI fails. In practice the only legitimate reasons are
unreachable panics and third-party error variants that cannot be constructed.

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
