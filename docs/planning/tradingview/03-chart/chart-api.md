# Chart API — programmatic chart control

> Mirrors TV docs: **API → `IChartWidgetApi`** (per-chart methods, events,
> `executeActionById`), **`IPriceScaleApi`**, **`ITimeScaleApi`**, **`IPaneApi`**.
> The full `ActionId` enum is split out into
> [chart-api/action-ids.md](chart-api/action-ids.md) (nesting rule).

TradingView exposes each chart as an `IChartWidgetApi` object
(`widget.activeChart()`): every user gesture — change symbol, add a study,
toggle log scale, collapse a pane — also exists as a method, an **action id**,
or a subscribable event. We don't need a foreign-API shim (we *are* the host),
but we do need the same property: **everything the UI can do is a named,
invokable, observable action**, so the palette, context menus, keyboard
shortcuts, tests, and future scripting all drive one surface.

![Chart API to registries mapping](chart-api.svg)

## TV feature surface

### `IChartWidgetApi` (47 members, grouped)

| Group | Methods | Notes |
|---|---|---|
| Series state | `setSymbol` · `setResolution` · `setChartType` · `chartType` · `resetData` · `dataReady` | per-chart, not the whole widget |
| Actions | `executeActionById(id)` · `getCheckableActionState(id)` | drives the 174-member `ActionId` enum → [chart-api/action-ids.md](chart-api/action-ids.md) |
| Studies | `createStudy` · `getAllStudies` · `getStudyById` · `removeEntity` · `removeAllStudies` · `applyStudyTemplate` | → [04-indicators](../04-indicators/README.md) |
| Drawings | `createShape` · `createMultipointShape` · `createAnchoredShape` · `getShapeById` · `removeAllShapes` · `applyLineToolsState` | → [05-drawings](../05-drawings/README.md) |
| Z-order | `bringForward` · `bringToFront` · `availableZOrderOperations` | object-tree ordering |
| Trading primitives | `createOrderLine` · `createPositionLine` · `createExecutionShape` | **belong to trading**, not the chart core → [08-trading/order-ticket-dom.md](../08-trading/order-ticket-dom.md) |
| Visible range | `setVisibleRange(range, options)` · `getVisibleRange` · `onVisibleRangeChanged` · `zoomOut` · `canZoomOut` · `barTimeToEndOfPeriod` | see types below |
| Formatting | `priceFormatter` · `setTimezone` · `applyOverrides` | |
| Marks | `refreshMarks` · `clearMarks` | → [02-datafeed](../02-datafeed/README.md) marks |
| Panes | `getPanes(): IPaneApi[]` | table below |
| Export | `exportData` | bars + study values as a table |
| Selection / input | `selection` · `cancelSelectBar` | selected entities on the chart |
| Events | `onSymbolChanged` · `onIntervalChanged` · `onChartTypeChanged` · `onDataLoaded` · `crossHairMoved` · `marketStatus` | subscription objects — see Events below |

**Visible-range types**: `VisibleTimeRange` is `{ from, to }` in Unix seconds
(UTC). `setVisibleRange(range, options?)` takes `SetVisibleTimeRange` options —
`percentRightMargin` (right margin as % of chart width) and
`applyDefaultRightMargin`. Time-frame presets use `TimeFrameValue`: either
`{ type: 'period-back', value: TimeFramePeriodBack }` with a period string
(`'5y'`, `'3m'`, `'12h'`, `'100d'` — y/m/d and intraday units) or
`{ type: 'time-range', from, to }` — exactly our `RangeBar` presets + the
custom-range picker.

### `IPriceScaleApi` (16 methods) → lightweight-charts mapping

TV hands one of these per price scale (via `IPaneApi`). Right column = how the
same capability exists over our lightweight-charts base (`✅native` = the lib
already does it; `wrapper` = small code in `Chart.tsx` / `ChartSettings`).

| TV method | Does | Ours |
|---|---|---|
| `getMode()` / `setMode(mode)` | regular · log · percent · indexed-to-100 | ✅native — `PriceScaleMode` incl. `IndexedTo100`; wiring → [scales.md](scales.md) |
| `isInverted()` / `setInverted(bool)` | flip the scale | ✅native — `invertScale` price-scale option |
| `isAutoScale()` / `setAutoScale(bool)` | auto-fit toggle | ✅native — `autoScale` option |
| `isLocked()` / `setLocked(bool)` | pin the price range against auto/drag | wrapper — no lib equivalent; hold a fixed `autoscaleInfoProvider` |
| `getVisiblePriceRange()` / `setVisiblePriceRange({from,to})` | explicit price bounds | wrapper — via `autoscaleInfoProvider` override |
| `getStudies()` | studies attached to this scale | registry state (`indicatorRegistry` instances) |
| `hasMainSeries()` | main series on this scale? | registry state |
| `currency()` / `setCurrency(code)` | currency conversion | ⛔ backend → [scales.md](scales.md) |
| `unit()` / `setUnit(unit)` | unit conversion | ⛔ backend → [scales.md](scales.md) |

### `ITimeScaleApi` (11 methods) → lightweight-charts mapping

| TV method | Does | Ours |
|---|---|---|
| `barSpacing()` / `setBarSpacing(n)` | px per bar (zoom level) | ✅native — `timeScale().options().barSpacing` / `applyOptions` |
| `rightOffset()` / `setRightOffset(n)` | margin right of the last bar, in bars | ✅native — `rightOffset` option / `scrollToPosition` |
| `defaultRightOffset()` · `defaultRightOffsetPercentage()` · `usePercentageRightOffset()` | watched default-margin values (px vs %) | wrapper — one `ChartSettings.rightMargin` value, applied on data load |
| `barSpacingChanged()` / `rightOffsetChanged()` | subscriptions | derived — `subscribeVisibleLogicalRangeChange` → `appEvents` |
| `coordinateToTime(x)` | px → time | ✅native — and richer: the lib also has `timeToCoordinate`, `coordinateToLogical`, `logicalToCoordinate` |
| `width()` | time-scale width px | ✅native — `timeScale().width()` |

**Converters are load-bearing**: price↔coordinate (`series.priceToCoordinate`
/ `coordinateToPrice`) and time↔coordinate are the anchor math for the
05-drawings overlay canvas and 08-trading's draggable order lines — noted in
[scales.md](scales.md#coordinate-converters), specced in
[05-drawings](../05-drawings/README.md) machinery.

### `IPaneApi` (14 methods, from `getPanes()`)

| TV method | Does | Ours |
|---|---|---|
| `getHeight()` / `setHeight(px)` | pane sizing | ✅native (lightweight-charts v5 panes) — persistence is ours (07-storage) |
| `paneIndex()` / `moveTo(index)` | reorder panes | ✅native (v5 `pane.moveTo`) — UI controls are ours |
| `collapse()` / `restore()` / `isCollapsed()` | temporarily hide a pane | wrapper — `ChartPane.tsx` state (height→0 + saved height) |
| `setMaximized(bool)` / `isMaximized()` | one pane fills the chart | wrapper — `ChartPane.tsx` state |
| `getLeftPriceScales()` / `getRightPriceScales()` / `getPriceScaleById(id)` / `getMainSourcePriceScale()` | scale access (main returns null when "No scale") | ✅native — `priceScale('left'/'right'/id)`; multi-scale UX → [06-shell](../06-shell/README.md) F5 |
| `hasMainSeries()` | main series in this pane? | registry state |

### Events & pointer input

| TV surface | Shape | Ours |
|---|---|---|
| `crossHairMoved()` | `CrossHairMovedEventParams`: `time` (Unix UTC) · `price` · `offsetX`/`offsetY` (px from container edge) · `entityValues` (per-series/study values keyed by id, main series = `'_seriesId'`) | ✅native base — lightweight `subscribeCrosshairMove(MouseEventParams)` gives `time`/`point`/`seriesData`; `price` = `series.coordinateToPrice(point.y)`; re-emit on `appEvents` in the TV shape (legend + data window already consume it) |
| `onContextMenu(cb)` | callback gets `(unixTime, price)`, returns `ContextMenuItem[]` (position/text/click) — the hook for host-added items | ✅ analog — `contextMenuRegistry` entries *are* our items processor; ensure entries receive `{ time, price }` of the click |
| `subscribe('mouse_down' \| 'mouse_up' \| 'touch')` | `MouseEventParams`: `clientX/Y` · `pageX/Y` · `screenX/Y` | wrapper — overlay-canvas pointer handlers re-emit on `appEvents` (drawings already capture pointer events) |
| `onSymbolChanged` · `onIntervalChanged` · `onChartTypeChanged` · `onDataLoaded` · `onVisibleRangeChanged` | `ISubscription` objects | planned `lib/appEvents.ts` emitter (Plan 3) |
| `marketStatus` | status stream for the legend badge | ⛔ needs session metadata → [02-datafeed](../02-datafeed/README.md) |

## Our state

| Piece | Status | Where |
|---|---|---|
| Command surface | 🟡 | `lib/commandRegistry.ts` — `buildCommands(CommandContext)` assembles palette entries from the other registries; `CommandContext` (onSymbol/onTimeframe/onChartType/onAddIndicator/onTool/open*) is our proto-`IChartWidgetApi`, but commands are **palette-only closures**, not addressable ids |
| Context-menu actions | ✅ | `lib/contextMenuRegistry.ts` + `tv/ChartContextMenu.tsx` — data-driven, but duplicates action wiring instead of sharing ids with the palette |
| Chart events | 🟡 | React props/state in `App.tsx` (symbol/timeframe/type changes re-render); crosshair via lightweight-charts `subscribeCrosshairMove` inside `Chart.tsx`; no subscribable app-level bus (`useEventStream` is server SSE, a different seam) |
| Visible range | 🟡 | `tv/RangeBar.tsx` sets it; no get/set exposed outside `Chart.tsx` |
| Scale APIs | 🟡 | mode/invert/auto are one `applyOptions` away (✅native above); lock + explicit price range unwired → [scales.md](scales.md) |
| Panes | 🟡 | `components/ChartPane.tsx` renders sub-panes; no height/reorder/collapse/maximize API |
| Export / snapshot | ✅ | PNG snapshot lives in `Chart.tsx` (canvas download); CSV `exportData` ⛔ |
| Checkable state | 🟡 | checkmarks read `ChartSettings` ad-hoc per menu |
| Action id coverage | ⛔ | per-family gap table → [chart-api/action-ids.md](chart-api/action-ids.md) |
| Trading primitives | ⛔ | order/position/execution lines are 08-trading's chart overlays, specced there |

## Plan

1. **Action registry** *(the keystone)* — promote `commandRegistry` from
   "palette list builder" to an **id-addressed action registry**:

   ```ts
   interface AppAction {
     id: string                 // 'chart.priceScale.toggleLog' — TV ActionId analog
     title: string
     group: string
     shortcut?: string
     checked?: () => boolean    // getCheckableActionState equivalent
     enabled?: () => boolean
     run: () => void
   }
   registerActions(actions: AppAction[]); executeAction(id); actionState(id)
   ```

   The palette (`buildCommands`), `contextMenuRegistry` entries, and keyboard
   shortcuts all become *views over the same registry* — one wiring per action,
   TV-parity naming (`chart.gotoDate`, `pane.collapse`, `scale.toggleLog`), no
   more per-menu closures. Target id set: the ✅/🟡 rows of
   [chart-api/action-ids.md](chart-api/action-ids.md).
2. **Chart handle** — `Chart.tsx` exposes an imperative handle
   (`useImperativeHandle`) with the small method set actions need:
   `getVisibleRange` / `setVisibleRange(range, { percentRightMargin? })` /
   `takeSnapshot` / `exportCsv` / `priceFormatter`, plus the converter quartet
   (`priceToCoordinate` / `coordinateToPrice` / `timeToCoordinate` /
   `coordinateToTime`) for the drawings overlay and order lines; everything
   else stays props-down. This is the internal `IChartWidgetApi` — never a
   public shim.
3. **Event emitters** — a tiny typed emitter in `lib/appEvents.ts`
   (`symbolChanged`, `intervalChanged`, `chartTypeChanged`, `dataLoaded`,
   `visibleRangeChanged`, `crosshairMoved` in the `CrossHairMovedEventParams`
   shape, `pointerDown`/`pointerUp`) fed from the existing state setters and
   the chart's subscriptions; panels (data window, details, future scripting)
   subscribe instead of prop-drilling. Distinct from `useEventStream`
   (server SSE).
4. **Panes API** — `ChartPane.tsx` grows the `IPaneApi` verbs as actions:
   per-pane height (persisted in the layout document, 07-storage), move
   up/down, collapse/restore, maximize/minimize, delete — each one
   `pane.*` action id rendered as the pane's hover controls and context menu.
   Height/move ride lightweight-charts v5 panes natively; collapse/maximize
   are `ChartPane.tsx` state.
5. **Scale API wrappers** — the two non-native `IPriceScaleApi` verbs: lock
   (`scale.toggleLock`, fixed `autoscaleInfoProvider`) and explicit visible
   price range (used by drag-to-scale + 08-trading's "keep order in view");
   everything else is `applyOptions` driven from `ChartSettings`
   → [scales.md](scales.md).
6. **Export data** — `chart.exportData` action: current bars + indicator
   series to CSV from the data already in memory (real `/bars` data only).
7. **Trading primitives** — deliberately *not* here: order/position/execution
   lines are chart-rendered trading objects; their spec, risk-gate flow, and
   renderers live in [08-trading/order-ticket-dom.md](../08-trading/order-ticket-dom.md).
   The chart's only obligation is an overlay slot + object-tree entries.

**Done when:** every palette entry, context-menu item, and shortcut resolves
through `executeAction(id)` with working `checked()` state; the action id set
covers every family marked ours in
[chart-api/action-ids.md](chart-api/action-ids.md) (scales, panes, legend,
go-to-date, marks toggle); the chart handle exposes the converter quartet and
05-drawings/08-trading consume it instead of reaching into lightweight-charts;
pane collapse/maximize/reorder/height work from pane controls and persist in
the layout document; `exportData` produces a CSV of real bars + studies; and
08-trading's line primitives mount through the chart's overlay slot without
`Chart.tsx` knowing about orders.
