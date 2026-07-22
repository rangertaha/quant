# CLI — The Ladder

> Part of the [CLI](index.md) section. See the [docs index](../../index.md).

### Two ways to run the ladder, and the difference matters

```bash
quant backtest strategies/btc_sma.rhai    # a FILE — defaults, full capital, no sleeve
quant bot backtest btc_sma                # a REGISTERED BOT — its instrument,
                                          # sleeve, allocation and params
```

The script-path form is for iterating on a file that is not registered yet —
fast, no config, no allocation. The bot-scoped form runs what would actually
happen in production, because it applies the bot's configured sleeve.

**This distinction is the point.** A strategy that looks good at full capital
can behave differently at a 40% sleeve once the sizer's deadband and
min-notional gate apply. `quant bot backtest` is therefore the form that
matters before promotion; `quant backtest <file>` is the development loop.

Both reach the same `run()` function — a test proves it, so the two forms
cannot fork the pipeline.

## The ladder

Five rungs, each a stricter test than the last. Everything left of the wall runs
on simulated fills; only `live` moves money — and it swaps just the clock and
the broker to get there.

```mermaid
flowchart LR
    subgraph sim["no money at risk — simulated fills"]
        direction LR
        V["validate<br/><i>would it be accepted?</i>"] --> B["backtest<br/><i>in-sample</i>"]
        B --> F["foretest<br/><i>held-out</i>"] --> P["paper<br/><i>live feed</i>"]
    end
    P ==>|"the wall"| L["live<br/><b>real money</b>"]
```

Only `backtest` and `paper` run today; the rest is designed — see
[What is implemented](index.md#what-is-implemented).

| Verb | Clock | Broker | Data | Money |
|---|---|---|---|---|
| `validate` | — | — | checks only, no run | no |
| `backtest` | `TestClock` | `SimulatedBroker` | historical, **in-sample** | no |
| `foretest` | `TestClock` | `SimulatedBroker` | historical, **held-out** | no |
| `paper` | `LiveClock` | `PaperBroker` | live feed | no |
| `live` | `LiveClock` | `CoinbaseBroker` | live feed | **yes** |

`validate` runs exactly the checks `POST /bots` performs — compiles, checks
config against the schema, verifies instrument and timeframe against venue
capabilities, confirms *converged* warm-up history, resolves signals, rejects
publish/subscribe cycles. It answers "would this be accepted?" without running.

`foretest` is `backtest` over a **hold-out range the sweep is not permitted to
read**. The run registry carries `n_trials` forward so deflated Sharpe is
computed against the cumulative trial count across everything that has touched
that range.

`paper` and `live` take no range — they run forward from now. They also share
one fill-timing model: fills reference the just-closed bar's **close** (in real
time you act on the bar you just observed), while `backtest`/`foretest`
reference the **next** bar's open (no lookahead in historical replay) — see
[fill timing by mode](../../concepts/architecture/parity.md#fill-timing-by-mode).

### Script-path form vs bot-scoped form

Every ladder verb has a bot-scoped twin. They differ only in where config comes
from:

```bash
quant backtest strategies/btc_sma.rhai    # a FILE — defaults, full capital
quant bot backtest btc_sma                # a REGISTERED BOT — its instrument,
                                          # sleeve, allocation, params
```

**Run the bot-scoped form before promotion.** A strategy that looks good at full
capital can behave differently at a 40% sleeve, because sleeve size changes what
the sizer's deadband and min-notional gate actually do — a $4 rebalance inside a
$800 sleeve is dropped, where the same signal at full capital trades. The
script-path form is the development loop; the bot-scoped form is what production
will do.

Both reach the same `run()` below, and a test proves it, so the two forms cannot
fork the pipeline.

> **Not implemented.** The real entry point is
> `backtest::run(&[Bar], &mut dyn Strategy, &BacktestConfig) -> Result<BacktestResult>`
> — no clock or broker injection, no `RunId`. `quant paper` runs its own inline
> loop and does *not* call it, so the "all verbs reach one function" invariant
> is currently unenforced. Collapsing these two paths is the work that makes the
> signature below real.

```rust
/// TEACHES (Rust): every ladder verb builds the same call. The trait objects
/// are the ONLY difference between backtesting and trading real money — the
/// design's central claim made literal rather than asserted. A test proves all
/// five verbs reach this function, so a future verb cannot fork the pipeline.
fn run(
    script: &Path,
    range:  Option<TimeRange>,
    clock:  Box<dyn Clock>,
    broker: Box<dyn Broker>,
    source: EventSource,
) -> Result<RunId>
```

`live` additionally requires every gate in [security.md](../../operate/security.md) — kill
switch off, `live.enabled`, dry-run disarmed, credentials present and tested,
instance lock acquired — and refuses a config that has not cleared its
promotion gates (`LIVE.GATES_NOT_CLEARED`).
