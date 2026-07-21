# UI components — the catalog

> **Status: built, a few surfaces backend-gated.** Every component below is
> written and renders in the Tauri "Quant Terminal". The chart, drawing, and
> read-only data surfaces are fully live; a handful are UI-complete but wait on
> a server route — the **order ticket** (`TradingPanel`) is deliberately inert
> until a risk-gated `POST /orders` exists, and **plugin config** (`PluginsPanel`)
> degrades to an honest empty state until `GET/PUT /plugins` ship. Those are
> flagged inline. The [top-level architecture](../../diagrams/00-architecture.svg)
> shows where the desktop app sits; this page catalogs its React components. For
> how the shell is wired — the polling/streaming data layer, the registries, the
> panel slots — see [ui.md](ui.md).

The terminal is a TradingView-style workspace: a top toolbar and left drawing
rail around a chart, a right panel and a bottom dock of tabbed panels, all over
a thin layer that polls and streams the `quant serve` API through the typed
`lib/api.ts` client.

![UI shell](../../diagrams/19-ui-shell.svg)

Components split into two groups: **workspace panels** (`ui/src/components/`) —
the tabbed content that fills the right panel and bottom dock, assembled from
`panelRegistry` — and the **TradingView-style chrome** (`ui/src/components/tv/`)
— the toolbars, menus, rails, and overlays that frame the chart.

## Workspace panels

These are the panels registered into the right panel / bottom dock (see
`lib/panelRegistry.tsx`), plus the chart panes and the settings modal. Panels
that hit an **authenticated** route show a "set an API token" note instead of an
error when no token is configured.

| Component | What it is | Status |
|---|---|---|
| `Chart.tsx` | The `lightweight-charts` canvas: candles / line / area / bars (from `chartTypeRegistry`), indicator overlays + lower panes, freehand drawings with hit-testing, the crosshair feed, and the right-click menu. The heart of the terminal. | ✅ built |
| `ChartPane.tsx` | One pane in a multi-chart layout — polls its **own** symbol/timeframe/venue bars (`GET /bars`, 15s) and renders `Chart` + `ChartLegend`; clicking it makes it the active pane the toolbar drives. | ✅ built |
| `Watchlist.tsx` | Grouped symbol list with live last / change / change% quotes (`useQuotes`); select, add, remove. | ✅ built |
| `AlertsPanel.tsx` | Create a price alert (crosses above/below) for the active symbol and see which fired; definitions persist server-side (`GET/POST/DELETE /alerts`) via `useAlerts`, with a localStorage fallback. Crossing is evaluated in App against live prices. | ✅ built |
| `AccountPanel.tsx` | Presentational: equity / allocated / exposure / kill-switch stat grid + the running-bot list, from `GET /account` and `GET /bots`. | ✅ built · auth |
| `OrderPanel.tsx` | The real fleet-control surface: pause / resume / flatten / kill / release on all-or-one bot via `POST /commands`, with a dry-run preview and a confirm on destructive live actions. | ✅ built · auth |
| `TradingPanel.tsx` | Broker/account selector (`GET /brokers`) + live account summary. The **order ticket is intentionally non-functional** — submit stays disabled with an explanatory note; live order submission is unbuilt server-side and cannot be routed safely from an HTTP handler. | ◑ selector/summary live · **order submit gated** |
| `RunsPanel.tsx` | Lists runs (`GET /runs`), tolerant of free-form serialized fields — pulls id/name/symbol/timeframe when present. | ✅ built |
| `JobsPanel.tsx` | Bottom-dock launcher + list for typed background jobs — backfill / verify / reconcile / backtest / sweep (`POST /jobs`, `GET /jobs`). | ✅ built · auth |
| `RhaiPanel.tsx` | The Pine-editor analogue: pick a scripted bot, edit source, hot-reload (`PUT /bots/{name}/source`), and run its registered custom actions (`POST /bots/{name}/actions/{action}`). Read-only for compiled-in Rust strategies. | ✅ built · auth |
| `SecretsPanel.tsx` | Manage venue/API credentials — write-only: the server returns names + fingerprints, never material (`GET/POST/DELETE /secrets`, `POST /secrets/{name}/test`). | ✅ built · auth |
| `PluginsPanel.tsx` | A generic plugin-config editor (typed fields, secret-name binding) targeting `GET /plugins` + `PUT /plugins/{name}/config`. **Those routes are not implemented server-side yet**, so it degrades to an honest "not exposed by this server" state. | ○ **contract pending server** |
| `AppearancePanel.tsx` | Theme picker + custom color-swatch editor over `lib/themes.ts`; local-only, overlays the preset and persists locally. | ✅ built · local |
| `SettingsModal.tsx` | The Settings dialog — Connection (URL + Bearer token, `/health` test), Appearance, Plugins, Secrets tabs. Its client binds to the *draft* connection so tabs act on what you're editing. | ✅ built |

## TradingView-style chrome

The frame around the chart — toolbars, menus, rails, floating overlays, and the
symbol search. These are almost entirely presentational: they read state and
call back into App, which owns the data and applies the change. None are
backend-gated; the two that touch the server (`SymbolSearch`, and the toolbar's
connection dot) read public routes.

| Component | What it is | Status |
|---|---|---|
| `TopToolbar.tsx` | The top chart toolbar: symbol button (opens search), timeframe select, chart-type icons (from `chartTypeRegistry`), Indicators / Replay buttons, the market-**data** source (venue) select, the layout menu, refresh, connection status dot, fullscreen, and settings. | ✅ built |
| `ToolRail.tsx` | TradingView's left drawing rail — one button per tool **group** with a flyout of that group's tools, plus a magnet/keep-drawing/lock/hide/remove control strip. Both come from `drawToolRegistry`. | ✅ built |
| `RightRail.tsx` | The far-right vertical icon strip that selects the right-panel tab (watchlist / details / alerts / bots). Calendar and News are `soon` placeholders — rendered dimmed and disabled. | ◑ live, 2 placeholder icons |
| `SymbolSearch.tsx` | The symbol-search modal: debounced type-ahead over `GET /search` with the `GET /symbols` catalogue head backing the empty query, asset-class tabs, recents, and a "use as typed" fallback. | ✅ built |
| `IndicatorMenu.tsx` | The "Indicators, metrics & strategies" dialog — search box + category sidebar over `indicatorRegistry`, an on-chart list with per-instance params, and a Volume toggle. | ✅ built |
| `LayoutMenu.tsx` | Multi-chart layout picker — a dropdown of grid options (1 / 2h / 2v / 3 / 4) from the `layouts` registry that grows/shrinks the pane grid. | ✅ built |
| `CommandPalette.tsx` | The Cmd/Ctrl+K quick search: one input over `commandRegistry`, arrow-key navigation, Enter to run. The command list is built from the other registries, so it grows automatically. | ✅ built |
| `ChartContextMenu.tsx` | The chart's right-click floating menu; items come from `contextMenuRegistry`. Closes on Escape / outside click / after an item runs. | ✅ built |
| `ChartSettingsModal.tsx` | Chart settings — scale mode (regular / log / percent), price precision, grid toggle — applied live via the chart's own options, no series rebuild. | ✅ built |
| `DrawStyleBar.tsx` | Floating style strip for the selected drawing: color swatches + custom picker, line width, delete/deselect. Purely presentational; App owns the drawings array. | ✅ built |
| `RangeBar.tsx` | The bottom range selector (1D … All) + go-to-date; App maps the range to a `from` bound for the `/bars` query (`rangeToFrom`). | ✅ built |
| `ReplayBar.tsx` | Bar-replay control strip — step / play-pause / speed through the loaded bars; App owns the replay cursor and slices the bar array. | ✅ built |
| `ChartLegend.tsx` | The on-chart legend overlay: symbol · timeframe · venue, then O/H/L/C + session change, colored by direction. Follows the crosshair, else the latest bar. Read-only overlay. | ✅ built |
| `DataWindowPanel.tsx` | Right-panel Data Window — the label→value readout for the bar under the crosshair (OHLCV + change), then each active indicator's value at that bar, computed client-side from `indicatorRegistry`. | ✅ built |
| `DetailsPanel.tsx` | Right-panel instrument card — big last price + session change, a day-range meter, an OHLCV grid, and loaded-range stats (range high/low, performance, avg volume) computed client-side. | ✅ built |
| `Tabs.tsx` | The generic tab-strip primitive (controlled or uncontrolled) the right panel and bottom dock are built from. | ✅ built |

## Registry-driven components

Several components render themselves entirely from a **registry** — a plain data
table — so adding a chart type, indicator, drawing tool, command, layout, or
context-menu item is a one-line registry edit that the component picks up with no
change. This is the same pattern the backend plugin registries use. The wiring
is covered in [ui.md](ui.md) and drawn in
[`18-ui-registries.svg`](../../diagrams/18-ui-registries.svg):

| Component | Reads registry | Effect of adding an entry |
|---|---|---|
| `Chart.tsx` | `chartTypeRegistry` · `indicatorRegistry` · `drawToolRegistry` · `contextMenuRegistry` | a new series style, overlay, drawing kind, or right-click action |
| `TopToolbar.tsx` | `chartTypeRegistry` (`toolbarChartTypes`) | a new chart-type icon in the toolbar |
| `ToolRail.tsx` | `drawToolRegistry` | a new drawing tool / group in the left rail |
| `IndicatorMenu.tsx` | `indicatorRegistry` | a new indicator in the search dialog |
| `CommandPalette.tsx` | `commandRegistry` | a new command in Cmd/Ctrl+K |
| `ChartContextMenu.tsx` | `contextMenuRegistry` | a new right-click menu item |
| `LayoutMenu.tsx` | `layouts` | a new multi-chart grid |
| `RightRail.tsx` | `panelRegistry` (right-slot panels) | a new right-panel tab |

## Component index

| File | What it is |
|---|---|
| `components/Chart.tsx` | `lightweight-charts` canvas — series, indicators, drawings, crosshair, context menu |
| `components/ChartPane.tsx` | one pane of a multi-chart layout; polls its own bars + `ChartLegend` |
| `components/Watchlist.tsx` | grouped symbol list with live quotes |
| `components/AlertsPanel.tsx` | create/list/dismiss price alerts for the active symbol |
| `components/AccountPanel.tsx` | account stat grid + running-bot list (read-only) |
| `components/OrderPanel.tsx` | fleet command surface — pause/resume/flatten/kill/release |
| `components/TradingPanel.tsx` | broker selector + account; **order ticket gated** |
| `components/RunsPanel.tsx` | lists runs (`GET /runs`) |
| `components/JobsPanel.tsx` | job launcher + list — backfill/verify/reconcile/backtest/sweep |
| `components/RhaiPanel.tsx` | scripted-bot source editor + hot-reload + custom actions |
| `components/SecretsPanel.tsx` | write-only secret management |
| `components/PluginsPanel.tsx` | plugin-config editor; **server routes pending** |
| `components/AppearancePanel.tsx` | theme + custom-swatch editor (local) |
| `components/SettingsModal.tsx` | Settings dialog — Connection/Appearance/Plugins/Secrets |
| `components/tv/TopToolbar.tsx` | top chart toolbar (symbol, timeframe, chart types, venue, layout…) |
| `components/tv/ToolRail.tsx` | left drawing-tool rail (registry-driven) |
| `components/tv/RightRail.tsx` | right-panel tab selector (+ `soon` placeholders) |
| `components/tv/SymbolSearch.tsx` | symbol-search modal over `/search` + `/symbols` |
| `components/tv/IndicatorMenu.tsx` | indicators dialog (registry-driven) |
| `components/tv/LayoutMenu.tsx` | multi-chart layout picker |
| `components/tv/CommandPalette.tsx` | Cmd/Ctrl+K command search |
| `components/tv/ChartContextMenu.tsx` | chart right-click menu |
| `components/tv/ChartSettingsModal.tsx` | scale/precision/grid chart settings |
| `components/tv/DrawStyleBar.tsx` | floating style strip for the selected drawing |
| `components/tv/RangeBar.tsx` | bottom range selector + go-to-date |
| `components/tv/ReplayBar.tsx` | bar-replay control strip |
| `components/tv/ChartLegend.tsx` | on-chart OHLC legend overlay |
| `components/tv/DataWindowPanel.tsx` | crosshair label→value readout + indicator values |
| `components/tv/DetailsPanel.tsx` | instrument card — price, day range, stats |
| `components/tv/Tabs.tsx` | generic tab-strip primitive |
