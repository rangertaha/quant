# Backtesting

> **Status: built.** `quant backtest` runs on real stored bars with the fill
> model below (60bps fee, 5bps slippage, next-bar-open reference). Output is a
> plain-text summary; there is no tearsheet artifact. See [index.md](../../index.md).

The place backtests lie is the fill model. This document pins it down, because
"real fees and slippage" is not a specification.

## The fill model must be pessimistic and explicit

A strategy decides on bar *N* using that bar's close. Filling it *at* that
close is lookahead — you used information from the moment you claim to have
traded at. The conservative default:

| Aspect | Default | Rationale |
|---|---|---|
| Fill timing | **Next bar open** | You cannot trade at a price you used to decide |
| Slippage | Spread + configurable bps | Crossing the book is not free |
| Fees | Venue's taker fee | Maker fills need a resting order model |
| Partial fills | Off by default | Enable for size beyond typical bar volume |
| Stop vs target in one bar | **Stop wins** | Bar data cannot say which came first |

That last row matters more than it looks. When a single bar's range touches
both your stop and your take-profit, the bar tells you nothing about ordering.
Assuming the favorable one is how a losing strategy backtests profitably.

```rust
/// TEACHES (Rust): an `enum` with data per variant models a closed set of
/// choices exhaustively. `match` on it forces every new variant to be handled
/// at compile time — add `VolumeWeighted` later and the compiler lists every
/// site that must change. This is the core tool for making illegal states
/// unrepresentable.
pub enum FillModel {
    NextOpen { slippage_bps: u32 },
    NextOpenSpread { extra_bps: u32 },
    VolumeCapped { slippage_bps: u32, max_pct_of_bar: f64 },   // DEFAULT: 0.05
}

/// The whole struct is recorded and compared — not just the enum. Two runs
/// differing only in fee schedule or stop priority would otherwise compare as
/// identical and pass the guard that exists to prevent exactly that.
pub struct FillConfig {
    pub model:            FillModel,
    pub fee_schedule:     FeeScheduleId,   // dated + volume-tiered, not a constant
    pub partial_fills:    bool,
    pub stop_priority:    StopPriority,    // StopBeforeTarget by default
    pub gap_slippage_bps: u32,             // for stops that gap through
    pub rebalance_band_bps: u32,           // sizer deadband
}
```

**The active fill model is recorded in every run's `meta.json`.** Comparing two
runs with different fill models is comparing nothing, so `quant compare` refuses
unless they match.

## Individual vs portfolio backtest

A parity hole worth naming: bots validated individually do not see sleeve
interaction, netting, or the global risk tier. A portfolio of individually
profitable bots can behave differently in aggregate.

```mermaid
flowchart TB
    subgraph ind["INDIVIDUAL — research"]
        I1["one bot<br/>full capital<br/>no netting"]
    end
    subgraph pf["PORTFOLIO — required before live"]
        P1["all bots together"]
        P2["real sleeves"]
        P3["netting + shadow books"]
        P4["global risk tier"]
        P1 --- P2 --- P3 --- P4
    end
    ind -->|"shortlist"| pf
    pf -->|"gate"| LIVE["paper → live"]
```

```bash
quant backtest strategies/btc_sma.rhai --from 2023-01-01   # individual: research
quant backtest --portfolio strategies/ --from 2023-01-01   # all bots, real config
```

**Portfolio backtest is a promotion gate.** Individual results are hypotheses;
portfolio results are what you actually get.

## Validation, not just backtesting

A single backtest over one period is an anecdote.

- **Walk-forward** — fit on a window, test on the next, roll. Not one split.
  ```bash
  quant walkforward strategies/btc_sma.rhai --train 180d --test 60d --step 30d
  ```
- **Purged K-fold with embargo** — financial data is autocorrelated, so plain
  cross-validation leaks across fold boundaries. Purge overlapping samples and
  embargo a gap after each test fold.
- **Multiple-testing correction** — sweeping 500 parameter sets produces a
  great-looking best result from noise alone. Report the **Deflated Sharpe
  Ratio** and **PBO** (probability of backtest overfitting) alongside raw
  Sharpe.

A sweep produces *hypotheses*. Walk-forward decides. The system should make
that distinction structural: sweep results are not promotable, only
walk-forward results are.

## Metrics

Every run emits the same `metrics.json`:

```
returns      total, CAGR, per-period
risk         volatility, max drawdown, drawdown duration, VaR
risk-adj     Sharpe, Sortino, Calmar, Deflated Sharpe, PBO, n_trials
trades       count, win rate, avg win/loss, profit factor, expectancy
costs        total fees, total slippage, cost as % of gross P&L
exposure     time in market, avg/max position, concentration
```

**`costs` deserves its own attention.** A strategy whose edge is smaller than
its transaction costs looks profitable in a naive backtest and loses money
live. Reporting cost as a fraction of gross P&L makes that visible immediately.

## Determinism

Backtests are reproducible bit-for-bit: single-threaded core, `TestClock`
driven by event timestamps, no wall-clock reads, and any randomness seeded from
`meta.json`.

```rust
/// TEACHES (Rust): a trait with two implementations is how you swap behavior
/// without `if` statements threading through the codebase. `TestClock` reads
/// from replayed events; `LiveClock` reads the OS. Callers hold `&dyn Clock`
/// and cannot tell — and cannot accidentally call `SystemTime::now()`, because
/// nothing hands them that capability.
pub trait Clock: Send + Sync {
    fn now_ns(&self) -> u64;
}
```

Re-running the same command with the same data and config must produce a
byte-identical `trades.parquet`. A test asserts this; if it fails, something
non-deterministic crept into the core and every prior result is suspect.

## Performance target

**A one-year hourly backtest finishes in under a second.** Hard target. At one
second you explore freely; at thirty you batch your ideas; at two minutes you
stop iterating and start rationalizing whatever you already have.
