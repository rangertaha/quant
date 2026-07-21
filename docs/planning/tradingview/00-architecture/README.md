# 00 · Architecture — the component model

Everything in folders 01–08 is **composed from a small set of reusable
components**, layered so dependencies only point downward. A feature is a
registry entry that *references* components; components never know which
features use them. This folder is the contract the other eight build on.

![Layered component model](architecture.svg)

## The six layers

| Layer | What lives here | Rule |
|---|---|---|
| **L5 · Hosts** | `App` shell, `PanelHost` window route, `ChartPane` grid | A host mounts surfaces by reading registries + `LayoutDoc`; it owns zero feature logic |
| **L4 · Surfaces** | panels, toolbars, dialogs, the chart pane, DOM ladder | A surface is a thin composition of L3 primitives driven by L2 registry data |
| **L3 · Primitives** | `SchemaForm`, `DataTable`, `OverlayCanvas`, `SeriesRenderer`, `TabbedDialog`, `PanelFrame`, `Ladder`, `LegendRow`, `Flyout` | Generic, feature-blind, ≥2 consumers each — else it stays private to its feature |
| **L2 · Registries** | `chartType` · `indicator` · `drawTool` · `panel` · `command` · `contextMenu` · `toolbar`⛔ · `feature`⛔ · `marks`⛔ · `tradeOverlay`⛔ | The extension mechanism: one `Def` entry per feature, consumed generically |
| **L1 · Stores** | `appEvents` bus⛔ · `AppConfig`🟡 · `LayoutStore`🟡 · `DrawingsStore`✅ · `SelectionStore`⛔ · `WatchlistStore`🟡 · `CommandStack`⛔ · `format`⛔ · `windows`⛔ | State + services; expose TV-API-shaped contracts so palette/bots get the same reach TV's embedder API gives |
| **L0 · Data access** | `QuantClient` ✅ · `useEventStream` ✅ · per-resource hooks (`useBars`✅ · `useQuotes`🟡 · `useBook`⛔ · `useOrders`⛔ · `useMarks`⛔) | One hook per server resource, all the same shape: `{data, live}` over HTTP + SSE — the only layer that talks to `quant serve` |

## Composition rules (enforced in review)

1. **Downward dependencies only.** L4 may import L3/L2/L1/L0; L3 may import
   L1/L0; registries hold plain data + pure functions. No surface imports
   another surface.
2. **Features are data.** Adding a chart type, indicator, drawing tool, panel,
   toolbar button, context item, mark type, or trade overlay = one registry
   entry. If a feature needs a component change, first ask whether the
   component is missing a *generic* capability.
3. **Primitives earn their place.** A primitive must have ≥2 real consumers
   (see [composition-map.md](composition-map.md)); single-use helpers live
   beside their feature.
4. **Stores are the API.** Every store's public surface mirrors the TV
   interface it replaces (`IWatchListApi`, `ISelectionApi`, save/load adapter,
   widget subscriptions) — that's what makes palette commands, bots, and
   detached windows equal citizens.
5. **Events over props.** Cross-surface coordination rides `appEvents`
   (in-process + `BroadcastChannel` for detached windows) — never prop
   drilling, never surface-to-surface imports.
6. **One render seam per medium.** Series pixels go through `SeriesRenderer`
   plot blocks; anchored vector overlays (drawings *and* trading lines *and*
   selection handles) go through `OverlayCanvas` layers; tabular data through
   `DataTable` column configs. New features plug blocks/layers/columns in —
   they do not open new canvases.

## Files

| File | Contents |
|---|---|
| [components.md](components.md) | the component catalogue — contract, status, consumers, owning milestone for every L0–L3 component |
| [composition-map.md](composition-map.md) | the reuse matrix: feature areas × components, proving each primitive's ≥2 consumers |

## How 01–08 use this folder

Each area folder's Plan sections name the components they **compose from**
(linked back here) and only spec what is genuinely theirs: registry entries,
schemas, and server routes. When an area file says "build X once, reuse
everywhere", X is defined here and listed in the catalogue — the area keeps
only its consumer-side requirements.

**Done when:** every component in [components.md](components.md) has one
implementation consumed by all its listed consumers; no area folder ships a
private copy of a catalogued capability.
