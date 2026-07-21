# Chart types — the 15-type target

> Mirrors TV docs: **Chart Area → Chart** (series styles). Roadmap milestone **F6**.

![Chart types small multiples](chart-types.svg)

## TV feature surface

- **Time-bucketed styles**: Bars, Candles, Hollow candles, Line, Line with
  markers, Step line, Area, HLC area, Baseline, Columns, High-low, Heikin Ashi.
  (TV also ships **Volume candles** and **HLC bars**; both are outside our
  15-type target — optional later registry entries, no new machinery.)
- **Price-derived styles** (x-axis advances on *price movement*, not clock
  time): **Renko, Kagi, Point & Figure, Line Break, Range** — each with params
  (box size, reversal amount, ATR vs. traditional sizing, number of lines).
- Per-style settings tab in the chart settings dialog; every style has an
  override group under `mainSeriesProperties.<style>Style` (`candleStyle`,
  `hollowCandleStyle`, `haStyle`, `barStyle`, `lineStyle`, `steplineStyle`,
  `lineWithMarkersStyle`, `areaStyle`, `hlcAreaStyle`, `baselineStyle`,
  `columnStyle`, `hiloStyle`, `renkoStyle`, `pbStyle` (Line Break),
  `kagiStyle`, `pnfStyle`) — colors plus the `inputs.*` params below.
- **Session breaks** — vertical dashed lines at session boundaries on
  intraday charts (`ChartSessionBreaksToggleVisibility` action, session
  metadata from the symbol).

### Per-style parameters (TV names and defaults)

**Renko** (`mainSeriesProperties.renkoStyle.inputs`)

| Param | Values | Default | Notes |
|---|---|---|---|
| Box size assignment method (`style`) | `ATR` · `Traditional` · `Percentage (LTP)` | `ATR` | how brick height is chosen |
| ATR length (`atrLength`) | int | 14 | look-back for the ATR method |
| Box size (`boxSize`) | number | — | absolute brick height (Traditional) |
| Percentage | % of last traded price | 1% | LTP method |
| Source (`sources`) | `Close` · `OHLC` | `Close` | prices that form/complete bricks |
| Wicks (`wicks`) | bool | on | show intra-brick excursion wicks |

Brick rules: a new brick forms only when price moves ≥ one box beyond the last
brick; corners touch; one brick per vertical column; a reversal needs 2×box.
TV also styles *projection* (in-progress) bricks separately — our replay bar
gives the same "un-forming brick" behavior for free.

**Kagi** (`mainSeriesProperties.kagiStyle.inputs`)

| Param | Values | Default | Notes |
|---|---|---|---|
| Line calculation method (`style`) | `ATR` · `Traditional` · `Percentage (LTP)` | `ATR` | how reversal size is chosen |
| ATR length (`atrLength`) | int | 14 | |
| Reversal amount (`reversalAmount`) | number | — | move needed to draw an opposite line (Traditional) |
| Percentage | % of last close | 1% | LTP method |

Line rules: thick **yang** line once price exceeds the previous shoulder
(high), thin **yin** once it drops below the previous waist (low) — the
transform emits segments tagged yang/yin so the renderer can vary width.

**Point & Figure** (`mainSeriesProperties.pnfStyle.inputs`)

| Param | Values | Default | Notes |
|---|---|---|---|
| Box size assignment method (`style`) | `ATR` · `Traditional` · `Percentage (LTP)` | `ATR` | |
| ATR length (`atrLength`) | int | 14 | |
| Box size (`boxSize`) | number | 1 | height of one X/O |
| Reversal amount (`reversalAmount`) | int (boxes) | 3 | boxes of counter-move to start a new column |
| Source (`sources`) | `Close` · `High/Low` | `Close` | |
| One step back building (`oneStepBackBuilding`) | bool | off | 1-box reversals may share a column |

Column rules: a column is all-X (up) or all-O (down); X and O columns strictly
alternate.

**Line Break** (`mainSeriesProperties.pbStyle.inputs`)

| Param | Values | Default | Notes |
|---|---|---|---|
| Number of line (`lb`) | int | 3 | new opposite line only when close breaks the extreme of the last *N* lines |
| Source | `Close` | `Close` | |

**Range** (Trading-Platform-only style in TV; we ship it anyway)

| Param | Values | Default | Notes |
|---|---|---|---|
| Range | int (ticks) | 10 | price span each bar covers |
| Phantom bars | bool | off | fill price gaps with synthetic bars |
| Thin bars | bool | on | render style |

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
   against known fixtures, taking the TV param set from the tables above:
   - `renkoData(bars, { method: 'atr' | 'traditional' | 'percent', atrLength, box, percent, source, wicks })`
   - `kagiData(bars, { method, atrLength, reversal, percent })` — yang/yin segments
   - `pnfData(bars, { method, atrLength, box, reversal, source, oneStepBack })` — X/O columns
   - `lineBreakData(bars, { lines })` — default 3-line break
   - `rangeData(bars, { range, phantomBars })`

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

6. **Session breaks** *(deferred, ⛔ext)* — TV draws dashed verticals at
   session boundaries (`ChartSessionBreaksToggleVisibility`). Our venues are
   24/7 crypto, so there is no session boundary to draw; when a session-bearing
   venue lands (02-datafeed symbology), this becomes a cheap overlay-canvas
   pass keyed on session metadata, with a toggle in `ChartSettingsModal`.

7. **Later (not F6)**: server-side aggregation of these transforms in
   `src/server` for very long histories — an optimization, not a blocker; the
   client transforms are the reference implementation. Volume candles and HLC
   bars, TV's two extra time-bucketed styles, are optional registry entries
   after the 15.

**Done when:** all five types are single registry entries rendering from real
`/bars` data, each params dialog exposes exactly the TV parameter set tabled
above (methods, defaults, sources, toggles), RangeBar and replay behave sanely
on the non-time axis, and switching among all 15 types never touches
`Chart.tsx`.
