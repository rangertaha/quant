# Scales — price scale, time scale, time zones

> Mirrors TV docs: **Chart Area → Price scale, Time scale, Time zones**.

![Scales anatomy wireframe](scales.svg)

## TV feature surface

- **Price scale — modes**: regular / logarithmic / percentage / **indexed-to-100**,
  plus **invert**; each is a checkable action (`ChartPriceScaleToggleLogarithmic`
  / `…Percentage` / `…IndexedTo100` / `…InvertScale`, `IPriceScaleApi.setMode`).
- **Auto / lock**: auto-fit (`ChartPriceScaleToggleAutoScale`, incl. an
  "auto-scale series only" variant), explicit price range
  (`IPriceScaleApi.setVisiblePriceRange({from,to})`), a per-scale **lock**
  (`isLocked`/`setLocked` — pin the range against auto-scale and drag), and
  **lock price-to-bar ratio** (`ChartScalesToggleLockPriceToBarRatio`); reset
  via `ChartPriceScaleReset` / `ChartScalesReset`. The full 16-method
  `IPriceScaleApi` → lightweight-charts mapping lives in
  [chart-api.md](chart-api.md).
- **Multiple / merged scales**: up to **8 price scales** per pane, left or
  right; every series/study can pin to a scale, move left↔right, merge
  (`ChartPriceScaleMergeAllScales/ToLeft/ToRight`), or go **No scale**
  (overlay); the scale button shows a letter when scales stack.
- **Labels** (each an independent toggle): symbol name · series last value ·
  prev close · **bid/ask** · **high/low** · average price · indicator
  name/value labels · **no-overlapping labels** · **countdown to bar close**
  (`mainSeriesProperties.showCountdown`).
- **Precision & formatting**: per-symbol `pricescale`/`minTick`, host
  `priceFormatterFactory`, decimal-sign localization.
- **Currency & unit conversion**: dropdown on the scale fed by symbol
  `currency_code` / `unit_id` metadata (ISO 4217) + host-supplied conversion
  rates (`pricescale_currency` / `pricescale_unit` featuresets).
- **Splits & dividends adjustment**: `adjustment` on the symbol; a scale-menu
  toggle ("adj" badge).
- **Plus/minus & menus**: crosshair **plus** button (draw line / trade at
  price), scale settings button (`main_series_scale_menu`), and a dedicated
  right-click menu on the scale strip (modes, labels, move/merge, reset).
- **Time scale**: zoom/scroll with **right margin** (offset from the last bar,
  in bars or as a % of chart width — `ITimeScaleApi.setRightOffset`,
  `defaultRightOffset[Percentage]`, `usePercentageRightOffset`) and
  bar-spacing control (`setBarSpacing`, `barSpacingChanged` subscription);
  **go-to-date** dialog (`ChartDialogsShowGoToDate`, Alt+G); preset
  **time-frame buttons** (5Y…1D — our `RangeBar`) applying `TimeFrameValue`
  (`{type:'period-back', value:'5y'|'3m'|'12h'|…}` or
  `{type:'time-range', from, to}`); `setVisibleRange({from,to}, {
  percentRightMargin?, applyDefaultRightMargin? })` from code; 12/24-hour +
  date **format** hooks (`custom_formatters`); session breaks /
  extended-hours shading.
- **Time zones**: **134+ named IANA-style zones** (Africa/America/Asia/
  Europe/Pacific + `Etc/UTC`), display timezone ≠ exchange timezone (symbol
  carries its own), custom zones aliased via `Etc/GMT±hh[:mm]`, switchable at
  runtime (`setTimezone` / timezone API).

## Coordinate converters

TV exposes px↔data converters on the scales (`ITimeScaleApi.coordinateToTime`;
drawings and order lines position through them). Our lightweight-charts base is
**richer, ✅native**: `series.priceToCoordinate(price)` /
`series.coordinateToPrice(y)` on the price axis and
`timeScale().timeToCoordinate(t)` / `coordinateToTime(x)` (plus
`logicalToCoordinate`/`coordinateToLogical` for off-data positions) on the time
axis. These four are **load-bearing infrastructure**, not scale features:

- the [05-drawings](../05-drawings/README.md) overlay canvas anchors every
  shape by converting its `{time, price}` points to px on each render (and
  back on drag) — the machinery contract there assumes these converters;
- [08-trading](../08-trading/order-ticket-dom.md) order/position lines sit at
  `priceToCoordinate(order.price)` and drag back through `coordinateToPrice`;
- the planned crosshair `price` field and go-to-date centering use the same
  calls.

They're surfaced once on the **chart handle** (converter quartet —
[chart-api.md](chart-api.md) Plan 2) so overlays never reach into
lightweight-charts directly; mode changes (log/percent/indexed) and invert are
then automatically respected by everything drawn on top.

## Our state

| Piece | Status | Where |
|---|---|---|
| Log / percent modes | ✅ | `ChartSettings.scaleMode` in `lib/chartConfig.ts` → `PriceScaleMode` mapping in `Chart.tsx` (~L671); segmented control in `tv/ChartSettingsModal.tsx` |
| Precision + grid toggles | ✅ | same `ChartSettings` / modal |
| Auto-fit | ✅ | lightweight-charts default; reset via context menu |
| Indexed-to-100 mode | ⛔ | `PriceScaleMode.IndexedTo100` exists in the lib, not in our union |
| Invert scale | ⛔ | `invertScale` exists in lightweight-charts price-scale options; no toggle |
| Lock price-to-bar ratio | ⛔ | no equivalent wired |
| Merge scales / pin to scale | 🟡 | indicators pick pane vs. overlay (`priceScaleId`) at add time; no move/merge/No-scale menu — full compare UX in [06-shell](../06-shell/README.md) (F5) |
| Label toggles | 🟡 | `lastValueVisible`/`priceLineVisible` set per series in `Chart.tsx`; not user-toggleable, no high/low/average labels |
| Countdown to bar close | ⛔ | not a lightweight-charts built-in; needs a custom primitive on the scale |
| Scale right-click menu | ⛔ | `ChartContextMenu` fires on the pane only; no scale-target entries |
| Go-to-date | ⛔ | no dialog, no command |
| Right margin / bar spacing | ✅ | lightweight-charts `rightOffset`/`barSpacing`; RangeBar drives visible range |
| Timezone menu | ⛔ | no `timezone` setting; charts render raw UTC timestamps |
| Splits/dividends adjust | ⛔ | backend — `/bars` has no `adj` param; needs an equity venue |
| Currency / unit conversion | ⛔ | backend — needs FX rates + symbol currency metadata |
| Session shading / extended hours | ⛔ext | crypto is 24/7; blocked until a session-bearing venue |

## Plan

1. **Indexed-to-100** *(frontend, small)* — add `'indexed'` to the
   `ChartSettings['scaleMode']` union in `lib/chartConfig.ts`, one entry in the
   `SCALES` array in `ChartSettingsModal.tsx`, one arm in the `Chart.tsx`
   mapping → `PriceScaleMode.IndexedTo100`. Persisted like the others.
2. **Scale context menu** *(frontend)* — a `price-scale` section in
   `lib/contextMenuRegistry.ts` (Auto · Log · Percent · Indexed · **Invert** ·
   **Lock price-to-bar ratio** · **Labels ▸** submenu · Reset), shown when the
   right-click lands on the scale strip; same entries mirrored into
   `commandRegistry` for the palette (ids modeled on TV's
   `Chart.PriceScale.Toggle*` actions — full catalogue in
   [chart-api/action-ids.md](chart-api/action-ids.md)).
   Checkmark state reads `ChartSettings`. Invert maps straight to the
   lightweight-charts `invertScale` price-scale option.
3. **Label toggles** *(frontend)* — `ChartSettings.scaleLabels` object
   (symbol name · last value · high/low · indicator values · no-overlap),
   applied as series options (`lastValueVisible`, `priceLineVisible`, title)
   plus a small high/low primitive; surfaced in the Labels submenu and
   `ChartSettingsModal`.
4. **Countdown to bar close** *(frontend, small)* — a scale-attached primitive
   under the last-value label, computed from resolution + last bar time (real
   clock, no fake data); toggle `ChartSettings.countdown` (TV id
   `Chart.PriceScale.ToggleCountdownToBarCloseVisibility`), hidden on
   price-derived types where "bar close" is undefined.
5. **Go-to-date** *(frontend)* — `tv/GoToDateDialog.tsx` (date + optional
   time), opened via Alt+G, the palette, and the context menu. Jump =
   `chart.timeScale().setVisibleRange()` centered on the target; if the target
   predates loaded bars, fetch older `/bars` first (the RangeBar fetch path
   already widens history).
6. **Timezone** *(frontend)* — `timezone: string` (IANA name, default
   `'Etc/UTC'`) in the `AppConfig` document from
   [01-widget/configuration.md](../01-widget/configuration.md).
   lightweight-charts is tz-naive, so rendering goes through
   `localization.timeFormatter` + `timeScale.tickMarkFormatter` using
   `Intl.DateTimeFormat(…, { timeZone })` — no timestamp shifting, data stays
   UTC. Menu: `tv/TimezoneMenu.tsx` in the bottom bar next to `RangeBar`
   (UTC · local · a curated IANA list — TV ships 134+; we start with ~40 and
   grow the list data-driven), and the legend/data-window timestamps format
   through the same helper (`lib/timezones.ts`). Display timezone only — data
   stays UTC, and any future session-bearing venue keeps its own exchange
   timezone in symbol metadata (02-datafeed symbology).
7. **Merge scales / No-scale** *(deferred to F5)* — moving a series between
   left/right/overlay scales rides the compare work in
   [06-shell](../06-shell/README.md); lightweight-charts already supports
   multiple `priceScaleId`s, so this is menu wiring, not engine work.
8. **Splits/dividends adjustment** *(backend, deferred)* — spec only: an
   `adj=none|splits|all` query param on `GET /bars`, corporate-action data
   arriving with the first equity venue (see roadmap "Deferred"). The UI toggle
   ships only when the backend answers — real data only, no faked adjustment.
9. **Currency/unit conversion** *(backend, deferred)* — needs symbol
   `currency_code` (ISO 4217) / unit metadata on `/symbols` plus an FX-rate
   source; tracked here, specced in [02-datafeed](../02-datafeed/README.md).

**Done when:** all four price-scale modes plus invert toggle from both the
settings dialog and the scale's right-click menu and survive restart; label
toggles and the countdown primitive render from real clock/bar data; Alt+G
lands on any date, fetching older bars when needed; the timezone in `AppConfig`
re-labels the time scale, crosshair, legend, and data window consistently; and
the merge-scales and backend rows are linked to their unblocking docs rather
than half-built in the UI.
