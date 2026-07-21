# Built-ins catalogue — 25 of 107

> Mirrors TV docs: **UI Elements → Indicators → Indicators List** (the official
> built-in study list — 107 named studies, reproduced in full below).

Every row below is (or becomes) exactly one `IndicatorDef` in
`ui/src/lib/indicatorRegistry.ts` — menu, palette, chart pane, data window, and
object tree pick it up with zero component changes. Row names are TV's **exact
display names** from the Indicators List page; common aliases in parentheses.
Checked = shipped today. ★ = member of the **priority next 15** (milestone F3's
first batch). Categories are ours (TV's dialog lists alphabetically; our menu
groups by family).

![Coverage per category](builtins-catalogue.svg)

## Coverage summary

| Category | Done | Total | Status |
|---|---|---|---|
| Moving Averages | 4 | 22 | 🟡 |
| Oscillators | 9 | 27 | 🟡 |
| Trend | 3 | 17 | 🟡 |
| Volatility | 5 | 18 | 🟡 |
| Volume | 4 | 13 | 🟡 |
| Price & statistical | 0 | 4 | ⛔ |
| Breadth & multi-symbol | 0 | 6 | ⛔️ext |
| **Total** | **25** | **107** | 🟡 |

## Moving Averages — 4/22

- [x] Moving Average (SMA)
- [x] Moving Average Exponential (EMA)
- [x] Moving Average Weighted (WMA)
- [x] Hull Moving Average
- [ ] Smoothed Moving Average (SMMA / RMA)
- [ ] Double EMA
- [ ] Triple EMA
- [ ] Moving Average Double
- [ ] Moving Average Triple
- [ ] Moving Average Adaptive (KAMA)
- [ ] Moving Average Hamming
- [ ] Moving Average Multiple ★ (the "MA Ribbon")
- [ ] Guppy Multiple Moving Average
- [ ] Arnaud Legoux Moving Average
- [ ] Least Squares Moving Average
- [ ] McGinley Dynamic
- [ ] VWMA
- [ ] MA Cross
- [ ] EMA Cross
- [ ] MA with EMA Cross
- [ ] Envelopes ★ (the "MA Envelopes")
- [ ] Moving Average Channel

## Oscillators — 9/27

- [x] Relative Strength Index
- [x] MACD
- [x] Stochastic
- [x] Momentum
- [x] Rate Of Change
- [x] Commodity Channel Index
- [x] Williams %R
- [x] Awesome Oscillator
- [x] Ultimate Oscillator
- [ ] Stochastic RSI
- [ ] Connors RSI
- [ ] Chande Momentum Oscillator
- [ ] TRIX ★
- [ ] Know Sure Thing ★
- [ ] Coppock Curve
- [ ] Detrended Price Oscillator
- [ ] Fisher Transform
- [ ] Relative Vigor Index
- [ ] SMI Ergodic Indicator/Oscillator
- [ ] Elder's Force Index ★
- [ ] Chaikin Oscillator ★
- [ ] Balance of Power
- [ ] True Strength Indicator
- [ ] Price Oscillator (PPO)
- [ ] Accelerator Oscillator
- [ ] Chop Zone
- [ ] Trend Strength Index

## Trend — 3/17

- [x] Average Directional Index
- [x] SuperTrend
- [x] Parabolic SAR
- [ ] Ichimoku Cloud ★
- [ ] Aroon ★
- [ ] Vortex Indicator ★
- [ ] Directional Movement (+DI/−DI, separate from the ADX line)
- [ ] Zig Zag ★
- [ ] Linear Regression Curve ★
- [ ] Linear Regression Slope
- [ ] Pivot Points Standard ★ (its `Type` input covers Traditional / Fibonacci / Woodie / Classic / DM / Camarilla — one def, one variant param)
- [ ] Williams Alligator
- [ ] Williams Fractal
- [ ] Chande Kroll Stop
- [ ] Price Channel
- [ ] Accumulative Swing Index
- [ ] Majority Rule

## Volatility — 5/18

- [x] Bollinger Bands
- [x] Average True Range
- [x] Keltner Channels
- [x] Donchian Channels
- [x] Standard Deviation
- [ ] Bollinger Bands %B
- [ ] Bollinger Bands Width
- [ ] Historical Volatility
- [ ] Chaikin Volatility
- [ ] Choppiness Index
- [ ] Mass Index
- [ ] Standard Error
- [ ] Standard Error Bands ★
- [ ] Relative Volatility Index
- [ ] Volatility Close-to-Close
- [ ] Volatility Zero Trend Close-to-Close
- [ ] Volatility O-H-L-C
- [ ] Volatility Index

## Volume — 4/13

- [x] VWAP
- [x] On Balance Volume
- [x] Money Flow Index
- [x] Chaikin Money Flow
- [ ] Volume (the plain volume study — ours is baked into the chart, not a def)
- [ ] Volume Profile Visible Range ★ (VPVR)
- [ ] Volume Profile Fixed Range
- [ ] Accumulation/Distribution
- [ ] Price Volume Trend
- [ ] Net Volume
- [ ] Ease of Movement ★
- [ ] Klinger Oscillator
- [ ] Volume Oscillator

## Price & statistical — 0/4

- [ ] Average Price
- [ ] Median Price
- [ ] Typical Price
- [ ] 52 Week High/Low

## Breadth & multi-symbol — 0/6 · ⛔️ext

All six need a second series (another symbol or market breadth) — blocked on
the multi-symbol feed ([02-datafeed](../02-datafeed/README.md)) and the
compare/second-series plumbing noted in
[custom-studies.md](custom-studies.md).

- [ ] Advance/Decline
- [ ] Correlation Coefficient
- [ ] Correlation - Log
- [ ] Rank Correlation Index
- [ ] Ratio
- [ ] Spread

## Beyond the official list (not counted above)

Popular on tradingview.com but **not** in the Charting Library's built-in list;
optional extras once their families ship: Elder Ray (Bull/Bear Power), Gator
Oscillator, Anchored VWAP (TV ships it as a drawing tool — see
[05-drawings](../05-drawings/README.md)), smoothed-OBV variants (an input on
OBV, not a study).

## Priority next 15 (F3 batch 1)

Matches the roadmap's F3 list, restated in exact TV names:

1. Ichimoku Cloud
2. Pivot Points Standard (all pivot types via the `Type` input)
3. Zig Zag
4. Volume Profile Visible Range
5. Linear Regression Curve
6. Aroon
7. Vortex Indicator
8. TRIX
9. Know Sure Thing
10. Elder's Force Index
11. Chaikin Oscillator
12. Ease of Movement
13. Envelopes
14. Moving Average Multiple
15. Standard Error Bands

## Plan

1. **Batch 1 — priority 15** (above). Needs the F3 renderer additions from
   [custom-studies.md](custom-studies.md): filled areas between plots (Ichimoku
   cloud, Envelopes, Standard Error Bands), horizontal-level series (Pivot
   Points), swing-point polyline (Zig Zag), plot offset (Ichimoku's displaced
   spans), and a per-price histogram (`render: 'histogram-y'`, Volume Profile).
2. **Batch 2 — MA family completion** (the 18 unchecked MA rows): pure
   one-liners reusing `oneLine()` plus cross-marker support for the three Cross
   defs; an afternoon of math.
3. **Batch 3 — oscillator completion** (18 rows, Stochastic RSI → Trend
   Strength Index): all `pane: 'lower'` single- or dual-line; Fisher/Klinger/
   SMI Ergodic need care on seed values.
4. **Batch 4 — remainder** (volatility 12, volume 8, trend leftovers, price &
   statistical 4). Williams Fractal and MA/EMA Cross need marker plots (F4
   shapes machinery, see [custom-studies.md](custom-studies.md)).
5. **Batch 5 — breadth & multi-symbol** stays ⛔️ext until a second-series feed
   exists; revisit alongside `context.new_sym` parity in
   [custom-studies.md](custom-studies.md).
6. Each batch lands with reference-value tests against known series (same
   fixtures the engine's `udwf.rs` tests use, keeping client/engine parity
   honest — see [custom-studies.md](custom-studies.md)).

**Done when:** all 107 rows are checked or explicitly ⛔️ext, each shipped row is
one `IndicatorDef` under its exact TV display name, visible in menu/palette/
data window/object tree with zero component changes, and the coverage summary
reads 100% minus the ⛔️ext rows.
