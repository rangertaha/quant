# Object Tree — every chart object, listed and controllable

> Mirrors TV docs: **UI Elements → Object Tree** (the widget-bar Objects panel).

![Object tree panel wireframe](object-tree.svg)

## TV feature surface

| TV concept | What it does |
|---|---|
| Object tree panel | Hierarchical list: panes → drawings + indicators, newest on top |
| Per-object controls | Select (syncs with chart selection), show/hide, lock, delete |
| Reorder | Drag rows to change z-order; move objects between panes |
| Jump-to | Clicking a row scrolls/highlights the object on the chart |
| Data window tab | Shares the panel with per-object values (we have `DataWindowPanel` ✅) |

## Our state

| Piece | Status | Where |
|---|---|---|
| Panel host + registry (right rail) | ✅ | `ui/src/lib/panelRegistry.tsx`, `RightRail` |
| Drawings state (array per symbol; array order = z-order) | ✅ | `Chart.tsx` + localStorage (→ 07-storage) |
| Active indicators (`IndicatorConfig.items: ActiveIndicator[]`) | ✅ | `ui/src/lib/chartConfig.ts` |
| Chart selection + delete of a single drawing | ✅ | `Chart.tsx`, `DrawStyleBar` |
| Per-object `visible` / `locked` fields | ⛔ | `Drawing` and `ActiveIndicator` lack them; only global lock/hide toggles exist |
| Object Tree panel itself | ⛔ | milestone **F2** |

## Plan (milestone F2)

1. **Model fields** — add optional `visible?: boolean` and `locked?: boolean`
   (default true/false) to `Drawing` (`lib/drawings.ts`) and `ActiveIndicator`
   (`lib/chartConfig.ts`). Renderer skips `visible === false`; hit-test and
   drag skip locked/hidden objects. Global rail lock/hide toggles remain as
   overrides on top.
2. **`ObjectTreePanel`** — one new `PanelDef` in `panelRegistry.tsx` ("Objects",
   right rail, glyph `🗂`). Pure view over existing state: groups rows by pane
   (main + one per sub-pane indicator), sections **Indicators** (label from
   `IndicatorDef.name` + params) and **Drawings** (label from
   `DrawToolDef.title`, e.g. "Trend line", plus `text` snippet if set),
   topmost object first.
3. **Row actions** — 👁 toggle `visible`, 🔒 toggle `locked`, 🗑 delete
   (indicator rows remove from `IndicatorConfig`, drawing rows from the
   drawings array). Row click selects; selection is **two-way** with the
   chart's selected drawing (one shared `selectedId` lifted state).
4. **Reorder** — drag rows to reorder the drawings array (z-order); indicator
   rows reorder `IndicatorConfig.items` (legend + data-window order follows).
5. **Jump-to** — double-click scrolls the time scale to the object's first
   anchor and flashes its selection handles.
6. **Persistence** — the new fields ride the existing per-symbol drawing store
   and `IndicatorConfig`, both folded into the layout document
   ([07-storage](../07-storage/README.md)); no new storage keys.

Every future F3 indicator and F4 drawing tool appears here automatically —
the panel reads registries and state, never tool-specific code.

**Done when:** every on-chart object is listed under its pane; visibility,
lock, delete, and reorder work per object from the panel; selection syncs both
ways; state survives reload via the layout document.
