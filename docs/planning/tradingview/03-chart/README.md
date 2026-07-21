# 03 · Chart — the chart area

> Mirrors TV docs: **UI Elements → Chart Area** (Chart, Price scale, Time scale,
> Legend, Marks, Market status, Context menu, Time zones).

The chart area is everything inside the shell's center region: the main series
pane, indicator sub-panes, the price and time scales, the legend, the context
menu, and the on-chart annotations TradingView calls "marks". Ours is
`Chart.tsx` (lightweight-charts + the drawings overlay canvas) wrapped in
`ChartPane.tsx` for multi-pane layouts.

![Chart area anatomy wireframe](chart-area.svg)

## Doc map

| File | Covers (TV docs page) |
|---|---|
| [chart-types.md](chart-types.md) | Chart (series styles + per-style params, session breaks) |
| [scales.md](scales.md) | Price scale, Time scale, Time zones |
| [chart-api.md](chart-api.md) | `IChartWidgetApi` + `IPriceScaleApi` / `ITimeScaleApi` / `IPaneApi` method-level tables (✅native lightweight-charts vs wrappers), events |
| [chart-api/action-ids.md](chart-api/action-ids.md) | the complete 174-member `ActionId` enum with per-id gap status (split out per the nesting rule) |
| this README | Legend, Marks, Market status, Context menu — small enough to live here |

## TV feature surface

| TV concept | What it does |
|---|---|
| Chart types | 15+ series styles (candles … Renko/Kagi/P&F/Line Break/Range) with per-type params |
| Price scale | Regular/log/percent/indexed modes + invert, auto/lock ratio, up to 8 merged scales, label toggles (bid/ask, high/low, countdown, no-overlap), precision, splits/dividends adjust, currency/unit conversion |
| Time scale | Zoom/scroll, right margin/bar spacing, go-to-date, timezone menu, time-frame presets, session breaks / extended hours |
| Legend | Symbol + OHLC/change/volume readout, per-study rows with eye·settings·delete buttons, market-status popup, collapsible |
| Marks | Datafeed-supplied bubbles on bars (`getMarks`, tooltip, 1–2 chars) + labeled flags on the timescale (`getTimescaleMarks`); `refreshMarks`/`clearMarks` |
| Market status | Legend icon + popup: pre-market (sunrise icon) / open / post-market (moon) / closed / holiday / delayed / end-of-day — computed from the symbol's `session` + extended-sessions metadata, popup timeline + **countdown to open/close shown in the exchange timezone**; hideable (`display_market_status` featureset), text via `custom_translate_function`, and extra host statuses via a custom-symbol-status API (icon · color · tooltip · dropdown) |
| Context menu | Right-click / ellipsis menu on series, scales, drawings, indicators, orders; host hook `onContextMenu(cb)` — callback gets the click's `(unixTime, price)` and returns `ContextMenuItem[]` — plus `items_processor` to add/remove/reorder |
| Time zones | 134+ named zones (display tz ≠ per-symbol exchange tz); all timestamps re-rendered in the chosen zone |
| Chart API | Every gesture is a method/action id/event on `IChartWidgetApi` (+ per-scale/pane APIs) → [chart-api.md](chart-api.md); 174 `ActionId`s → [chart-api/action-ids.md](chart-api/action-ids.md) |
| Inactivity gaps | Optional collapsing of no-trade periods on the time axis (24/7 crypto: n/a) |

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
| Chart API (actions/events/panes) | 🟡 | palette + menus exist but aren't id-addressed → [chart-api.md](chart-api.md) |
| Marks on bars / timescale marks | ⛔ | frontend = lightweight-charts markers + a timescale strip; needs datafeed marks endpoint — see [02-datafeed](../02-datafeed/README.md) |
| Market status line | ⛔ | legend badge + popup; needs session metadata on `/symbols` — see [02-datafeed](../02-datafeed/README.md) |
| Session breaks / extended hours | ⛔ext | crypto venues are 24/7; blocked until a session-bearing venue exists → [chart-types.md](chart-types.md) |
| Splits/dividends adjust · currency conversion | ⛔ | backend (`adj` on `/bars`, `currency_code` on `/symbols`) → [scales.md](scales.md) |
| Compare overlay · merge scales | — | covered in [06-shell](../06-shell/README.md) (milestone F5) |

## Plan

1. **Price-derived chart types** — Renko, Kagi, Point & Figure, Line Break,
   Range as registry entries with `toData(bars, params)` transforms + params
   dialogs. Milestone **F6**. → [chart-types.md](chart-types.md)
2. **Scales** — indexed-to-100 mode + price-scale context menu (frontend), then
   go-to-date and the timezone menu (store `timezone` in `AppConfig` from
   [01-widget](../01-widget/configuration.md)). → [scales.md](scales.md)
3. **Chart API** — an id-addressed action registry (TV `ActionId` analog)
   unifying palette, context menus, and shortcuts; chart handle, app event
   emitter, and the panes API (heights/reorder/collapse/maximize).
   → [chart-api.md](chart-api.md)
4. **Marks + market status** — frontend renderers are cheap (lightweight-charts
   `setMarkers` for bar marks, a timescale strip for flags, a legend badge +
   popup for market status); both wait on 02-datafeed's marks endpoint and
   session metadata, so they're specced there and only *rendered* here.
   Mark tooltips are plain text (TV parity), refresh/clear ride the action
   registry (`marks.refresh`, `marks.clear`).
5. **Legend indicator rows** — land with the object-tree work in 04-indicators
   (F2); the legend component already reserves the row slot; the TV button set
   (eye · settings · delete, collapsible legend) is the target.

**Done when:** all 15 chart types render from real `/bars` data, every price
scale mode toggles from both the settings dialog and the scale's right-click
menu, Alt+G jumps to a date, timestamps follow the configured timezone, the
chart-api action registry drives palette/menus/shortcuts with checkable state,
and the remaining ⛔ rows each point at the backend doc that unblocks them.
