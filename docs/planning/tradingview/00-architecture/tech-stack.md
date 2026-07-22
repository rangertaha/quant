# Tech stack — industry-standard choices per layer

Rule: **boring, widely-known libraries** — every choice is the thing most
React engineers already know, with the alternative considered and the reason
recorded. No bespoke machinery where a standard exists.

![Tech stack map](tech-stack.svg)

| Concern | Choice | Why | Considered & rejected |
|---|---|---|---|
| L0 HTTP tier | **TanStack Query** | caching, retries, invalidation, devtools; SSE pushes into the cache via `queryClient.setQueryData` — the standard "REST snapshot + stream updates" pattern | hand-rolled hook caching (maintenance, no devtools) |
| L0 server types | **openapi-typescript** codegen from `quant serve`'s `/openapi.yaml` → `lib/api-types.gen.ts`; CI fails on drift | the server already publishes OpenAPI; generated types kill FE/BE drift | hand-written TS types (drift), tRPC (server is Rust) |
| L1 stores | **zustand** (+`persist` middleware for the localStorage tier; small custom middleware bridging `broadcast: true` events to `BroadcastChannel`) | tiny, `useSyncExternalStore`-based, usable outside React (bots, palette), the de-facto standard | Redux Toolkit (ceremony), Jotai (atom model fits worse for store-shaped contracts), hand-rolled |
| Runtime validation | **zod** | validates `LayoutDoc`/`DashboardDoc`/`QuerySpec` at boundaries + powers migration guards; pairs with SchemaForm | io-ts (less common), manual guards |
| L3 tables | **TanStack Table** (headless) + **TanStack Virtual** | `<DataTable>` becomes column-config glue over the standard headless core; virtualization is non-negotiable at blotter sizes | AG Grid (heavy, licensing), hand-rolled (sorting/tree/virtual all reinvented) |
| L3 forms | **react-hook-form** + zod resolver | `<SchemaForm>` renders our `FieldSchema`/`styleSchema`; RHF owns state/validation | Formik (legacy), uncontrolled hand-rolled |
| Dashboard grid | **react-grid-layout** | drag/resize grid; **Grafana itself uses it** — exactly the 09 model | dockview (docking ≠ grid), custom DnD |
| Reordering DnD | **dnd-kit** | object-tree/watchlist reorder, rail customization | react-dnd (older API) |
| Split panes / collapse | **react-resizable-panels** | drag handles on every shell split + collapsible panels (06-shell); sizes persist in the layout document | hand-rolled splitters, allotment (less common) |
| Charts | **lightweight-charts v5** + its **custom-series / series-primitives plugin API** | plot blocks (`<SeriesRenderer>`) and simple anchored primitives ride the official plugin seam; `<OverlayCanvas>` stays ours for hit-testing/drag (plugins don't do interaction) | ECharts/uPlot for panels? — no: one chart engine, 2D-only (a SciChart-based 3D view was tried and removed) |
| Dates/timezones | native **Intl** + **date-fns-tz** where Intl falls short | the 134-zone menu is `Intl.supportedValuesOf('timeZone')`; no bundled tz database | Luxon (heavier), moment (deprecated) |
| Decimal exactness | prices stay **strings** end-to-end; **decimal.js** only where the UI must do arithmetic (format store, position math) | preserves the Decimal128/exactness principle (task #36) — the UI never rounds through `number` | float math (loses exactness), BigInt scaling (awkward for display) |
| Code editor (apps) | **Monaco** | the VS Code editor — Rhai Studio, query editor (09), config editing; lazy-loaded, never on the critical path | CodeMirror 6 (fine, but Monaco is what users expect from an IDE-grade app) |
| Component workshop | **Storybook** | primitives developed/reviewed in isolation; stories double as visual-regression fixtures ([testing.md](testing.md)) | Ladle (lighter but less standard) |
| Multi-window | **Tauri `WebviewWindow`** (native), `window.open` fallback in browser dev | real OS windows, monitor placement (06 detached-windows) | dockview popouts (in-page only) |

## Adoption rules

1. **Codegen is a build step, not a suggestion** — `pnpm gen:api` regenerates
   `api-types.gen.ts`; CI diffs it against `/openapi.yaml`. Every new route in
   [backend-contract.md](backend-contract.md) lands in the spec first.
2. **Stores are zustand, contracts stay ours** — the TV-shaped APIs
   (`IWatchListApi`-like, `ISelectionApi`-like) are the public surface;
   zustand is the implementation detail behind them.
3. **No second table/form/grid lib ever** — a need the chosen lib can't meet
   goes through this file as an amendment, not a parallel dependency.
4. **Bundle discipline** — decimal.js, Storybook, Playwright are dev/lazy;
   the shell's critical path stays lightweight-charts + zustand + TanStack
   Query/Table.

**Done when:** `ui/package.json` matches this table, `gen:api` runs in CI, and
a grep finds no hand-rolled equivalent of any row.
