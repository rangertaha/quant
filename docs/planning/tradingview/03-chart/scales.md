# Scales — price scale, time scale, time zones

> Mirrors TV docs: **Chart Area → Price scale, Time scale, Time zones**.

![Scales anatomy wireframe](scales.svg)

## TV feature surface

- **Price scale**: regular / logarithmic / percentage / **indexed-to-100**
  modes; auto-fit and lock; invert; precision; label toggles; **splits &
  dividends adjustment**; **currency and unit conversion**; right-click menu on
  the scale itself.
- **Time scale**: zoom/scroll, **go-to-date** dialog, **timezone menu** (~40
  named zones re-rendering every timestamp), session breaks / extended-hours
  shading.

## Our state

| Piece | Status | Where |
|---|---|---|
| Log / percent modes | ✅ | `ChartSettings.scaleMode` in `lib/chartConfig.ts` → `PriceScaleMode` mapping in `Chart.tsx` (~L671); segmented control in `tv/ChartSettingsModal.tsx` |
| Precision + grid toggles | ✅ | same `ChartSettings` / modal |
| Auto-fit | ✅ | lightweight-charts default; reset via context menu |
| Indexed-to-100 mode | ⛔ | `PriceScaleMode.IndexedTo100` exists in the lib, not in our union |
| Scale right-click menu | ⛔ | `ChartContextMenu` fires on the pane only; no scale-target entries |
| Go-to-date | ⛔ | no dialog, no command |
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
   `lib/contextMenuRegistry.ts` (Auto · Log · Percent · Indexed · Invert ·
   Reset), shown when the right-click lands on the scale strip; same entries
   mirrored into `commandRegistry` for the palette. Checkmark state reads
   `ChartSettings`.
3. **Go-to-date** *(frontend)* — `tv/GoToDateDialog.tsx` (date + optional
   time), opened via Alt+G, the palette, and the context menu. Jump =
   `chart.timeScale().setVisibleRange()` centered on the target; if the target
   predates loaded bars, fetch older `/bars` first (the RangeBar fetch path
   already widens history).
4. **Timezone** *(frontend)* — `timezone: string` (IANA name, default
   `'Etc/UTC'`) in the `AppConfig` document from
   [01-widget/configuration.md](../01-widget/configuration.md).
   lightweight-charts is tz-naive, so rendering goes through
   `localization.timeFormatter` + `timeScale.tickMarkFormatter` using
   `Intl.DateTimeFormat(…, { timeZone })` — no timestamp shifting, data stays
   UTC. Menu: `tv/TimezoneMenu.tsx` in the bottom bar next to `RangeBar`
   (UTC · local · a curated IANA list), and the legend/data-window timestamps
   format through the same helper (`lib/timezones.ts`).
5. **Splits/dividends adjustment** *(backend, deferred)* — spec only: an
   `adj=none|splits|all` query param on `GET /bars`, corporate-action data
   arriving with the first equity venue (see roadmap "Deferred"). The UI toggle
   ships only when the backend answers — real data only, no faked adjustment.
6. **Currency/unit conversion** *(backend, deferred)* — needs symbol currency
   metadata on `/symbols` plus an FX-rate source; tracked here, specced in
   [02-datafeed](../02-datafeed/README.md).

**Done when:** all four price-scale modes toggle from both the settings dialog
and the scale's right-click menu and survive restart; Alt+G lands on any date,
fetching older bars when needed; the timezone in `AppConfig` re-labels the time
scale, crosshair, legend, and data window consistently; and the two backend
rows are linked to their unblocking docs rather than half-built in the UI.
