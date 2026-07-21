# Composition map — who reuses what

The proof of the ≥2-consumer rule: every catalogued component against the
feature areas that compose from it. A feature column touching a component row
means "consumes its contract" — never "has its own copy".

![Composition matrix](composition-map.svg)

Legend: ● consumer · ○ later consumer (feature not yet scheduled). Columns are
the plan folders (+ Bots = our differentiator surfaces).

## Primitives (L3)

| Component | 01 | 02 | 03 | 04 | 05 | 06 | 07 | 08 | Bots |
|---|---|---|---|---|---|---|---|---|---|
| `<SchemaForm>` | ● theme editor | | ● type params | ● settings | ● style dialogs | | | ● alert + ticket fields | |
| `<DataTable>` | | | | | ● object-tree list | ● watchlist | | ● orders/positions/fills | ○ screener |
| `<OverlayCanvas>` layers | | ● bar marks | ● replay cursor | | ● drawings + selection | | | ● order/pos/exec lines | |
| `<SeriesRenderer>` blocks | | | ● chart types | ● 107 indicators | | ● compare | | | ○ signal plots |
| `<TabbedDialog>` | ● settings | | ● chart settings | ● indicator dialog | | | ● layout manager | ● alert dialog | |
| `<PanelFrame>` | | | | | ● object tree | ● all rail panels | | ● account mgr, DOM | ● bots/runs/jobs panels |
| `<Flyout>`/`<RailGroup>` | | | | | ● tool rail | ● toolbar overflow | | | |
| `<LegendRow>` | | | ● OHLC legend | ● per-indicator rows | | ● compare rows | | | |
| `<Ladder>` | | ● book contract | | | | | | ● DOM panel | |
| `<PaletteList>` | ● palette | | | | | ● symbol search | | | |

## Stores & hooks (L0/L1)

| Contract | 01 | 02 | 03 | 04 | 05 | 06 | 07 | 08 | Windows |
|---|---|---|---|---|---|---|---|---|---|
| `appEvents` (+broadcast) | ● owner | | ● crosshair/context | ● add/remove | ● selection events | ● sync flags | ● dirty triggers | ● notifications | ● transport |
| `AppConfig` | ● owner | | ● timezone/scales | | | ● range presets | ● embedded in LayoutDoc | | ● boot theme |
| `LayoutStore` | | | ● pane state | ● indicator sets | | ● grids/sync | ● owner | | ● windows[] |
| `DrawingsStore` | | | | | ● owner | | ● persistence | ● drawing-anchored alerts | |
| `selection` | | | | ● study XOR rule | ● owner | | | | |
| `WatchlistStore` | | | | | | ● owner | ● persistence | ● add-to-watchlist | |
| `commandStack` | ● ⌘Z bindings | | ● scale/type ops | ● add/remove ops | ● draw/edit ops | ● toolbar undo | | | |
| `format` (Decimal) | | ● price scales | ● scale labels | ● value rows | ● stats labels | ● quote columns | | ● qty/PnL/29 formatters | |
| `useBars` | | ● owner | ● chart | ● compute | | ● compare | | | |
| `useQuotes` | | ● owner (B1) | | | | ● watchlist/details | | ● ticket/DOM header | |
| `useBook` | | ● owner (B4) | | | | | | ● ladder | |
| `useOrders`/`usePositions`/`useFills` | | | | | | | | ● owner (B5) | |
| `useMarks` | | ● owner | ● marks layers | | | | | | |

## Reading the map

- **Highest-leverage builds** are the fullest rows: `appEvents`, `format`,
  `<SchemaForm>`, `<DataTable>`, `<OverlayCanvas>` — they appear in 4–8
  columns each, which is why [components.md](components.md) orders the build
  around them.
- **Single-● rows don't exist** — anything that ended up single-consumer was
  moved back into its feature folder rather than catalogued.
- Backend dependencies of the L0 rows: [backend-contract.md](backend-contract.md).

**Done when:** the matrix is realized in code — imports match the map, and a
grep for a second implementation of any row comes back empty.
