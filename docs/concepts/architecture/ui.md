# UI — the components

> **Status: built, backend-gated.** The desktop shell, all eight registries, the
> theming layer, and the drawing engine are built and run today; the data layer
> is a thin typed REST client to `quant serve`, so features are only as real as
> the endpoints behind them. Live quotes are still derived from daily bars (a real
> L1 quote feed is planned), alert *firing* is evaluated client-side, and live
> order submission / plugin config are deferred until the server ships them. The
> [top-level architecture](../../diagrams/00-architecture.svg) shows where this
> block sits; this page zooms into its components. The per-component catalog lives
> in [UI components](ui-components.md).

The desktop UI is the Tauri **"Quant Terminal"** (`src-tauri/` + `ui/`) — a
TradingView-style workspace that is a **pure HTTP client** to `quant serve`. No
business logic lives in the UI: it renders what the REST API exposes and nothing
more, so a requested feature is real only once its endpoint exists (see
[desktop-app-plan.md](../../planning/desktop-app-plan.md) and the retired-dashboard
notes in [planning/ui.md](../../planning/ui.md)). Two ideas carry the whole
frontend: a set of **registries** that make it extensible by data, and a thin
**data layer** that polls and streams the server.

## The registries — the extensibility core

The key idea, mirroring the backend's hand-written registries
([ports.md](ports.md), `src/data/udwf.rs`, `src/server/plugins.rs`): each registry
is a **data table the workspace reads**. Adding a chart type, indicator, drawing
tool, panel, command, layout, or watchlist group is **one entry** in the relevant
list — the toolbar, menu, or grid that consumes it updates with no other change.
The registries are plain modules under `lib/`, imported where they are read; a
consumer calls a small accessor (`toolbarChartTypes()`, `panelsForSlot()`,
`buildCommands()`, …) rather than reaching into App state.

![UI registries](../../diagrams/18-ui-registries.svg)

| Registry | Registers | A consumer reads it via |
|---|---|---|
| `chartTypeRegistry.ts` | the 10 main-series types (candles, hollow, Heikin Ashi, bars, high-low, line, step, area, baseline, columns) — each with glyph, `toData` transform, and a palette-aware `addTo` | `toolbarChartTypes()` (top toolbar), `chartTypeById()` (Chart.tsx's main series) |
| `indicatorRegistry.ts` | ~27 indicators, each with category, params, `pane` (`overlay`/`lower`), and a `compute` returning one or more `NamedSeries` | `searchIndicators()` / `indicatorCategories()` (indicator dialog), `indicatorById()` + `compute` (chart) |
| `drawToolRegistry.ts` | the left rail's drawing tools, grouped into TradingView flyouts (cursors, lines, fib, shapes, annotation, tools), plus the sticky `TOOL_CONTROLS` (magnet, keep-drawing, lock, hide, remove) | `toolsInGroup()` (rail flyouts), `kindFor()` / `anchorsFor()` / `crosshairModeFor()` (Chart interaction) |
| `panelRegistry.tsx` | right-sidebar and bottom-dock panels, each a `slot` + `order` + a `render(ctx)` fed the shared `PanelContext` | `panelsForSlot('right' \| 'bottom', ctx)` (App assembles the tab strips) |
| `commandRegistry.ts` | the Cmd/Ctrl-K palette — **assembled from the other registries** (chart types, indicators, tools) plus app actions, so it grows automatically | `buildCommands(ctx)` + `filterCommands()` (CommandPalette) |
| `contextMenuRegistry.ts` | the chart right-click menu items, built from a small `CtxMenuContext` the Chart supplies (create alert, copy price, add line, reset, save image…) | `buildContextMenu(ctx)` (Chart) |
| `layouts.ts` | the multi-chart grid options (single, 2-col, 2-row, 3, 2×2) as `cells` + CSS grid templates, plus `PaneState` and `fitPanes()`/`makePane()` | `layoutById()` (LayoutMenu + grid), `fitPanes()` (grow/shrink panes) |
| `watchGroups.ts` | watchlist sections (CRYPTO / FOREX / INDICES / STOCKS / OTHER) as ordered `match` predicates, `other` the catch-all | `groupSymbols()` / `groupFor()` (Watchlist) |

Two registries are worth calling out. `chartTypeRegistry` keeps its point-mapping
pure by delegating the non-trivial shapes (columns, high-low) to
`chartTransforms.ts`, and it deliberately **omits** the price-driven types (Renko,
Line Break, Kagi, P&F): lightweight-charts plots against a monotonic time axis, so
those need a custom series or synthetic scale and are left out rather than faked
with mis-timed candles. `commandRegistry` registers *nothing of its own* for the
feature lists — it folds the chart-type, indicator, and draw-tool registries into
palette entries, which is why every registry addition also appears in the palette
for free.

## The data layer — a thin client over `quant serve`

The workspace shell (`App.tsx`) owns UI state and mounts the data layer: a typed
client, a polling hook, a quote hook, an SSE subscription, and connection
settings. The server is the only source of truth; the UI holds view state
(watchlist, drawings, theme) in `localStorage`.

![UI shell](../../diagrams/19-ui-shell.svg)

### `api.ts` — the `QuantClient`

A typed REST client for the `quant serve` API. Requests go through the **Tauri
HTTP plugin** (`@tauri-apps/plugin-http`) so they originate from the Rust side and
sidestep webview CORS; a plain-browser dev build falls back to `window.fetch`
against a CORS-enabled server. Errors normalize to a single `ApiError`
(status + code + message). Endpoints split into **public** (`/health`, `/bars`,
`/symbols`, `/search`, `/runs`, `/indicators`, `/indicators/{kind}`, `/alerts`
read) and **authenticated** (bearer token: `/account`, `/bots`, `/brokers`,
`/commands`, bot source/actions, `/jobs`, `/secrets`, `/alerts` write). Two gaps
are marked in the source and honest in the UI: **`/plugins` config is a proposed
contract** the server does not implement yet (`PluginsPanel` degrades until it
ships), and there is deliberately **no `placeOrder`** — live order submission is
unbuilt, so `POST /orders` is deferred rather than faked. `/indicators/{kind}`
exists as the **parity source**: it returns a series from the engine's own code so
a chart overlay can match what the strategy layer sees.

### `usePolling.ts` — the interval fetcher

Re-runs an async fetcher on an interval and exposes `{data, error, loading,
refresh}`. A **generation token** invalidates any request left in flight when
`deps` change or the component unmounts, so switching symbol BTC→ETH can't land
BTC's bars into the ETH view once the stale request resolves. `intervalMs === 0`
fetches once with no polling.

### `useQuotes.ts` — watchlist last-price (pseudo-quote)

Fetches a lightweight last-price + session-change for each watchlist symbol by
reading its most recent **daily bars** — close-vs-previous-close over the `1d`
series, one request per symbol per poll, stale responses dropped by the same
generation-token pattern. This is a **stand-in**: there is no live L1 quote
endpoint yet, so quotes update on the poll (30 s) rather than tick-by-tick. A real
quote stream is planned and would replace this hook without touching its
consumers.

### `useEventStream.ts` — the SSE subscription

Subscribes to the server's `/events` stream and pings on each live-run update.
Uses the browser's native `EventSource` (the Tauri HTTP plugin buffers whole
responses and can't consume an unbounded stream); the server sends
`Access-Control-Allow-Origin: *` on `/events` so the cross-origin subscription
connects. **Best-effort by design** — a dropped connection is left to
`EventSource`'s own auto-reconnect, and the polling layer is the fallback, so
nothing breaks if the stream never connects.

### `settings.ts` — the connection

The `Connection` (base URL + bearer token), persisted to `localStorage` so the
terminal reconnects to the same server on launch. The token is bootstrap material
sent only in the configured server's `Authorization` header. `localStorage` is
XSS-readable, which is an accepted tradeoff in the Tauri build (local bundle,
strict CSP, no remote content) but flagged **DEV-ONLY** for the plain-browser
build.

### `alerts.ts` — client-side alert evaluation

Alert **definitions** are persisted server-side (`GET/POST/DELETE /alerts`, backed
by `src/server/alerts.rs`) so they survive reloads and are the same list every
client sees, with `localStorage` as an offline fallback and the durable record of
which alerts have *fired*. **Firing is evaluated client-side** against prices the
app already streams: an alert triggers when its symbol's price *crosses* the
target (not merely sits past it), fires a desktop notification, and marks the row.
Server-side firing is not built — the server owns definitions only.

## Theming

The palette is a set of CSS custom properties, and a **theme is just values for
them** — the same registry pattern. `themes.ts` defines `THEME_VARS` and four
presets (TradingView Dark, Midnight, Matrix, Light); `applyPalette()` writes them
onto `:root` so every `var(--x)` updates live, and an `isDark()` luminance test
lets the canvas chart pick sensible grid/wick defaults. `useTheme.ts` resolves the
active palette (chosen preset overlaid with per-swatch customizations from the
Appearance settings), applies it, persists to `localStorage`, and **returns** the
palette so the chart — which paints on a canvas, not in CSS — can match. Adding a
theme is one entry in `THEMES`.

## Supporting modules

- **`drawings.ts`** — the pure drawing engine (model + geometry + canvas renderer
  + hit-testing + magnet snapping) behind the chart's overlay. lightweight-charts
  ships no drawing tools, so drawings are rendered on a canvas over the chart,
  anchored in **data space** (time + price) so they stay pinned to candles across
  pan/zoom. No React, no DOM — the interaction layer and renderer share one source
  of truth. Drawings persist per-symbol in `localStorage` (the local stand-in for
  a server `charts-storage` service, which is planned).
- **`indicators.ts`** — the client-side indicator math the registry calls.
  **Display-only approximations**: the engine's authoritative implementations live
  in Rust (`src/data/indicators.rs`, exposed to SQL by `src/data/udwf.rs`). The
  `/indicators/{kind}` endpoint above is the parity path; until an overlay is
  drawn from it, these lines are not tradeable.
- **`chartConfig.ts`** — shared chart config types (`IndicatorConfig`,
  `Crosshair`, `DrawToggles`, `ChartSettings`) and their defaults, kept out of
  `Chart.tsx` so toolbars and menus import them without pulling in the chart.
- **`chartTransforms.ts`** — pure bar→series transforms (`columnsData`,
  `highLowData`) for the chart types whose point mapping is more than a passthrough;
  per-point up/down colors are passed in so the functions stay pure and testable.
- **`types.ts`** — the REST response shapes (`Bar`, `Account`, `Bot`, `Run`,
  `Command`) plus `TIMEFRAMES` and `VENUES`, which mirror the server's parsers
  (`src/core/types.rs`) exactly — `6h` is real, `4h` is not.
- **`App.tsx`** — the shell: owns symbol/timeframe/venue/layout state, builds the
  `PanelContext` once per render, wires the polling and quote hooks and the SSE
  ping, and assembles the toolbars, tool rail, chart grid, and panel tabs from the
  registries. The component catalog is in [UI components](ui-components.md).

## Component index

| File | What it is |
|---|---|
| `lib/chartTypeRegistry.ts` | chart-type registry (10 main-series types) + `toolbarChartTypes` / `chartTypeById` |
| `lib/indicatorRegistry.ts` | indicator registry (~27) + search/category/params accessors |
| `lib/drawToolRegistry.ts` | drawing-tool registry (grouped) + tool controls + anchor/crosshair accessors |
| `lib/panelRegistry.tsx` | panel registry (right/bottom slots) + `PanelContext` + `panelsForSlot` |
| `lib/commandRegistry.ts` | Cmd-K command registry, assembled from the other registries + app actions |
| `lib/contextMenuRegistry.ts` | chart right-click menu items from a `CtxMenuContext` |
| `lib/layouts.ts` | multi-chart layout registry + `PaneState` / `fitPanes` / `makePane` |
| `lib/watchGroups.ts` | watchlist section registry (predicate-matched) + `groupSymbols` |
| `lib/api.ts` | the `QuantClient` — typed REST over `quant serve` (Tauri HTTP plugin) |
| `lib/usePolling.ts` | interval fetcher hook with generation-token staleness guard |
| `lib/useQuotes.ts` | watchlist pseudo-quote from daily bars (real L1 feed planned) |
| `lib/useEventStream.ts` | `/events` SSE subscription (best-effort, poll is the fallback) |
| `lib/settings.ts` | connection (base URL + token) persisted to `localStorage` |
| `lib/alerts.ts` | server-persisted alert definitions + client-side crossing/firing |
| `lib/themes.ts` | theme registry (CSS-var palettes) + `applyPalette` / `isDark` |
| `lib/useTheme.ts` | resolve/apply/persist the active palette; returns it for the canvas |
| `lib/drawings.ts` | pure drawing engine (model · geometry · renderer · hit-test · magnet) |
| `lib/indicators.ts` | client-side indicator math (display-only; engine is authoritative) |
| `lib/chartConfig.ts` | shared chart config types + defaults |
| `lib/chartTransforms.ts` | pure bar→series transforms (columns, high-low) |
| `types.ts` | REST response shapes + `TIMEFRAMES` / `VENUES` (mirror the server) |
| `App.tsx` | the workspace shell — state, data-layer wiring, registry assembly |
