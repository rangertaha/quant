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
| [top-toolbar.md](top-toolbar.md) | every toolbar control, shortcuts, palette equivalence | 🟡 core ✅; compare / snapshot / fullscreen / custom buttons ⛔ |
| [watchlist-details-news.md](watchlist-details-news.md) | widget-bar panels | 🟡 watchlist + details client-side; news ⛔️ext |
| [multi-chart-layouts.md](multi-chart-layouts.md) | grid presets, linked groups, per-pane state | 🟡 grid exists; no sync, no per-pane symbol |

## Our state (summary)

| Piece | Status | Where |
|---|---|---|
| TopToolbar (symbol · interval · chart type · indicators · layout · settings) | ✅ | `ui/src/components/tv/TopToolbar.tsx` |
| SymbolSearch (queries `GET /search`) | ✅ | `tv/SymbolSearch.tsx` |
| RangeBar · ReplayBar · bottom Tabs | ✅ | `tv/RangeBar.tsx` · `tv/ReplayBar.tsx` · `tv/Tabs.tsx` |
| CommandPalette (⌘K, built from the other registries) | ✅ | `tv/CommandPalette.tsx` |
| ChartContextMenu (registry-driven) | ✅ | `tv/ChartContextMenu.tsx` |
| LayoutMenu + multi-pane grid | 🟡 no cross-pane sync | `tv/LayoutMenu.tsx` · `ChartPane.tsx` |
| Watchlist | 🟡 client-derived quotes | `Watchlist.tsx` · `lib/watchGroups.ts` |
| DetailsPanel | 🟡 client-side aggregates | `tv/DetailsPanel.tsx` |
| News | ⛔️ext dimmed placeholder | `tv/RightRail.tsx` |
| Compare · snapshot · fullscreen · custom toolbar buttons | ⛔ | see [top-toolbar.md](top-toolbar.md) |

## Milestones touching this area

- **F1** — snapshot export + fullscreen (two toolbar buttons).
- **F5** — compare overlay + linked multi-chart groups.
- **B1** — quote pipeline; turns the watchlist and details panels live.
- **B3** — charts storage; server persistence for watchlists and layouts.

## Plan

Work the three files below in the order listed: toolbar gaps first (small,
F1-sized), widget-bar panels as B1 lands, linked layouts with F5. Everything
lands as registry entries (`toolbarRegistry`, `panelRegistry`,
`commandRegistry`) — no new hardcoded shell wiring.

**Done when:** each file below reads ✅ on its own done-when line and the
summary table above has no ⛔ rows left except News (⛔️ext by policy).
