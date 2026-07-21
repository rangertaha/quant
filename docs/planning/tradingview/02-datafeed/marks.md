# Marks — bar bubbles and timescale flags

> Mirrors TV docs: **Connecting Data → Marks** (`getMarks`, `getTimescaleMarks`,
> UDF `/marks` + `/timescale_marks`).

![Marks](marks.svg)

## TV feature surface

Two kinds of event badges, both fetched per visible range (re-requested on
every range change, keyed by `id` for dedupe) and both opt-in via
`DatafeedConfiguration` flags returned from `onReady`:

| Kind | Where it renders | Enable flag | Datafeed method |
|---|---|---|---|
| Bar marks | Colored bubbles **under bars** (only on bars that exist) | `supports_marks` | `getMarks(symbolInfo, from, to, onDataCallback: GetMarksCallback<Mark>, resolution)` |
| Timescale marks | Flags **on the time axis** with tooltip | `supports_timescale_marks` | `getTimescaleMarks(symbolInfo, from, to, onDataCallback: GetMarksCallback<TimescaleMark>, resolution)` |

### `Mark` (bar mark) shape

| Field | Type | Req | Notes |
|---|---|---|---|
| `id` | `string \| number` | ✓ | Unique per symbol; dedupe key across range fetches |
| `time` | `number` | ✓ | Unix **seconds**; snapped to the covering bar |
| `color` | `MarkConstColors \| MarkCustomColor` | ✓ | Named (`red\|green\|blue\|yellow`) or `MarkCustomColor = {border: string, background: string}` (any CSS color) |
| `text` | `string` | ✓ | Tooltip/popup body (HTML-ish text) |
| `label` | `string` | ✓ | 1–2 chars shown inside the bubble (e.g. `E`, `D`, `S`) |
| `labelFontColor` | `string` | ✓ | Label text color |
| `minSize` | `number` | ✓ | Min bubble diameter in px |
| `borderWidth` / `hoveredBorderWidth` | `number` | — | Bubble border, rest/hover |
| `imageUrl` | `string` | — | Image inside the bubble (SVG/PNG/JPEG URL or `data:` URI) |
| `showLabelWhenImageLoaded` | `boolean` | — | Keep label over image (default `false`) |

### `TimescaleMark` shape

| Field | Type | Req | Notes |
|---|---|---|---|
| `id` | `string \| number` | ✓ | Unique per symbol |
| `time` | `number` | ✓ | Unix **seconds** |
| `color` | `string` | ✓ | Flag color |
| `label` | `string` | ✓ | Character in the flag |
| `tooltip` | `string[]` | ✓ | Tooltip lines |
| `shape` | `TimeScaleMarkShape` | — | `circle` (default) \| `earning` \| `earningUp` \| `earningDown` |
| `labelFontColor` | `string` | — | Defaults to `color` |
| `imageUrl` / `showLabelWhenImageLoaded` | `string` / `boolean` | — | As on `Mark` |

### UDF routes

`GET /marks?symbol&from&to&resolution` → response-as-a-table
(`{id:[], time:[], color:[], text:[], label:[], labelFontColor:[], minSize:[]}`
or an array of objects); `GET /timescale_marks?...` → array of objects.
Both gated by the `/config` `supports_*` flags.

## Our state

| Piece | Status | Where |
|---|---|---|
| Marks route / store | ⛔ | Nothing — no `/marks`, no event store |
| Render seam | ✅ | `lightweight-charts` v5 series-markers plugin (`createSeriesMarkers`) covers bar-mark bubbles; time-axis flags need a small custom primitive |
| Event sources — crypto | ⛔ | Venue status/listing/halt feeds not ingested; `/events` SSE carries run pings only |
| Event sources — equity | ⛔️ext | Splits/dividends/earnings need an equity data venue we don't have |
| Precedent registries | ✅ | `indicatorRegistry`/`panelRegistry` pattern to clone for a `marksRegistry` |

## Plan

1. **Events store + route** *(backend, post-B1, independent of B4/B6)* —
   capture real venue events at ingest time (listings, delistings, trading
   halts/resumes for crypto; market open/close/resolve for Polymarket/Kalshi
   when those venues land) into the catalogue; serve
   `GET /marks?symbol&venue&from&to&kind=bar|timescale` returning
   TV-shaped `Mark[]` / `TimescaleMark[]`. Real events only — no
   synthesized markers.
2. **`marksRegistry`** *(frontend)* — one entry per event kind mapping to
   style: `{kind, label, color, shape, target: bar|timescale}` (e.g. halt →
   red `H` bar mark; listing → blue `L` timescale flag; earnings → `earning`
   shape, ⛔️ext). Generic fetcher re-queries on visible-range change and
   dedupes by `id`, mirroring `getMarks` semantics.
3. **Render** — bar marks via the series-markers plugin; timescale flags via a
   time-axis primitive; both toggleable, listed in the object tree, persisted
   in the layout document (07-storage). Marks-visibility flag lives with the
   chart settings (03-chart).
4. **Equity corporate actions** — ⛔️ext until an equity venue with
   splits/dividends/earnings data joins; the route and registry are already
   shaped for them (`earningUp`/`earningDown`, `S`/`D` labels).

**Done when:** a chart over a symbol with real captured events shows bar
bubbles and timescale flags fed by `GET /marks` through `QuantClient`, styled
by `marksRegistry` entries, re-fetched per visible range and deduped by `id`;
symbols with no events show nothing (no placeholder marks); equity corporate
actions remain an explicit ⛔️ext row, not a stub.
