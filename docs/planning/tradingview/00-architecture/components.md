# Component catalogue — the React library the plan builds

Every reusable unit, as a **React component or hook with a typed contract**.
Status: ✅ exists · 🟡 exists, contract needs widening · ⛔ to build.
"Consumers" links prove the ≥2-consumer rule (full matrix:
[composition-map.md](composition-map.md)).

![Component catalogue](components.svg)

## L0 · Data-access hooks (`ui/src/lib/`)

One hook per server resource; identical shape so surfaces swap data sources
without re-plumbing. All talk to `quant serve` only.

| Hook | Contract | Status | Consumers |
|---|---|---|---|
| `useBars(symbol, tf, range?)` | `{bars, live, loading, error}` — HTTP backfill + SSE tick | ✅ (`usePolling`→B6 stream) | Chart, indicators, compare, replay |
| `useQuotes(symbols[])` | `{quotes: Map<sym, Quote>, live}` — 17-field quote (02) | 🟡 client-derived → B1 | Watchlist, Details, alerts, ticket, DOM header |
| `useBook(symbol, depth?)` | `{snapshot, deltas}` — sorted ladder contract (02) | ⛔ B4 | DOM ladder, order ticket |
| `useOrders() / usePositions() / useFills()` | `{rows, live}` — SSE-fed trading state (08) | ⛔ B5 | Account Manager, chart trade overlays |
| `useMarks(symbol, tf)` | `{barMarks, timescaleMarks}` (02) | ⛔ | Chart marks layer |
| `useQuery(spec)` | `{rows, refresh}` — `QuerySpec` (`{kind:'sql', db, q}` → `POST /query` DataFusion, or `{kind:'stream', hook}`) | ⛔ B7 | dashboard panels (09), ad-hoc panels |
| `useEventStream(topics[])` | raw SSE multiplexer under all of the above | ✅ | every live hook |

## L1 · Stores & services (`ui/src/lib/`)

Plain TS modules with subscribe hooks (`useSyncExternalStore`); contracts
mirror the TV APIs they replace so palette/bots/windows share them.

| Store | Contract mirrors | Status | Consumers |
|---|---|---|---|
| `appEvents` | `subscribe()` 40-event map (01) + `broadcast: true` → `BroadcastChannel` | ⛔ | all surfaces, detached windows, bots |
| `settings` → `AppConfig` | `ChartingLibraryWidgetOptions` subset + `featureRegistry` flags | 🟡 unify keys | hosts, every surface |
| `layouts` → `LayoutStore` | save/load adapter (07) + dirty tracking + `windows[]` | 🟡 | LayoutMenu, hosts, autosave |
| `drawings` → `DrawingsStore` | per-symbol docs + groups + z-order (05) | ✅ grow groups | OverlayCanvas, object tree |
| `selection` | `ISelectionApi` (05) — XOR indicators/drawings, multi-select | ⛔ | OverlayCanvas handles, object tree, DrawStyleBar |
| `watchGroups` → `WatchlistStore` | `IWatchListApi` 12 methods + 5 events (06) | 🟡 | Watchlist panel, palette, bots |
| `commandStack` | undo/redo of store mutations (F4) | ⛔ | drawings, indicators, layout edits, ⌘Z |
| `format` | `custom_formatters` + `ISymbolValueFormatter` — **Decimal-aware** | ⛔ | every price/qty render (02/06/08) |
| `windows` | `detachPanel/attachPanel` over Tauri `WebviewWindow` (06) | ⛔ | PanelFrame, palette, LayoutStore |

## L1½ · React providers (`ui/src/components/providers/`)

Context seams that scope store state down the tree — components read them with
hooks and never care where the value comes from. Providers **nest**: window →
dashboard/layout → panel, innermost wins.

| Provider | Contract | Status | Consumers |
|---|---|---|---|
| `<TimeRangeProvider>` + `useTimeRange()` | `{range: {from, to} \| Preset, setRange, asOf?}` — the shared time range for **every graph/table in scope**; a dashboard's range control sets it once, all panels follow; syncs across a link group / detached windows via `appEvents` (`dateRangeSync`); `asOf` carries the workspace replay clock; persisted per scope in `LayoutDoc`/`DashboardDoc` | ⛔ | charts (03), compare (06), every dashboard viz (09), tape/blotters (08), `RangeBar` (writes it) |
| `<LinkGroupProvider>` + `useLinkGroup()` | `{groupId, symbol, interval}` — Bloomberg-style color-group scope ([pro-features](pro-features.md)); panels follow their group's context | ⛔ | all panels/apps, detached windows |
| `<CrosshairProvider>` + `useCrosshair()` | **optional** shared crosshair (Grafana shared-tooltip / TV `crosshairSync`): `{pos: {time, price?, sourceId} \| null, setPos}` — opt-in per scope (`sharedCrosshair` flag on a dashboard/group); charts publish on hover (rAF-throttled via `appEvents`, cross-window incl.); every graph in scope renders the time marker (price line too when same symbol+scale); `<DataWindowPanel>`/tooltips read the same value | ⛔ | chart panes (03), dashboard viz (09), Data Window (06), tape/blotter row-highlight (08) |
| `<ThemeProvider>` / `<ConfigProvider>` | theme tokens · `AppConfig` + feature flags (`useFeature`) | 🟡 formalize existing | everything |

Rule: a graph never owns its time range — it renders `useTimeRange()`; a
panel never owns its symbol — it renders `useLinkGroup()`. Overrides are
provider nesting (a pinned panel wraps itself in its own provider), not props.

## L2 · Registries (`ui/src/lib/*Registry.ts`)

The single generic pattern — `Registry<Def>` (id, label, category, def-specific
data + pure functions). Existing six ✅: `chartType`, `indicator`, `drawTool`,
`panel`, `command`, `contextMenu`. To add ⛔: `toolbar` (01), `feature` (01),
`marks` (02), `tradeOverlay` (08), `viz` (09 — visualization types for custom
panels), `app` (10 — workbench apps: Rhai Studio, Entity Viewer, Backtest
Lab…). Registries are data — no React in them. **All registries accept
namespaced app contributions** (`app:<id>/<entry>`, added on enable, removed
on disable — [10-apps](../10-apps/README.md) contribution points), so apps
extend the shell through the same seam features use.

## L3 · React primitives (`ui/src/components/lib/`)

| Component | Props contract (essentials) | Status | Consumers |
|---|---|---|---|
| `<SchemaForm>` | `{schema: FieldSchema[], value, onChange}` — renders TV's 9 input types + `styleSchema` blocks (`line/ends/fill/text/stats/levels(n)`) | ⛔ **the highest-reuse build** | indicator settings (04), drawing settings (05), chart-type params (03), alert dialog (08), order-ticket custom fields (08), theme editor (01) |
| `<DataTable>` | `{columns: ColumnDef[], rows, formatters: format, sort?, highlightDiff?, hierarchy?, cellRenderers?, onRowAction?}` — `ColumnDef` ≈ TV `AccountManagerColumn` + 29 formatter names; `hierarchy` = expand/collapse tree rows; `cellRenderers` = sparkline/heat-bar/progress cells ([design refs](design-references.md)) | ⛔ | Watchlist (06), Account Manager orders/positions/fills (08), object-tree list mode (05), dashboard tables (09), screener (later) |
| `<OverlayCanvas>` | `{layers: OverlayLayer[]}`; `OverlayLayer = {id, hitTest?, render(ctx, viewport)}` — data-anchored (time × price) | ✅ drawings → 🟡 refactor to layers | drawings (05), selection handles (05), trade lines/marks (08), bar marks (02), replay cursor |
| `<SeriesRenderer>` | `{series: NamedSeries[]}`; plot **blocks**: line ✅ · histogram ✅ · area/columns/band/fill/markers/colorers ⛔ (04 enum) | 🟡 | indicators (04), compare (06), chart types (03), server studies (B6) |
| `<TabbedDialog>` | `{tabs: {id, label, node}[]}` + footer actions | ✅ generalize from `ChartSettingsModal` | chart settings (03), indicator dialog (04), alert dialog (08), layout manager (07) |
| `<PanelFrame>` | `{title, actions?, onDetach?, children}` — chrome + detach + context menu | ⛔ | every `panelRegistry` entry (06/08) |
| `<Flyout>` / `<RailGroup>` | grouped icon flyouts | ✅ (`ToolRail`) extract | tool rail (05), toolbar overflow (06) |
| `<LegendRow>` | `{label, values, eye?, settings?, remove?}` | 🟡 extract from `ChartLegend` | OHLC legend, per-indicator rows (04), compare rows |
| `<Ladder>` | `{book, grouping, onPriceClick?}` | ⛔ B4 | DOM panel (08), dashboard viz (09) |
| `<PaletteList>` | filtered command list | ✅ (`CommandPalette`) | palette, symbol search results |
| `<StatTile>` / `<StatStrip>` | `{label, value, delta?, spark?}` — signed-and-colored per [design refs](design-references.md) | ⛔ | dashboard headers (09), under-chart trade stats (08), Details (06) |
| `<VizPanel>` | `{config: PanelConfig}` — `vizRegistry` type × `useQuery` binding inside a `<PanelFrame>` | ⛔ | dashboards (09), any dock slot, detached windows |
| `<CommandBar>` | `<PaletteList>` + `SYMBOL FUNC` shortcode parser over `commandRegistry` + `appRegistry` ([pro-features](pro-features.md)) | ⛔ | shell header, apps launcher (10) |
| `<AppHost>` | mounts an `AppDef` into any surface (page/panel/cell/window) with providers + error boundary + lazy chunk — generalizes `PanelHost` | ⛔ | tab strip, rail, dashboards, detached windows (10) |

## L4/L5 · Surfaces & hosts

Surfaces (`Watchlist`, `AccountManager`, `IndicatorMenu`, `TopToolbar`,
`Chart`, dialogs) are **compositions only** — registry data + L3 primitives +
L1 stores; target size is glue code. Hosts (`App`, `PanelHost`, `ChartPane`
grid) mount surfaces from `LayoutDoc` + `panelRegistry` and own nothing else.

## Build order (component-first)

1. `appEvents` + `AppConfig` unification (F1 prerequisites)
2. `<SchemaForm>` — unblocks settings dialogs in four folders (F3/F4/F7 UIs)
3. `<DataTable>` + `format` — unblocks watchlist upgrade + account manager
4. `<OverlayCanvas>` layer refactor + `selection` — unblocks F4 packs & 08 overlays
5. `<SeriesRenderer>` blocks — unblocks the 82-indicator catalogue at scale
6. `<PanelFrame>` + `windows` — unblocks detached windows
7. `commandStack` — undo/redo across stores

**Done when:** each ⛔ component ships once with its listed consumers migrated
onto it, and no surface holds a private implementation of a catalogued
contract.
