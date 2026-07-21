# Multi-chart layouts — grids and linked groups

> Mirrors TV docs: **Trading Platform → multiple-chart layouts**
> (`LayoutType`, `setLayout`, and the sync toggles).

![Multi-chart layouts wireframe](multi-chart-layouts.svg)

## TV feature surface

| Concept | What it does |
|---|---|
| Grid presets | `LayoutType` codes: `s` (single) · `2h` · `2v` · `2-1` · `3h` · `3v` · `3s` · `4` (2×2) · `6` · `8` — up to 8 charts; `widget.setLayout(type)` / `layout()` / `layoutName()` |
| Per-chart state | Each pane has its own symbol, interval, chart type, studies, drawings; `widget.chart(index)` / `activeChart()` / `chartsCount()` address them |
| Sync dimensions | Layout-menu toggles, one watched boolean each: **symbol** (`symbolSync()`), **interval** (`intervalSync()`), **crosshair** (`crosshairSync()`), **time** (`timeSync()`) and **date range** (`dateRangeSync()`) |
| Sync scope | TV's toggles are **layout-global** — all panes sync or none; there is no per-group linking in the library |
| Layout saving | The whole arrangement (grid type + every pane's state + sync flags) is one saved layout document |

**Widget-level API** — the programmatic surface behind the shell, and the
model for our layout store's API:

| Method | Signature | Notes |
|---|---|---|
| `chart` | `(index?: number) → IChartWidgetApi` | address any pane by index |
| `activeChart` | `() → IChartWidgetApi` | the pane the toolbar drives |
| `activeChartIndex` | `() → number` | |
| `setActiveChart` | `(index: number) → void` | programmatic pane focus |
| `chartsCount` | `() → number` | panes in the current grid |
| `layout` | `() → LayoutType` | current grid code |
| `setLayout` | `(layout: LayoutType) → void` | switch grids; pane state is kept for panes that survive |
| `layoutName` | `() → string` | name of the saved layout document |
| `symbolSync` · `intervalSync` · `crosshairSync` · `timeSync` · `dateRangeSync` | `() → IWatchedValue<boolean>` | one watched flag each: `getValue` / `setValue` / `subscribe` |

The five sync toggles being `IWatchedValue`s is the key design point: the
layout menu, the saved document, and any embedder code all read/write the
*same* observable flag — there is no separate "sync API". **Persistence
model**: per-chart state (symbol, interval, chart type, studies, drawings)
serializes per pane; the grid code, sync flags, and widget-bar arrangement
are layout-global and saved once in the same document, so a restored layout
comes back with its sync configuration intact.

## Our state

| Piece | Status | Where |
|---|---|---|
| LayoutMenu with grid presets | 🟡 menu exists; preset set smaller than TV's 10 codes | `tv/LayoutMenu.tsx` |
| Multi-pane grid rendering | 🟡 panes render; no cross-pane sync | `ChartPane.tsx` |
| Per-pane symbol / interval | ⛔ panes follow the global symbol | milestone **F5** |
| Link groups / sync toggles | ⛔ | milestone **F5** |
| Persistence | 🟡 `lib/layouts.ts` localStorage; unified doc is F1, server is B3 | [07-storage](../07-storage/README.md) |

Per-pane *objects* (indicators, drawings) are inventoried by the object tree —
see [05-drawings](../05-drawings/README.md).

## Plan

1. **Grid presets** — extend `LayoutMenu` to TV's full `LayoutType` set —
   `s / 2h / 2v / 2-1 / 3h / 3v / 3s / 4 / 6 / 8` — each one preset entry
   (id + CSS-grid template) rendered by the same `ChartPane` grid; presets are
   data, not components.
2. **Per-pane state** — each pane owns
   `{ symbol, interval, chartType, indicators, drawingsRef, linkGroup }`,
   stored as a `panes[]` array in the F1 layout document; the active pane
   drives the toolbar, and toolbar changes apply to the active pane.
3. **Sync — four dimensions, per-group toggles** — a small badge on every pane
   cycles `none / A / B / C / D`; each group carries four independently
   toggleable flags (layout-menu checkboxes per group):
   - **symbol** — changing one member's symbol changes all members;
   - **interval** — same for interval;
   - **crosshair** — hover broadcasts the crosshair time over the 01-widget
     event bus; member panes position their crosshair at that time via the
     lightweight-charts API;
   - **date range** — visible-range changes (pan/zoom, RangeBar picks)
     broadcast `{from, to}`; members apply it, covering TV's separate
     time-sync toggle too.
   TV's layout-global toggles are the degenerate case: every pane in group A
   with all four flags on. Groups are a strict superset — keep them.
4. **Store API parity** — `lib/layouts.ts` grows the widget-table surface:
   `pane(index)` / `activePane()` / `activePaneIndex()` / `setActivePane(i)` /
   `paneCount()` / `layout()` / `setLayout(preset)` / `layoutName()`, with
   each group's four sync flags as subscribable store fields (our
   `IWatchedValue<boolean>` equivalent) — the layout menu badges, the
   persisted document, and palette commands all read/write the same
   observables, mirroring TV's single-source design.
5. **Persistence** — the grid preset, `panes[]` (per-pane symbol / interval /
   chart type / indicators / drawingsRef — TV's per-chart state), and group
   assignments with their four flags (TV's layout-global sync flags,
   generalized) live in the layout document (F1) and round-trip through
   `PUT /layouts` when B3 lands; switching named layouts swaps the whole
   arrangement, sync configuration included.

**Done when:** all ten TV grid codes render from data-only presets; a 2×2
layout with two link groups follows symbol/interval changes within each group
only; crosshair and date range track across group members in real time with
each dimension toggleable per group; the store exposes the widget-table API
(pane addressing, active-pane switching, subscribable sync flags) so palette
commands and bots drive layouts without component code; and the full
arrangement (preset + per-pane state + groups/flags) survives restart and a
server round-trip via 07-storage.
