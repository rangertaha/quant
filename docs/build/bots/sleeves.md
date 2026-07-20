# Bots — Sleeves, risk tiers, and indicators

> Part of the [bots](index.md) section. See the [docs index](../../index.md).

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

