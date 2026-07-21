# 06 · Shell — top toolbar, widget bar, multi-chart layouts

> Mirrors TV docs: **UI Elements → Top Toolbar**, **Widget Bar**
> (watchlist / details / news), and **multiple-chart layouts**.

The shell is everything around the chart canvas: the top toolbar row, the
right-hand widget bar (`RightRail`), the bottom strip (tabs / range / replay),
and the machinery that splits the chart area into multiple linked panes. The
chart area itself is [03-chart](../03-chart/README.md); the drawing rail and
object tree are [05-drawings](../05-drawings/README.md); persistence of
everything here goes through [07-storage](../07-storage/README.md).

![Shell wireframe](shell.svg)

## Contents

| File | Covers | Status |
|---|---|---|
| [top-toolbar.md](top-toolbar.md) | every toolbar control: symbol-search dialog (facets, spreads, `SearchSymbolResultItem` → `GET /search` schema, `symbol_search_complete` hook), interval/chart-type/indicator favorites, `time_frames`/`TimeFrameItem` range-bar config, `custom_formatters` + `ISymbolValueFormatter` formatting seams, snapshot variants, undo/redo, save/load, custom buttons, shortcuts | 🟡 core ✅; favorites / compare / snapshot / fullscreen / undo-redo / custom buttons ⛔; range-bar presets + formatting hardcoded |
| [watchlist-details-news.md](watchlist-details-news.md) | widget-bar panels + TV `WidgetBarParams`/`WatchlistSettings` shape: full `IWatchListApi` (12 methods + 5 events → `lib/watchGroups.ts` store parity), sections/columns/import-export, quote contract, details fields, `NewsItem`/`GetNewsResponse` news contract + refresh model, data window | 🟡 watchlist + details client-side; data window ✅; news ⛔️ext |
| [multi-chart-layouts.md](multi-chart-layouts.md) | TV's ten `LayoutType` grid codes, widget-level API (pane addressing, `setLayout`, five `IWatchedValue<boolean>` sync flags), per-chart vs layout-global persistence, four sync dimensions as per-group toggles | 🟡 grid exists; no sync, no per-pane symbol |
| [detached-windows.md](detached-windows.md) | **beyond-TV**: panels/chart panes as real OS windows (Tauri `WebviewWindow` + `PanelHost` route), `BroadcastChannel` event transport, follow/pin context, `LayoutDoc.windows[]` persistence | ⛔ single window today; lands with F5 |

## Our state (summary)

| Piece | Status | Where |
|---|---|---|
| TopToolbar (symbol · interval · chart type · indicators · layout · settings) | ✅ | `ui/src/components/tv/TopToolbar.tsx` |
| SymbolSearch (queries `GET /search`) | ✅ | `tv/SymbolSearch.tsx` |
| RangeBar · ReplayBar · bottom Tabs | 🟡 work; RangeBar presets hardcoded, not `TimeFrameItem` config | `tv/RangeBar.tsx` · `tv/ReplayBar.tsx` · `tv/Tabs.tsx` |
| CommandPalette (⌘K, built from the other registries) | ✅ | `tv/CommandPalette.tsx` |
| ChartContextMenu (registry-driven) | ✅ | `tv/ChartContextMenu.tsx` |
| LayoutMenu + multi-pane grid | 🟡 no cross-pane sync | `tv/LayoutMenu.tsx` · `ChartPane.tsx` |
| Watchlist | 🟡 client-derived quotes | `Watchlist.tsx` · `lib/watchGroups.ts` |
| DetailsPanel | 🟡 client-side aggregates | `tv/DetailsPanel.tsx` |
| DataWindowPanel (TV's `datawindow` widget) | ✅ | `tv/DataWindowPanel.tsx` |
| News | ⛔️ext dimmed placeholder | `tv/RightRail.tsx` |
| Compare · snapshot · fullscreen · undo/redo · custom toolbar buttons | ⛔ | see [top-toolbar.md](top-toolbar.md) |
| Formatting module (TV `custom_formatters` seam; decimal-aware prices) | ⛔ ad-hoc `toFixed` per component | plan in [top-toolbar.md](top-toolbar.md) |

## Milestones touching this area

- **F1** — snapshot export + fullscreen (two toolbar buttons).
- **F4** — the command/undo stack; the toolbar's undo/redo buttons ride on it.
- **F5** — compare overlay + linked multi-chart groups + detached windows
  (they share the broadcast/sync layer; detach-and-follow is shippable first).
- **B1** — quote pipeline; turns the watchlist and details panels live.
- **B3** — charts storage; server persistence for watchlists and layouts.

## Plan

**Focus & panel navigation** (pro-terminal feel): Ctrl+Tab / Ctrl+Shift+Tab
cycles panels in visual order with a visible focus ring; the focused panel
owns keystrokes and shows it (header accent); Escape returns focus to the
chart. Bindings live on `commandRegistry`; the focus ring is a theme token.

**Resizable & collapsible regions**: every shell split — rail ↔ chart ↔
right rail, chart ↔ bottom strip, panel ↔ panel within a slot, and dashboard
grid rows — gets a **drag handle** (via `react-resizable-panels`,
[tech-stack](../00-architecture/tech-stack.md)); every panel gets a
**collapse** control (chevron + double-click on the handle) that folds it to
an edge tab, IDE-tool-window style, restorable by click or its shortcut.
Sizes and collapsed states persist in the layout document
(`panels` state, 07-storage) and per detached window in `windows[]`; min-size
constraints come from each `PanelDef`/`AppDef` so a drag can never crush a
panel below usability.

Work the three files below in the order listed: toolbar gaps first (small,
F1-sized), widget-bar panels as B1 lands, linked layouts with F5. Everything
lands as registry entries (`toolbarRegistry`, `panelRegistry`,
`commandRegistry`) — no new hardcoded shell wiring. Each file now carries the
TV **type tables** behind its surface (`IWatchListApi`, `TimeFrameItem`,
`CustomFormatters`/`ISymbolValueFormatter`, `SearchSymbolResultItem`, the
widget-level layout/sync API) mapped onto our stores — those tables are the
API contracts the stores (`lib/watchGroups.ts`, `lib/layouts.ts`,
`lib/format.ts`) implement, so palette commands and bots get the same
programmatic reach TV's embedder API gives.

**Done when:** each file below reads ✅ on its own done-when line and the
summary table above has no ⛔ rows left except News (⛔️ext by policy).
