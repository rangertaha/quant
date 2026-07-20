# Diagram style — the shared system

Every SVG in this folder follows one visual language so the set reads as a
family. `01-system-dataflow.svg` is the reference implementation; copy its
`<style>`/`<marker>` block verbatim and follow the rules below.

## Hard rules
- **Hand-authored SVG**, not mermaid. `viewBox="0 0 W H"`, `role="img"`, an
  `aria-label`.
- **Straight arrows only** — every `<line>` is purely horizontal or vertical.
  **No diagonals, no elbow/bent arrows.** Route feedback as a single straight
  segment; put boxes on a grid so arrows land in the gaps between them.
- **Theme-aware** — the shared `<style>` defines light values, then a
  `@media (prefers-color-scheme:dark)` block overrides them. Never hard-code a
  color on an element; use the classes.
- **Data-flow-centric** — label arrows with the *data* that moves (bars, orders,
  fills, blobs), not just "calls". Zoom from system → subsystem → component.

## The palette + classes (copy from 01)
Neutral blue-grey grounds; one accent `#3b6ea5` (dark `#6ea3d8`). Classes:
`.bg .band .comp .store .actor .api .planned` (fills) · `.title .eyebrow .lead
.name .sub .bandlbl .flow .tag .foot .lgd` (text) · `.arrow` (accent, solid) ·
`.feed` (lighter, dashed — feedback/planned links). Markers `ah`/`ah2`.

## Structure of every diagram
1. **Eyebrow** (accent, tracked, 10.5px) — scope crumb, e.g. `QUANT ▸ ENGINE ▸ RISK`.
2. **Title** (22px bold) + one-line **lead** (12.5px muted).
3. **Legend** (top-right) when status/type coding is used: `component · store ·
   planned` swatches.
4. **Scope/layer band(s)** — a faint `.band` rect with a `.bandlbl` label, to
   group a row/stage.
5. **Nodes** — rounded rects (`rx=10`), `.comp` (white), `.store` (tinted),
   `.actor` (accent outline), `.planned` (amber dashed + a `.tag` "PLANNED").
6. **Footer** (`.foot`) — one muted line: what doc it companions.

## Status coding
- **Built** → solid `.comp`/`.store`/`.api`.
- **Planned/design** → `.planned` (dashed amber) + a `PLANNED` `.tag`.
- Keep the accent for the **primary** data path; secondary structure stays neutral.

## Naming + placement
- Files: `NN-topic.svg` (two-digit order). One diagram per major section/
  component; embed it in that doc via `![alt](../../diagrams/NN-topic.svg)` and
  list it in `index.md`.
- Use the **current** code names: the DataSource adapters are `Coinbase`,
  `Kraken`, `Binance`, `Massive`; the event log is `EventLog`; the `Event`
  variants are `Bar`, `Order`, `Signal`. Plugins live under `plugins/<kind>/`.

## Verify
- `python3 -c "import xml.dom.minidom;xml.dom.minidom.parse('<file>')"` — well-formed.
- Render check with `rsvg-convert`/any SVG renderer; confirm no overlaps and all
  arrows are straight.
- `make docs-check` stays `docs: ok`.
