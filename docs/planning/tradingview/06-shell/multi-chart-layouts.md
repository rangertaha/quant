# Multi-chart layouts — grids and linked groups

> Mirrors TV docs: **multiple-chart layouts** (Trading Platform grid + symbol
> / interval / crosshair link groups).

![Multi-chart layouts wireframe](multi-chart-layouts.svg)

## TV feature surface

| Concept | What it does |
|---|---|
| Grid presets | 1 / 2 / 3 / 4 / 6 / 8 charts per layout, several split arrangements |
| Per-chart state | Each pane has its own symbol, interval, chart type, studies, drawings |
| Link groups | Color-coded groups per pane; members sync **symbol**, **interval**, **crosshair** (and time/date-range) |
| Layout saving | The whole arrangement is one saved layout document |

## Our state

| Piece | Status | Where |
|---|---|---|
| LayoutMenu with grid presets | ✅ menu | `tv/LayoutMenu.tsx` |
| Multi-pane grid rendering | 🟡 panes render; no cross-pane sync | `ChartPane.tsx` |
| Per-pane symbol / interval | ⛔ panes follow the global symbol | milestone **F5** |
| Link groups (crosshair / symbol / interval) | ⛔ | milestone **F5** |
| Persistence | 🟡 `lib/layouts.ts` localStorage; unified doc is F1, server is B3 | [07-storage](../07-storage/README.md) |

Per-pane *objects* (indicators, drawings) are inventoried by the object tree —
see [05-drawings](../05-drawings/README.md).

## Plan

1. **Grid presets** — extend `LayoutMenu` to the full TV set: 1 / 2 (h+v) /
   3 / 4 (2×2 + splits) / 6 / 8-up, each one preset entry rendered by the same
   `ChartPane` grid — presets are data, not components.
2. **Per-pane state** — each pane owns
   `{ symbol, interval, chartType, indicators, drawingsRef, linkGroup }`,
   stored as a `panes[]` array in the F1 layout document; the active pane
   drives the toolbar, and toolbar changes apply to the active pane.
3. **Link groups (color-group model)** — a small badge on every pane cycles
   `none / A / B / C / D` (TV's colored link icons). A group syncs three
   dimensions, individually toggleable in the layout menu:
   - **symbol** — changing one member's symbol changes all members;
   - **interval** — same for interval;
   - **crosshair** — hover broadcasts the crosshair time over the 01-widget
     event bus; member panes position their crosshair at that time via the
     lightweight-charts API.
4. **Persistence** — the grid preset, `panes[]`, and group assignments live in
   the layout document (F1) and round-trip through `PUT /layouts` when B3
   lands; switching named layouts swaps the whole arrangement.

**Done when:** a 2×2 layout with two link groups follows symbol/interval
changes within each group only, the crosshair tracks across group members in
real time, and the full arrangement (preset + per-pane state + groups)
survives restart and a server round-trip via 07-storage.
