# Built-ins catalogue — 25 of ~100

> Mirrors TV docs: **UI Elements → Indicators** (the built-in study list).

Every row below is (or becomes) exactly one `IndicatorDef` in
`ui/src/lib/indicatorRegistry.ts` — menu, palette, chart pane, data window, and
object tree pick it up with zero component changes. Checked = shipped today.
★ = member of the **priority next 15** (milestone F3's first batch).

![Coverage per category](builtins-catalogue.svg)

## Coverage summary

| Category | Done | Total | Status |
|---|---|---|---|
| Moving Averages | 4 | 14 | 🟡 |
| Oscillators | 9 | 25 | 🟡 |
| Trend | 3 | 16 | 🟡 |
| Volatility | 5 | 12 | 🟡 |
| Volume | 4 | 13 | 🟡 |
| Breadth & statistical | 0 | 4 | ⛔ |
| **Total** | **25** | **84** | 🟡 |

TradingView's "~100" also counts candlestick-pattern studies and thin variants
of rows below; this table is the deduplicated feature surface we target.

## Moving Averages — 4/14

- [x] SMA
- [x] EMA
- [x] WMA
- [x] HMA (Hull)
- [ ] DEMA
- [ ] TEMA
- [ ] ALMA (Arnaud Legoux)
- [ ] LSMA (Least Squares)
- [ ] McGinley Dynamic
- [ ] SMMA (RMA)
- [ ] VWMA
- [ ] MA Envelopes ★
- [ ] MA Ribbon ★
- [ ] MA Cross

## Oscillators — 9/25

- [x] RSI
- [x] MACD
- [x] Stochastic
- [x] Momentum
- [x] Rate of Change (ROC)
- [x] CCI
- [x] Williams %R
- [x] Awesome Oscillator
- [x] Ultimate Oscillator
- [ ] Stochastic RSI
- [ ] Connors RSI
- [ ] Chande Momentum Oscillator
- [ ] TRIX ★
- [ ] KST (Know Sure Thing) ★
- [ ] Coppock Curve
- [ ] DPO (Detrended Price Oscillator)
- [ ] Fisher Transform
- [ ] RVI (Relative Vigor Index)
- [ ] SMI (Stochastic Momentum Index)
- [ ] Elder Force Index ★
- [ ] Elder Ray (Bull/Bear Power)
- [ ] Chaikin Oscillator ★
- [ ] Balance of Power
- [ ] TSI (True Strength Index)
- [ ] PPO (Percentage Price Oscillator)

## Trend — 3/16

- [x] ADX
- [x] SuperTrend
- [x] Parabolic SAR
- [ ] Ichimoku Cloud ★
- [ ] Aroon ★
- [ ] Vortex ★
- [ ] DMI (+DI/−DI, separate from ADX line)
- [ ] ZigZag ★
- [ ] Linear Regression Channel ★
- [ ] Pivot Points — Standard ★
- [ ] Pivot Points — Fibonacci ★
- [ ] Pivot Points — Camarilla ★
- [ ] Pivot Points — Woodie ★
- [ ] Williams Alligator
- [ ] Williams Fractals
- [ ] Gator Oscillator

## Volatility — 5/12

- [x] Bollinger Bands
- [x] ATR
- [x] Keltner Channels
- [x] Donchian Channels
- [x] Standard Deviation
- [ ] Bollinger Bands %B
- [ ] Bollinger Bands Width
- [ ] Historical Volatility
- [ ] Chaikin Volatility
- [ ] Choppiness Index
- [ ] Mass Index
- [ ] Standard Error Bands ★

## Volume — 4/13

- [x] VWAP
- [x] OBV
- [x] Money Flow Index (MFI)
- [x] Chaikin Money Flow (CMF)
- [ ] Volume Profile / VPVR ★
- [ ] Accumulation/Distribution Line
- [ ] Price Volume Trend (PVT)
- [ ] Net Volume
- [ ] Ease of Movement ★
- [ ] Klinger Oscillator
- [ ] OBV variants (smoothed / signal line)
- [ ] Volume Oscillator
- [ ] Anchored VWAP

## Breadth & statistical — 0/4

- [ ] Advance/Decline
- [ ] Correlation Coefficient
- [ ] Ratio / Spread
- [ ] 52-Week High/Low

## Priority next 15 (F3 batch 1)

Matches the roadmap's F3 list; the Pivot Points family counts once (one
`compute` with a `variant` param, four menu entries).

1. Ichimoku Cloud
2. Pivot Points (Standard / Fibonacci / Camarilla / Woodie)
3. ZigZag
4. Volume Profile (VPVR)
5. Linear Regression Channel
6. Aroon
7. Vortex
8. TRIX
9. KST
10. Elder Force Index
11. Chaikin Oscillator
12. Ease of Movement
13. MA Envelopes
14. MA Ribbon
15. Standard Error Bands

## Plan

1. **Batch 1 — priority 15** (above). New `compute` shapes needed: multi-band
   fills (Ichimoku cloud, envelopes, error bands), horizontal-level series
   (pivots), swing-point polyline (ZigZag), and a per-price histogram (Volume
   Profile — the one renderer that isn't a `NamedSeries` line; add a
   `render: 'histogram-y'` series kind).
2. **Batch 2 — MA family completion** (DEMA/TEMA/ALMA/LSMA/McGinley/SMMA/VWMA/
   MA Cross): pure one-liners reusing `oneLine()`; an afternoon of math.
3. **Batch 3 — oscillator completion** (Stoch RSI → PPO): all `pane: 'lower'`
   single- or dual-line; Fisher/Klinger/SMI need care on seed values.
4. **Batch 4 — remainder** (volatility derivatives, volume family, Alligator/
   Fractals, breadth). Breadth rows are ⛔️ext until a multi-symbol/constituent
   feed exists (see [02-datafeed](../02-datafeed/README.md)).
5. Each batch lands with reference-value tests against known series (same
   fixtures the engine's `udwf.rs` tests use, keeping client/engine parity
   honest — see [custom-studies.md](custom-studies.md)).

**Done when:** every unchecked row above is one `IndicatorDef` (or explicitly
marked ⛔️ext), visible in menu/palette/data window/object tree with zero
component changes, and the coverage summary reads 100% minus the ⛔️ext rows.
