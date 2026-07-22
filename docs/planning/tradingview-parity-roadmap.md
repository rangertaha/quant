# TradingView Parity — Execution Plan

The sequenced work plan for closing the gap between the Quant desktop app
(`ui/` + `src-tauri/`) and the [TradingView Charting Library](https://www.tradingview.com/charting-library-docs/latest/introduction).

Companion docs:
- [`tradingview-parity.md`](tradingview-parity.md) — the per-area **gap analysis**
  (what TradingView has vs. what we have, feature by feature).
- [`desktop-app-plan.md`](desktop-app-plan.md) — raw reverse-engineering findings
  from live TradingView captures.

This file is the **forward plan**: milestones, dependencies, and done-when
criteria. Statuses below were re-verified against the code on 2026-07-22
(post-merge of the F1/F2/F6/native-shell work — see `desktop-app-plan.md` §6
and the merge commit for the full list).

## Architecture principle (non-negotiable)

Everything is **registry-driven and modular**. A feature is data, not wiring:
adding a chart type, indicator, drawing tool, or panel is **one entry in a
registry**, and the components render it with no code changes.

| Registry | Owns | Add a feature by |
|---|---|---|
| `lib/chartTypeRegistry.ts` | chart types + bar→series transform | one `ChartTypeDef` |
| `lib/indicatorRegistry.ts` | indicators (`compute → NamedSeries[]`) | one `IndicatorDef` |
| `lib/drawToolRegistry.ts` + `lib/drawings.ts` | drawing tools + render/hit-test | one tool entry + one render case |
| `lib/panelRegistry.tsx` | right/bottom panels | one `PanelDef` |
| `lib/commandRegistry.ts` / `lib/contextMenuRegistry.ts` | palette + context menu | entries derived from the other registries |
| `server` (Rust) | datafeed, jobs, plugins, indicators (udwf) | hand-written registry entry |

New areas (object tree, templates, DOM) each get their **own registry** in the
same shape. No god-components, no hardcoded lists.

---

## Verified current state (2026-07-22)

**Frontend (`ui/src`)**
- **Chart types:** 12 registry entries (candles, hollow, heikin, bars, high-low,
  line, step, area, baseline, columns, **Renko, Line Break** — F6). Missing:
  Kagi, P&F, Range.
- **Indicators:** 41 built-ins in `indicatorRegistry` (MA family incl. DEMA/TEMA,
  VWAP, BBands + %B/Bandwidth, RSI + StochRSI, MACD, Stoch, ATR, Momentum, ROC,
  CCI, Williams %R, AO, UO, OBV, MFI, CMF, ADX, SuperTrend, PSAR, Keltner,
  Donchian, StdDev, CMO, Fisher, Coppock, Ichimoku, Pivot Points, ZigZag, Aroon,
  Vortex, TRIX, DPO, Envelopes). TradingView ships ~100.
- **Drawing tools:** 29 rail entries (~21 drawing tools + cursor/magnet/lock/hide/
  remove modes), with drag-move, endpoint edit, and the `DrawStyleBar` floating
  toolbar. TradingView ships 110+.
- **Shell:** `TopToolbar`, `ToolRail`, `ChartLegend`, `SymbolSearch`, `RangeBar`,
  `ReplayBar`, `CommandPalette`, `ChartContextMenu`, `ChartSettingsModal`,
  `LayoutMenu`/`ChartPane` (multi-pane), **named/multi layout documents**
  (`lib/layouts.ts` — save/open/rename/delete, native export/import via
  `lib/layoutIO.ts` — F1), **`ObjectTreePanel`** (indicators + drawings,
  select/toggle-visibility/delete — F2), `DataWindowPanel`, `Watchlist`,
  `DetailsPanel`, `AlertsPanel` (client-side eval), themes + `AppearancePanel`.
- **Native desktop shell:** system tray, native File/View/Help menu,
  single-instance lock, OS notifications, native file dialogs (export/import),
  an auto-updater scaffold left deliberately unconfigured — see
  `desktop-app-plan.md` §6.
- **Our differentiators (done):** bots, runs + SSE, jobs (read-only), plugins,
  secrets, Rhai console, account/kill-switch. (A SciChart-based 3D chart view
  was tried and then removed — the app is 2D-only.)

**Backend (`src/server`)**
- **Routes that exist:** `/bars`, `/symbols`, `/search`, `/quote/{symbol}`,
  `/indicators`, `/indicators/{kind}` (sma/ema), `/alerts` (definition store),
  `/brokers`, `/bots`, `/runs`, `/jobs`, `/plugins`, `/secrets`, `/commands`,
  `/signals`, `/events` (SSE), `/account`, `/health`, `/docs`.
- **Known holes:**
  - ✅ `latest_quotes` cache is now populated by a resilient L1 quote feed —
    `/quote/{symbol}` serves live bid/ask/mid/spread (404 only until the first
    tick). Still open: wiring the UI's Watchlist onto this feed (it currently
    derives quotes from daily bars) and a DOM panel off the L2 book (below).
  - Alert **firing** is still client-side only — `/quote` being live unblocks
    a server-side evaluator, but `alerts.rs` remains definitions-only for now.
  - No `/layouts` (charts-storage) routes — drawings/layouts/watchlists persist in
    localStorage only.
  - No L2 **book endpoint** — `MarketData::Book` streams internally
    (Kraken/Binance/Polymarket/Kalshi) but isn't exposed to the UI.
  - No positions/fills/balances or order-placement routes.
  - No symbol fundamentals/session metadata; no news source.
  - Real-time bars = 15s polling + SSE events; no true `subscribeBars`-style
    bar/quote stream.

---

## Milestones

Two independent tracks. Frontend milestones (F*) need no backend work; backend
milestones (B*) unblock the remaining 🔷 features. Each milestone is shippable
on its own.

### Track F — frontend

**F1. Layout document + export** *(small)* — ✅ **done**
- Unify per-symbol drawings, indicator sets, chart type, interval, panes, and
  panels into one named **layout document** in `lib/layouts.ts` (localStorage
  now; schema designed to round-trip through the future `PUT /layouts`).
- Named layouts + default layout + layout switcher in `LayoutMenu`, plus native
  **export/import** to a standalone `.json` file (`lib/layoutIO.ts` — native
  save/open dialog + filesystem in the desktop build, Blob/file-input in the
  browser build).
- **Screenshot export**: lightweight-charts `takeScreenshot()` composited with
  the drawings overlay canvas → PNG download; toolbar button + palette command.
- **Fullscreen** toggle (Tauri window API / browser fullscreen).
- Done when: rename/save/load/delete named layouts survives restart; PNG export
  includes drawings; layout schema documented for B3. ✅ all met.

**F2. Object tree + templates** *(small-medium)* — 🟡 **object tree done, templates not started**
- **Object tree panel** (`panelRegistry` entry): hierarchical list of active
  indicators and drawings — select, toggle visibility, delete. ✅ done
  (`ObjectTreePanel.tsx`); reorder, lock, and jump-to are not yet implemented.
- Per-indicator **legend rows** in `ChartLegend` (eye / settings / delete): not
  started.
- **Drawing templates**: save a tool's style as a named preset; apply on create.
  Not started.
- **Indicator templates**: save/apply named indicator sets (persist in the F1
  layout document). Not started.
- Done when: every on-chart object is listed, togglable, and deletable from the
  tree (✅); templates round-trip (not yet).

**F3. Indicator pack** *(mechanical; batch by family)*
- Priority adds toward ~100: **Ichimoku Cloud, Pivot Points (std/Fib/Camarilla/
  Woodie), ZigZag, Volume Profile/VPVR, linear-regression channel, Aroon,
  Vortex, TRIX, KST, Elder Force Index, Chaikin Oscillator, Ease of Movement,
  MA envelopes/ribbons, standard-error bands**.
- Indicator settings dialog: add **style + visibility** tabs (inputs tab exists).
- Done when: each is one `IndicatorDef`; visible in menu categories, palette,
  data window, and object tree with zero component changes.

**F4. Drawing machinery + tool packs** *(the big one — task #5)*
- Build shared machinery **once**: N-anchor tools (3+ points), labelled anchors,
  per-tool settings dialogs beyond `DrawStyleBar`, geometry snapping, template
  hooks (from F2).
- Then add packs in order, each a batch of registry entries + render cases:
  1. **Fibonacci suite** — extension, fan, arc, time zones, channel, wedge,
     speed-resistance fan/arc, circles.
  2. **Pitchforks** — Andrews, Schiff, modified Schiff, inside.
  3. **Gann** — box, square, fan, fixed.
  4. **Patterns/Elliott** — XABCD, ABCD, head-and-shoulders, triangle,
     three-drives, cyclic lines, Elliott impulse/correction.
  5. **Position/projection** — long/short position (entry/stop/target, R:R),
     forecast, bars-pattern, price/date-range variants.
  6. **Brushes/shapes** — freehand brush, highlighter, polyline, path, arc,
     curve, signpost.
- Done when: pack tools appear in rail flyouts + palette + object tree; each
  supports move/edit/style/template like existing tools.

**F5. Compare + multi-chart sync + detached windows** *(medium)*
- **Compare overlay**: fetch a second symbol's bars, render normalized (% or
  price) series on the main pane; per TV's model, implemented as an
  `IndicatorDef` overlay (Compare is internally a study).
- **Linked groups**: crosshair / symbol / interval sync across `ChartPane`s
  (color-group model like TradingView).
- **Detached windows** (beyond-TV, Tauri): any panel or chart pane as its own
  OS window — `PanelHost` route + `BroadcastChannel` event transport +
  follow/pin context + `LayoutDoc.windows[]` persistence
  (see `tradingview/06-shell/detached-windows.md`). Detach-and-follow ships
  before sync; detached chart panes join link groups when sync lands.
- Done when: 2+ symbols overlay correctly across timeframes; panes in a group
  follow symbol/interval changes; crosshair tracks across panes; a detached
  panel survives restart and a detached chart pane syncs with its group.

**F7. Custom dashboards (Grafana model — beyond-TV)** *(medium; after F1 + the
component core)*
- `vizRegistry` + `<VizPanel>`/`<StatTile>` + `useQuery`; hardcoded
  `DashboardDoc` first (rebuild the Runs panel as one), then the drag-grid
  editor + `$variables`; panels placeable in grid / dock slot / detached
  window. Ships the default Portfolio / Venue-health / Bot-fleet dashboards.
- Pairs with **B7** below. Full plan: `tradingview/09-dashboards/README.md`.

**F8. App framework + pro-terminal features** *(medium; parallel after F1)*
- `appRegistry` + `AppHost`; retrofit existing tabs as apps; `<CommandBar>`
  shortcodes; **Rhai Studio** (Monaco) and **Jobs Runner** (schema-driven via
  `/jobs/schema`) first, then Entity Viewer and Backtest Lab.
- Pro features ride their host milestones: universal link groups +
  shared-crosshair/time-range providers (F5), tape/depth viz (B4), order
  chains + hotkeys + squawk (B5/B2, paper-only), CSV export + saved views
  (`<DataTable>` core). Catalogue: `tradingview/00-architecture/pro-features.md`;
  framework: `tradingview/10-apps/README.md`.

**F6. Price-derived chart types** *(medium)* — 🟡 **Renko + Line Break done, Kagi/P&F/Range remaining**
- **Renko, Line Break** ✅ done (`chartTransforms.ts` — ATR-boxed Renko with a
  per-series frozen box so polling doesn't reshuffle bricks, N-line-break with
  contiguous bodies through reversals) + **Kagi, Point & Figure, Range**
  (not started) as `chartTypeRegistry` entries with client-side `toData(bars)`
  re-bucketing transforms + per-type params (box size, reversal, ATR/traditional).
- Both shipped types also needed a `syntheticTime` flag on `ChartTypeDef` — their
  x-axis isn't raw bar time, so drawings/volume/indicators are suppressed and
  crosshair/go-to-date fall back to a binary search over the rendered series.
  A params dialog for box size/reversal method is still open for all 5 types.
- Server-side aggregation is a later optimization, not a blocker.
- Done when: each renders from real bars with a params dialog; interval/range
  bar behaves sanely for non-time axes. (Renko/Line Break render correctly;
  the params dialog is the remaining gap even for the two done types.)

### Track B — backend

**B1. Quote pipeline** *(unblocks the most)* — 🟡 **backend done, UI wiring open**
- ✅ Background task streaming L1 quotes into `AppState::latest_quotes`;
  `/quote/{symbol}` answers with live bid/ask/mid/spread.
- ⬜ Push quotes over `/events` SSE (or a `/quotes/stream`) for the UI.
- ⬜ Wire `Watchlist` + `DetailsPanel` to live quotes (currently client-derived
  from daily bars, not this feed).
- Done when: `/quote/{symbol}` returns live top-of-book for subscribed symbols
  (✅); watchlist updates without polling `/bars` (⬜ — still polls).

**B2. Alert firing** *(depends: B1)*
- Server-side evaluator: quotes vs. `alerts.rs` definitions → fire events on
  `/events`, a fire-history log, and notifier plugins (already exist) for
  delivery.
- Extend conditions beyond price: indicator crossings, drawing-line crossings
  (client computes the line's price-at-time, registers as a price alert).
- Full alert dialog (condition/trigger/expiration/message/notifications) +
  Alt+A quick-add from the context menu.
- Done when: an alert fires with the app closed and shows in fire history on
  reopen.

**B3. Charts storage** *(depends: F1 schema)*
- `GET/PUT /layouts`, `/layouts/{id}` persisting the F1 layout document
  (drawings + studies + templates + watchlist groups), same disk-persistence
  pattern as `alerts.rs`/`RunStore`.
- Client sync: localStorage as offline cache, server as source of truth.
- Done when: layouts survive across machines pointing at the same server.

**B4. Book endpoint + DOM** *(independent)*
- Expose the internal `MarketData::Book` stream over HTTP/SSE (or WS):
  `GET /book/{symbol}` snapshot + stream.
- **DOM panel** (`panelRegistry` entry) rendering the ladder off it.
- Done when: DOM shows live depth for a keyless venue (Kraken/Binance).

**B5. Trading surface** *(the risk-gated one — do last)*
- `GET /brokers` exists; add **positions / fills / balances** routes, then
  **paper order placement** (`POST /orders`) through the risk gate only.
- UI: enable `TradingPanel` (broker/account selection, balances), order ticket
  on-chart (Alt+Shift+B quick buy/sell), positions/fills in the account manager.
- Live submission stays deliberately unbuilt (M6 policy in the roadmap).
- Done when: a paper order round-trips broker-plugin → fill → position →
  panel, with the kill-switch honored.

**B7. Query route (dashboards)** *(small, independent)*
- Read-only `POST /query`: DataFusion SQL over the per-concern stores
  (market-data catalog, analysis, orders, runs/jobs), allow-listed tables,
  row/time limits, Arrow/JSON out. The datasource behind F7's panels.

**B6. Streaming datafeed** *(quality-of-life, after B1)*
- True `subscribeBars` semantics: live bar updates over SSE/WS replacing the
  15s poll; `GET /indicators/{kind}` expansion (RSI/MACD/BBands/ATR/VWAP/Stoch
  via udwf) and wiring the chart to optionally consume server-computed series
  (closes the client-vs-engine parity gap).
- Done when: the current bar ticks live; a chart indicator can be flipped to
  "server" mode and match the client computation.

### Deferred (tracked, not scheduled)

- **News panel** — blocked on an external keyed news source (candidate for the
  SurrealDB/data-platform work).
- **Sessions / extended hours shading, splits/dividends adjust, currency
  conversion** — need a session-bearing venue / equity data.
- **Custom study editor** — overlaps the Rhai host; revisit after B6's
  server-indicator wiring.
- **Custom seconds/tick/range intervals** — UI menus exist in plan; needs
  backend aggregation support.

---

## Suggested order

Tracks interleave; frontend never blocks on backend. **Component-first:**
every F-milestone builds its shared components once per the catalogue in
`tradingview/00-architecture/components.md` (build order there: `appEvents` +
`AppConfig` → `<SchemaForm>` → `<DataTable>` + `format` → `<OverlayCanvas>`
layers + selection → `<SeriesRenderer>` blocks → `<PanelFrame>` + `windows` →
`commandStack`) — features then land as registry entries. F7/B7 (dashboards +
query route) slot in any time after `<DataTable>`/`<SeriesRenderer>` exist.

| Step | Milestone | Why now |
|---|---|---|
| 1 | **F1** layout document + export | Small, high-value; defines the schema B3 needs |
| 2 | **B1** quote pipeline | Deepest unblock chain (B2, watchlist, DOM ladder data) |
| 3 | **F2** object tree + templates | Organizes what exists before F3/F4 triple the object count |
| 4 | **F3** indicator pack | Mechanical; parallelizable with anything |
| 5 | **B2** alert firing | Completes the alerts story end-to-end |
| 6 | **F4** drawing machinery + packs | Largest frontend block; machinery first, then batch packs |
| 7 | **B3** charts storage | F1 schema is proven by now |
| 8 | **F5** compare + sync | Multi-series groundwork also helps F6 |
| 9 | **B4** book + DOM | Independent; showcases the keyless L2 work |
| 10 | **F6** Renko/Kagi/P&F/Line Break | Nice-to-have chart types |
| 11 | **B6** streaming datafeed | Replace polling once quotes are proven |
| 12 | **B5** trading surface | Risk-gated; deliberately last |

## Done-means-done checklist (applies to every milestone)

- Feature is a registry entry (or a new registry in the same shape), reachable
  from the command palette and (where sensible) the context menu.
- Renders only real data from `quant serve` — no hardcoded/sample values.
- Persists via the layout document (F1) or a server store (B3) — no ad-hoc keys.
- Listed in the object tree if it puts an object on the chart (post-F2).
- Gap-analysis row in `tradingview-parity.md` flipped to ✅.
