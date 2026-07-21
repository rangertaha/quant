# 05 · Drawings — tools, machinery, object tree

> Mirrors TV docs: **UI Elements → Drawings** (+ the Object Tree).

TradingView ships 110+ drawing tools behind its left toolbar; `lightweight-charts`
ships none. We render drawings ourselves on a canvas laid over the chart, anchored
in **data space** (time + price) so they stay pinned through pan/zoom. This folder
covers the tool machinery, the full tool catalogue, and the Object Tree panel.

![Drawing machinery wireframe](drawings.svg)

## TV feature surface

| TV concept | What it does |
|---|---|
| Drawing toolbar | Grouped flyouts of 110+ tools (97 named shape types in the API + icon/emoji/sticker sets); favorites (star tools, `favorites.drawingTools` default); **weak/strong magnet** / stay-in-drawing-mode / lock-all / hide-all / remove-all; `drawings_access` allow/deny list per tool |
| Tool interaction | N-point placement, drag-move, per-anchor edit, floating style toolbar, per-tool settings dialog |
| Drawing templates | Save a tool's style as a named preset; apply as default on create (`drawing_templates` featureset) |
| Drawings API | `createShape` / `createMultipointShape` / `createAnchoredShape` / `createExecutionShape`; `getShapeById` → `ILineDataSourceApi`; `getAllShapes`, `removeEntity`, `removeAllShapes`; `drawing` + `drawing_event` subscriptions; default styles via `linetool*.*` overrides |
| Drawing groups | `shapesGroupController()` — named groups of drawings with group visibility/lock and z-order ops (→ [object-tree.md](object-tree.md)) |
| Object Tree | Panel listing every chart object per pane — select, show/hide, lock, delete, reorder |
| Persistence | Drawings saved in the chart layout; optional separate drawings storage (`saveload_separate_drawings_storage`) |

## Our state

| Piece | Status | Where |
|---|---|---|
| Tool registry (29 rail entries: ~21 tools + cursors/controls) | 🟡 | `ui/src/lib/drawToolRegistry.ts` |
| Render + hit-test engine (one case per `DrawingKind`, pure module) | ✅ | `ui/src/lib/drawings.ts` |
| Overlay canvas + Viewport (data↔pixel each frame) | ✅ | `ui/src/components/Chart.tsx` |
| Drag-move whole drawing + per-anchor endpoint edit | ✅ | `Chart.tsx` |
| Floating style toolbar (color / width / delete) | ✅ | `DrawStyleBar` |
| Grouped rail flyouts + magnet / keep / lock / hide / remove | ✅ | `ToolRail`, `TOOL_CONTROLS` |
| 3-anchor tools (parallel + flat channel only, hardcoded 1/2/3) | 🟡 | `ANCHORS_FOR` in `drawings.ts` |
| Per-symbol persistence (localStorage keys) | 🟡 | → layout document, [07-storage](../07-storage/README.md) |
| Per-tool settings dialog, templates, geometry snapping | ⛔ | — |
| Object Tree panel | ⛔ | [object-tree.md](object-tree.md), milestone F2 |

Adding a tool today = one registry entry + one render case + one hit-test case —
the rail, interaction layer, palette, and context menu pick it up with no other
changes. That property must survive the 90-tool build-out below.

## Plan — machinery first, then packs (milestone F4)

Build the shared machinery **once**, then each tool pack is a mechanical batch
of registry entries + render/hit-test cases.

1. **N-anchor placement** — generalize `ANCHORS_FOR` beyond 1/2/3 to any count
   with **labelled anchors** (pitchfork P0/P1/P2, XABCD's X/A/B/C/D shown while
   placing); ghost preview of the partial tool between clicks.
2. **Per-tool settings dialog** — a schema-driven dialog (same pattern as the
   indicator settings dialog) fed by a `styleSchema` on the tool's registry
   entry (data model: [§ Properties & overrides](#properties--overrides--the-per-tool-style-model)):
   line style/extend flags, fill opacities, per-level toggles for fib,
   R:R inputs for positions. `DrawStyleBar` stays as the quick surface.
3. **Geometry snapping** — extend magnet (OHLC snap exists in `snapToOHLC`) with
   angle snapping (Shift = 45°), horizontal/vertical lock, and equal-spacing
   snap for multi-line tools.
4. **Drawing templates** — save a tool's style as a named preset; apply on
   create; per-tool default template (shares F2's template store, persists via
   the layout document).
5. **Tool packs**, in order — each pack ships rail flyout + palette + context
   menu + object-tree visibility for every tool:
   fib → pitchfork → gann → patterns/Elliott → position/projection → brushes.
   Full inventory with priorities: [catalogue.md](catalogue.md).

Details: [catalogue.md](catalogue.md) · [object-tree.md](object-tree.md)

**Done when:** the machinery supports any anchor count with labels, every tool
has a settings dialog and template support driven from its registry entry, and
each pack lands as pure registry+case additions with move/edit/style/snap
behavior identical to existing tools.

## Drawings API — programmatic create/modify

TV exposes drawings to embedding code: `createShape(point, options)` (1-point),
`createMultipointShape(points, options)`, `createAnchoredShape({x,y}%, options)`
(viewport-pinned), and `createExecutionShape()` (buy/sell arrows, not
user-editable). Options: `shape` (the `SupportedLineTools` name), `text`,
`icon`, `overrides` (style), `lock`, `disableSelection`, `zOrder`,
`showInObjectsTree`, `ownerStudyId` (attach to an indicator). `getShapeById(id)`
returns `ILineDataSourceApi` — `getPoints`/`setPoints`,
`getProperties`/`setProperties`, `bringToFront`/`sendToBack`. Events:
`drawing` (added) and `drawing_event` with types
`create | click | move | points_changed | properties_changed | hide | show | remove`
(verified — `move` fires on whole-drawing drags and always brings
`points_changed` with it; a single-anchor edit fires `points_changed` alone).

Our drawings are already **plain data** (`Drawing` objects in
`lib/drawings.ts`, anchored in time+price), so this is an API wrapper, not new
machinery:

1. **`createDrawing(kind, points, style?, opts?)` → id** — imperative module
   API over the per-symbol drawings store, plus `updateDrawing(id, patch)`,
   `getDrawings()`, `removeDrawing(id)`, `clearDrawings()`. `kind` uses the
   official API names ([catalogue.md](catalogue.md)). `opts` mirrors TV:
   `lock`, `disableSelection`, `showInObjectTree: false`, `zOrder:
   'top'|'bottom'` (array position), `ownerId` (owning indicator/bot; delete
   owner → delete drawing, as TV's `ownerStudyId`).
2. **Consumers** — bots and alert rules place signal drawings (entry arrows,
   S/R zones) through the same API the UI uses; order/position/execution lines
   in [08-trading](../08-trading/README.md) are `createDrawing` clients with
   `lock + disableSelection` (our `createExecutionShape` analog).
3. **Drawing events** — a subscribe hook emitting the TV event set
   (`create`/`move`/`points_changed`/`properties_changed`/…) from the existing
   interaction layer, so panels (object tree, data window) and bots react
   without polling.
4. **Favorites** — star any tool in its flyout → a favorites bar at the top of
   the rail; default set configurable (TV `favorites.drawingTools`); persists
   as a user setting ([07-storage](../07-storage/README.md)).
5. **Magnet strength** — split the magnet toggle into **weak** (snap to OHLC
   only within a px threshold, default) and **strong** (always snap), matching
   TV's two modes; `snapToOHLC` already computes candidates.
6. **Defaults & overrides** — per-tool default style (TV's `linetool*.*`
   override keys) = the F4 `styleSchema` defaults + a config override map
   applied at create time; templates then layer on top.
7. **z-order** — `bringToFront`/`sendToBack` on the drawing handle move the
   object within the drawings array; same operation the Object Tree reorder
   uses ([object-tree.md](object-tree.md)).
8. **Separate drawings storage** — TV can save drawings apart from the layout
   (`saveload_separate_drawings_storage`); our layout document keeps drawings
   in a distinct sub-tree so 07-storage can sync them independently.
9. **Drawing-anchored alerts** — tradingview.com pins alerts to a trendline /
   horizontal line / ray / fib level; the alert condition follows the line
   when it's redrawn. Our alert rules ([08-trading](../08-trading/README.md))
   get an optional `drawingId` anchor: the rule re-derives its price (or the
   sloped line's price-at-bar) from the drawing on every `points_changed`
   event, and is removed with the drawing.

**Done when:** a bot/alert can place, restyle, move, lock, and remove any
catalogued drawing by API name without touching chart internals; UI- and
API-created drawings are indistinguishable (object tree, persistence, events);
favorites and weak/strong magnet ship in the rail; 08-trading's order lines
ride this API.

## Properties & overrides — the per-tool style model

TV styles every tool through one flat namespace: `linetool<name>.<property>`
(e.g. `linetooltrendline.linecolor`), set as defaults in the widget
constructor `overrides` or at runtime via `applyOverrides()` (affects
drawings created **after** the call); a live drawing restyles through
`ILineDataSourceApi.getProperties()/setProperties()`. Each tool's keys are
typed as a `<Tool>LineToolOverrides` interface, but the keys repeat across
tools as a small set of **families** (verified from the trendline / fib
retracement / risk-reward interfaces):

| Family | Representative keys (TV defaults) | Used by |
|---|---|---|
| Line | `linecolor` (`#2962FF`), `linewidth` (2), `linestyle` (0 = solid) | every stroked tool |
| Extend & ends | `extendLeft`/`extendRight` (false), `leftEnd`/`rightEnd` (0 = normal, arrowhead variants) | line family |
| Fill | `fillBackground` (true), `backgroundColor`, `transparency` | shapes, channels, fib |
| Text | `showLabel`/`showText`, `textcolor`, `fontsize` (14), `bold`, `italic`, `horzLabelsAlign`/`vertLabelsAlign` | label-bearing tools |
| Stats | `showBarsRange` / `showDateTimeRange` / `showPriceRange` / `showAngle` / `showDistance` / `showPercentPriceRange` / `showPipsPriceRange` / `showMiddlePoint`, `alwaysShowStats`, `statsPosition` | trend / info / measure |
| Position | `stopLevel`/`profitLevel` (ticks), `riskDisplayMode` (`percents`\|`money`), `accountSize` (1000), `lotSize` (1), `risk` (25), `stopBackground`/`profitBackground` (+`…Transparency`), `compact` | long/short position |
| Levels | `level1..level15.{coeff, color, visible}` — fib retracement ships 15 slots, classic 0…4.236 series visible, spare slots hidden; fan/gann grids use separate `hlevel1–7`/`vlevel1–7` axes; plus `extendLines`, `reverse`, `fibLevelsBasedOnLogScale`, `coeffsAsPercents` | fib / gann family |

**Our state:** `Drawing.style` is an ad-hoc bag; `DrawStyleBar` edits color /
width only; no per-tool defaults, no dialog.

**Plan** — this defines the F4 settings-dialog data model:

1. **`styleSchema` on `DrawToolDef`** = a list of shared **family blocks**
   (`line`, `ends`, `fill`, `text`, `stats`, `position`, `levels(n)`), each a
   typed field set with defaults — e.g. `trend_line` = line + ends + text +
   stats; `fib_retracement` = line + fill + text + levels(15);
   `long_position` = position + text. New tools declare blocks, never fields.
2. **Generic renderers** — the settings dialog renders blocks (same engine as
   the indicator dialog); `DrawStyleBar` shows each block's quick fields.
3. **Defaults map** — `drawingDefaults['trend_line'].line.color` in config =
   our `linetool*.*` analog, applied at create; templates layer on top;
   `updateDrawing(id, {style})` is the `setProperties` analog and emits
   `properties_changed`.

**Done when:** every registry tool declares a `styleSchema` of shared family
blocks; dialog, style bar, defaults map, and templates all read that one
schema; adding a field to a family block surfaces it for every tool using the
block with no per-tool code.

## Selection, clipboard & cross-chart sync

TV exposes selection as `chart().selection()` → `ISelectionApi`:
`add` / `remove` / `set` / `clear` / `contains` / `canBeAddedToSelection` /
`allItems` / `isEmpty` / `onChanged()` subscription. Constraint: indicators
and drawings are mutually exclusive in one selection (adding an indicator
clears the rest); drawing **groups** multi-select alongside drawings.
Clipboard: featureset `datasource_copypaste` (default on) — copy/paste of
drawings and indicators. Multi-chart sync (tradingview.com / Trading
Platform): per-drawing context-menu **"Sync in layout"** (drawing copied to
every chart of the layout showing the **same symbol**; edits propagate live)
and **"Sync globally"** (all layouts); drawings never sync across different
symbols.

**Our state:** single `selectedId` in `Chart.tsx`, single-object delete; no
multi-select, no clipboard; multi-chart layouts land in
[06-shell](../06-shell/README.md).

**Plan:**

1. **Selection store** — lift `selectedId` to a `selection: Set<id>` with a
   module API mirroring `ISelectionApi` (incl. `onChanged`); Shift-click
   adds, marquee drag selects a region; TV's indicators-XOR-drawings rule
   keeps the floating toolbar unambiguous. Object Tree rows and group rows
   drive the same store ([object-tree.md](object-tree.md)).
2. **Multi-object ops** — drag, delete, lock, hide, and "Group selection"
   apply to the whole set.
3. **Clipboard** — Ctrl+C serializes the selected drawings (kind + points +
   style, ids dropped); Ctrl+V pastes with fresh ids at a small bar/price
   offset — works across same-symbol charts since the payload is plain data.
   Our `datasource_copypaste` analog.
4. **Same-symbol sync for free** — our drawings store is keyed per symbol, so
   when 06-shell multi-chart layouts land, two panes on one symbol share
   drawings by construction: TV's "sync in layout" is our **default**. The
   opt-out is a per-drawing "local to this chart" flag (inverse of TV's
   opt-in), carried in the layout document.

**Done when:** multi-select works from chart clicks, marquee, and Object Tree
through one shared selection store exposing the `ISelectionApi` surface;
copy/paste round-trips any catalogued drawing; and two same-symbol panes show
and edit the same drawings live.

## drawings_access — tool allow/deny

TV widget option `drawings_access: AccessList` = `{ type: 'black' | 'white',
tools: [{ name, grayed? }] }` — names match the UI tool titles; a `grayed`
tool renders disabled and clicking it calls `onGrayedObjectClicked` (upsell
hook for embedders). **Ours: honestly N/A** — we are a single-user desktop
app with no embedding host to restrict. If a "simplified mode" ever needs it,
it is a config filter over `drawToolRegistry` visibility (the rail already
renders purely from the registry) — no new machinery. **Done when:** noted as
N/A here and any future need is implemented as registry filtering, not a
parallel access system.
