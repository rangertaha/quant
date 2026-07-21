# 03 · Chart — the chart area

> Mirrors TV docs: **UI Elements → Chart Area** (Chart, Price scale, Time scale,
> Legend, Marks, Market status, Context menu, Time zones).

The chart area is everything inside the shell's center region: the main series
pane, indicator sub-panes, the price and time scales, the legend, the context
menu, and the on-chart annotations TradingView calls "marks". Ours is
`Chart.tsx` (lightweight-charts + the drawings overlay canvas) wrapped in
`ChartPane.tsx` for multi-pane layouts.

![Chart area anatomy wireframe](chart-area.svg)

## TV feature surface

| TV concept | What it does |
|---|---|
| Chart types | 15+ series styles (candles … Renko/Kagi/P&F/Line Break/Range) with per-type params |
| Price scale | Regular/log/percent/indexed modes, auto/lock, precision, splits/dividends adjust, currency/unit conversion |
| Time scale | Zoom/scroll, go-to-date, timezone menu, session breaks / extended hours |
| Legend | Symbol + OHLC readout, per-study rows with show/settings/remove |
| Marks | Datafeed-supplied bubbles on bars + labels on the timescale |
| Market status | Pre/post/open/closed indicator from session metadata |
| Context menu | Right-click menu on chart, scales, legend; extensible actions |
| Time zones | ~40 named zones; all timestamps re-rendered in the chosen zone |

## Our state

| Piece | Status | Where |
|---|---|---|
| Chart types (10 of 15) | 🟡 | `lib/chartTypeRegistry.ts`, `lib/chartTransforms.ts` → [chart-types.md](chart-types.md) |
| Multi-pane (indicator sub-panes) | ✅ | `ChartPane.tsx`, `Chart.tsx` |
| Crosshair modes + magnet | ✅ | `Chart.tsx`, `DrawToggles` in `lib/chartConfig.ts` |
| Legend (OHLC + change) | ✅ | `tv/ChartLegend.tsx` — per-indicator rows w/ eye·settings·delete are planned in [04-indicators](../04-indicators/README.md) (F2) |
| Context menu | ✅ | `tv/ChartContextMenu.tsx`, `lib/contextMenuRegistry.ts` |
| Chart settings dialog | ✅ | `tv/ChartSettingsModal.tsx` (`ChartSettings` in `lib/chartConfig.ts`) |
| Range bar + replay | ✅ | `tv/RangeBar.tsx` (1D…All), `tv/ReplayBar.tsx` |
| Price scale modes | 🟡 | log/percent wired; indexed-to-100 + scale context menu missing → [scales.md](scales.md) |
| Go-to-date · timezone menu | ⛔ | → [scales.md](scales.md) |
| Marks on bars / timescale marks | ⛔ | needs datafeed marks endpoint — see [02-datafeed](../02-datafeed/README.md) |
| Market status line | ⛔ | needs session metadata on `/symbols` — see [02-datafeed](../02-datafeed/README.md) |
| Session shading / extended hours | ⛔ext | crypto venues are 24/7; blocked until a session-bearing venue exists |
| Splits/dividends adjust · currency conversion | ⛔ | backend (`adj` on `/bars`) → [scales.md](scales.md) |
| Compare overlay | — | covered in [06-shell](../06-shell/README.md) (milestone F5) |

## Plan

1. **Price-derived chart types** — Renko, Kagi, Point & Figure, Line Break,
   Range as registry entries with `toData(bars, params)` transforms + params
   dialogs. Milestone **F6**. → [chart-types.md](chart-types.md)
2. **Scales** — indexed-to-100 mode + price-scale context menu (frontend), then
   go-to-date and the timezone menu (store `timezone` in `AppConfig` from
   [01-widget](../01-widget/configuration.md)). → [scales.md](scales.md)
3. **Marks + market status** — frontend renderers are cheap (lightweight-charts
   `setMarkers` + a legend badge); both wait on 02-datafeed's marks endpoint and
   session metadata, so they're specced there and only *rendered* here.
4. **Legend indicator rows** — land with the object-tree work in 04-indicators
   (F2); the legend component already reserves the row slot.

**Done when:** all 15 chart types render from real `/bars` data, every price
scale mode toggles from both the settings dialog and the scale's right-click
menu, Alt+G jumps to a date, timestamps follow the configured timezone, and the
remaining ⛔ rows each point at the backend doc that unblocks them.
