# Multi-asset support

> **Status: ○ design, phase 1 starting.** The core is **crypto-spot-only** today:
> `Symbol` is a validated `BASE-QUOTE` string, there is no asset-class model, and
> portfolio PnL is linear spot (`equity = cash + qty × price`). This document is
> the plan to generalize the domain to **Crypto · Forex · Futures · Options ·
> Equities · Prediction markets** and beyond, built class by class. Part of
> [planning/](roadmap.md);
> composes with [data-platform.md](data-platform.md) and the multi-currency work.

## The problem

Everything below `core` assumes one asset class:

- **`Symbol(String)`** — just `"BTC-USD"` (needs a `-`). No class, no strike,
  no expiry, no underlying, no contract multiplier.
- **`Portfolio`/`Position`** — untagged `Decimal`s; `equity = cash + qty × price`.
  Correct for spot; **wrong for options** (nonlinear premium) and **futures**
  (margin, mark-to-market, contract multiplier).
- **`Sizer`** — `qty = equity × target / price`. No notion of contract size,
  margin, or premium.

So supporting more asset classes is a **domain generalization**, not a toggle.

## What each class needs

| Class | Model additions | Accounting |
|---|---|---|
| **Crypto spot** ✅ | base · quote | linear `qty × price` (have it) |
| **Forex** | base/quote **currencies** first-class, pip, lot, leverage | spot-like, but needs **multi-currency** (base/reporting ccy + FX) |
| **Futures** | **expiry**, **contract multiplier**, margin, tick value | margin + **daily mark-to-market**; notional `qty × mult × price` |
| **Options** | **underlying · strike · expiry · call/put**, multiplier, greeks | **nonlinear** — premium, exercise/assignment; PnL ≠ `qty × price` |
| **Equities** | exchange, ticker, **corporate actions** (splits/dividends), lot | linear + adjustments |
| **Prediction markets** | **event/outcome**, resolution date, **bounded payout** (binary 0/1, or scalar range) | payout-based — value settles to the outcome, not `qty × price`; mark at last/mid until resolution |

## The model

Introduce a first-class **`Instrument`** that carries the class and its
attributes, with `Symbol` staying the human/wire identifier.

```rust
enum AssetClass { Crypto, Forex, Future, Option, Equity }   // extensible

struct Instrument {
    symbol: Symbol,          // "BTC-USD", "AAPL240119C00150000", …
    class: AssetClass,
    quote: Currency,         // the currency price is denominated in
    base: Option<Currency>,  // spot/forex base; None for single-legged
    // class-specific (None unless the class uses them):
    multiplier: Decimal,     // 1 for spot; contract size for futures/options
    expiry: Option<Date>,    // futures/options
    strike: Option<Price>,   // options
    right: Option<Right>,    // Call | Put (options)
    underlying: Option<Symbol>,
}
```

Accounting and sizing **dispatch on `class`** — a `PnL`/valuation strategy per
class (spot-linear, futures-margin/MtM, option-premium). This is where the real
work is: today `Portfolio`/`Sizer` hardcode the spot rule.

## How it composes

- **Multi-currency** — Forex and options need `Currency` as a type, a configured
  **base/reporting currency**, and an **FX-rate source** (an *ingress* plugin).
  Multi-asset and multi-currency are one effort; do currency inside the Forex
  phase.
- **Data platform** — `asset_class` is one of the envelope's **tags/dimensions**
  ([data-platform.md](data-platform.md)); the catalogue partitions on it, and
  symbology/aliases resolve through the (planned) entity layer.
- **UI** — the desktop app already has data-type filters (Stocks/Crypto/Forex/…
  from the TradingView analysis); the symbol model surfaces `AssetClass`.

## Phased build order

Each phase lands behind the compiler + full test gate, money-path first-class.

1. **Vocabulary (done)** — added `AssetClass` (core), inferred from a
   `Symbol` (default `Crypto`, so behavior is unchanged), serde + `FromStr` +
   `as_str`, and tests. Purely additive; nothing consumes it destructively yet.
   Lets the catalogue/UI/config start carrying the class as a dimension.
2. **`Instrument` + `Currency` + FX + multi-position book** — landed: `Currency`
   (validated code), the `Instrument` struct above with `from_symbol` (spot
   shape), `[account].base_currency` in config, an `FxRates` conversion table
   (`core::fx`), and `Portfolio::equity_in` reporting equity in the base currency
   — identity when `quote == base`, so the crypto-spot USD path is unchanged.
   Also landed: `Portfolio` is now **multi-position** — a `Position` per `Symbol`
   over one shared cash balance; `apply` routes each fill by `fill.symbol`,
   `equity(mark)` sums every leg (single-instrument callers pass `|_| price`), and
   the supervisor seeds a real position instead of poking `book.qty`. **Still
   pending here:** per-currency **cash** balances and a live **FX ingress source**
   (a plugin) populating `FxRates` — so an account can hold genuinely mixed-quote
   positions and report one converted equity. Kept spot valuation; no
   options/futures math yet.
3. **Futures** — `multiplier`, `expiry`, margin + mark-to-market in a
   class-aware `Portfolio`. Notional and sizing respect contract size.
4. **Options** — `strike`/`right`/`underlying`, option symbology, premium-based
   PnL, exercise/assignment; greeks as indicators. The largest, last.
5. **Equities & others** — corporate-action adjustments; **prediction markets**
   (`PredictionMarket` — bounded/payout settlement) and further classes slot into
   the same `AssetClass` + valuation-strategy seam. The `PredictionMarket` variant
   exists in `core` today (descriptive only); its payout valuation lands here.

## Non-goals (for now)

Full options pricing/greeks engine, cross-margining, and portfolio-margin
netting are out of scope for the initial phases — they layer on once the
class-aware valuation seam exists.
