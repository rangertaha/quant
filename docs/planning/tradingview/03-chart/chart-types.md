# Chart types — the 15-type target

> Mirrors TV docs: **Chart Area → Chart** (series styles). Roadmap milestone **F6**.

![Chart types small multiples](chart-types.svg)

## TV feature surface

- **Time-bucketed styles**: Bars, Candles, Hollow candles, Line, Line with
  markers, Step line, Area, HLC area, Baseline, Columns, High-low, Heikin Ashi.
- **Price-derived styles** (x-axis advances on *price movement*, not clock
  time): **Renko, Kagi, Point & Figure, Line Break, Range** — each with params
  (box size, reversal amount, ATR vs. traditional sizing, number of lines).
- Per-style settings tab in the chart settings dialog.

## Our state

10 of 15 as `ChartTypeDef` entries in `ui/src/lib/chartTypeRegistry.ts` — ✅
**candles, hollow, heikin, bars, highlow, line, step, area, baseline, columns**.
Each declares glyph/title/`shape`, a bar→point transform (`ohlcData` /
`valueData` / `heikinData` inline; `columnsData` / `highLowData` in
`ui/src/lib/chartTransforms.ts`), and a palette-aware `addTo`. The switcher in
`TopToolbar` and the main series in `Chart.tsx` both derive from the registry.

Missing — ⛔ the five price-derived types. They need machinery the current
transforms don't have: **re-bucketing** (N input bars → M output boxes, M ≠ N),
**per-type params**, and a sane story for a **non-time x-axis**.

## Plan

1. **Extend `ChartTypeDef`** in `chartTypeRegistry.ts` (existing entries keep
   working with `params: []`):

   ```ts
   interface ChartTypeParam {
     id: string; label: string;
     kind: 'number' | 'select';
     default: number | string; options?: string[];   // e.g. 'atr' | 'traditional'
   }
   interface ChartTypeDef {
     // …existing fields…
     params?: ChartTypeParam[];
     toData(bars: Bar[], params: Record<string, number | string>): SeriesPoint[];
   }
   ```

2. **Transforms** in `chartTransforms.ts`, one pure function each, unit-tested
   against known fixtures:
   - `renkoData(bars, { box, method: 'traditional' | 'atr', atrLength })`
   - `kagiData(bars, { reversal, method })` — yang/yin segments
   - `pnfData(bars, { box, reversal })` — X/O columns
   - `lineBreakData(bars, { lines })` — default 3-line break
   - `rangeData(bars, { range })`

3. **Rendering** — reuse series where possible: Renko / Line Break / Range map
   onto `CandlestickSeries` (wickless bricks); Kagi is two `LineSeries` (thick
   yang, thin yin); Point & Figure needs a lightweight-charts **custom series**
   (`ICustomSeriesPaneView`) drawing X/O glyphs per column.

4. **Params dialog** — `tv/ChartTypeParamsDialog.tsx`, generic over
   `ChartTypeParam[]` (same pattern as the indicator inputs tab). Opened from a
   gear beside the type switcher and from `ChartSettingsModal`; values persist
   in `ChartSettings` (`lib/chartConfig.ts`) and ride the layout document (F1).

5. **Non-time x-axis semantics** — synthetic boxes don't own real clock times,
   but lightweight-charts requires monotonic timestamps, and RangeBar/replay
   assume them:
   - Each output box carries the **timestamp of the source bar that completed
     it**; multiple boxes from one bar get nudged by +1s to stay monotonic.
   - `RangeBar` filters **source bars before** `toData`, so "1M of Renko" means
     bricks formed from the last month — matching TradingView.
   - `ReplayBar` truncates source bars, then re-runs `toData`, so a partially
     formed brick correctly un-forms when stepping back.
   - Crosshair/legend show the completing bar's OHLC (the data window already
     reads from the hovered point).

6. **Later (not F6)**: server-side aggregation of these transforms in
   `src/server` for very long histories — an optimization, not a blocker; the
   client transforms are the reference implementation.

**Done when:** all five types are single registry entries rendering from real
`/bars` data with a working params dialog, RangeBar and replay behave sanely on
the non-time axis, and switching among all 15 types never touches `Chart.tsx`.
