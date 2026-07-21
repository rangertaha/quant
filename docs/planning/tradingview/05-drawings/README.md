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
| Drawing toolbar | Grouped flyouts of 110+ tools; favorites; magnet / stay-in-drawing-mode / lock / hide / remove-all |
| Tool interaction | N-point placement, drag-move, per-anchor edit, floating style toolbar, per-tool settings dialog |
| Drawing templates | Save a tool's style as a named preset; apply as default on create |
| Object Tree | Panel listing every chart object per pane — select, show/hide, lock, delete, reorder |
| Persistence | Drawings saved in the chart layout (server charts storage) |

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
   entry: line style/extend flags, fill opacities, per-level toggles for fib,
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
