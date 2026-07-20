# Architecture — Where the Code Differs

> Part of the [architecture](index.md) section. See the [docs index](../../index.md).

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
