# Drawing tool catalogue — the full official inventory

> Mirrors TV docs: **UI Elements → Drawings → Drawings List**, reconciled against
> the API's `SupportedLineTools` type (the shape names accepted by
> `createShape` / `createMultipointShape`).

![Coverage by family](catalogue.svg)

The complete tool inventory, family by family, using **TradingView's own
toolbar families** (its Drawings List categories). Every row carries the
official **API name** — the exact `SupportedLineTools` string — so our
`drawToolRegistry` ids can converge on the same vocabulary and a future
`createDrawing(kind, …)` API ([README § Drawings API](README.md)) is
name-compatible with TV scripts.

- `[x]` = shipped in `drawToolRegistry.ts` + `drawings.ts`; `[ ]` = missing.
- **API name** = the `SupportedLineTools` literal (97 names total). `—` = no
  API name: our extra row (Crosshair) or TV list-only tools (Sector, Image).
- **Pack** = F4 build order (machinery → 1 fib → 2 pitchfork → 3 gann →
  4 patterns → 5 position → 6 brushes; "top-up" ships with the machinery).
- **Pri**: P1 = most used, P2 = standard, P3 = niche. **Anchors** = required
  placement points (N = freehand/variable). TV publishes no per-tool counts —
  `createMultipointShape` only errors at runtime (*"Wrong points count for
  <name>. Required <n>"*) — so this column, derived from each tool's
  geometry, is the definitive table **and the F4 build-cost estimator**:
  1–2-anchor tools are mechanical registry+case additions, 3+-anchor and
  labelled patterns ride the N-anchor machinery, N-anchor tools also need
  point thinning.

We enumerate **100 rows (24 shipped)**: the 97 API shape names + 3 rows with
no API name. TV's marketing "110+" additionally counts its icon / sticker /
emoji sets individually — collapsed here into single rows with a glyph param.

## Cursors & actions — 4 / 7

TV's toolbar top (cursor modes) and bottom ("Actions") entries that are
themselves tools.

| ✔ | Tool | API name | Anchors | Pack | Pri | Notes |
|---|---|---|---|---|---|---|
| [x] | Cursor | `cursor` | 0 | — | — | `cursor` |
| [x] | Crosshair | — | 0 | — | — | `crosshair` (TV's default cross has no shape name) |
| [x] | Dot | `dot` | 0 | — | — | `dot` (magnet crosshair) |
| [ ] | Arrow cursor | `arrow_cursor` | 0 | top-up | P3 | arrow-style pointer mode |
| [ ] | Eraser | `eraser` | 0 | top-up | P2 | click a drawing to delete it |
| [x] | Measure | `measure` | 2 | — | — | `measure` (Shift-drag ruler) |
| [ ] | Zoom in | `zoom` | 2 | top-up | P2 | drag a region → zoom the visible range |

Remaining rail **controls** (not tools): weak/strong magnet ·
stay-in-drawing-mode · lock-all · hide-all · remove-all. We ship all five as
`TOOL_CONTROLS` ✅ but with a single magnet strength — the weak/strong split is
planned in [README § Drawings API](README.md). Per-object lock/hide is the
Object Tree's job ([object-tree.md](object-tree.md)).

## Trend tools — 9 / 15

| ✔ | Tool | API name | Anchors | Pack | Pri | Notes |
|---|---|---|---|---|---|---|
| [x] | Trend line | `trend_line` | 2 | — | — | `trend` |
| [x] | Arrow | `arrow` | 2 | — | — | `arrow` |
| [x] | Ray | `ray` | 2 | — | — | `ray` |
| [ ] | Info line | `info_line` | 2 | top-up | P2 | trend line + measure-style stats label |
| [x] | Extended line | `extended` | 2 | — | — | `extended` |
| [ ] | Trend angle | `trend_angle` | 2 | top-up | P2 | shows angle in degrees; angle snapping |
| [x] | Horizontal line | `horizontal_line` | 1 | — | — | `hline` (+ price tag) |
| [x] | Horizontal ray | `horizontal_ray` | 1 | — | — | `hray` |
| [x] | Vertical line | `vertical_line` | 1 | — | — | `vline` |
| [ ] | Cross line | `cross_line` | 1 | top-up | P2 | hline + vline through one point |
| [x] | Parallel channel | `parallel_channel` | 3 | — | — | `parallel` |
| [ ] | Regression trend | `regression_trend` | 2 | top-up | P2 | computed base/±σ lines from bars |
| [x] | Flat top/bottom | `flat_bottom` | 3 | — | — | `flat` |
| [ ] | Disjoint channel | `disjoint_angle` | 3 | top-up | P3 | independent slopes, filled |
| [ ] | Anchored VWAP | `anchored_vwap` | 1 | 5 | P2 | computed series — shares indicator engine ([04-indicators](../04-indicators/README.md)) |

## Gann and Fibonacci — 1 / 19 (packs 1–3)

| ✔ | Tool | API name | Anchors | Pack | Pri | Notes |
|---|---|---|---|---|---|---|
| [x] | Fib retracement | `fib_retracement` | 2 | — | — | `fib`; needs per-level toggles in settings dialog |
| [ ] | Trend-based fib extension | `fib_trend_ext` | 3 | 1 | P1 | levels projected from the third anchor |
| [ ] | Fib channel | `fib_channel` | 3 | 1 | P1 | levels parallel to a baseline |
| [ ] | Fib time zone | `fib_timezone` | 2 | 1 | P2 | vertical lines at fib bar counts |
| [ ] | Trend-based fib time | `fib_trend_time` | 3 | 1 | P3 | time zones from a 3-anchor trend |
| [ ] | Fib speed resistance fan | `fib_speed_resist_fan` | 2 | 1 | P2 | price/time grid fan |
| [ ] | Fib speed resistance arcs | `fib_speed_resist_arcs` | 2 | 1 | P3 | arc variant |
| [ ] | Fib circles | `fib_circles` | 2 | 1 | P3 | full circles at level radii |
| [ ] | Fib spiral | `fib_spiral` | 2 | 1 | P3 | golden spiral |
| [ ] | Fib wedge | `fib_wedge` | 3 | 1 | P3 | arcs inside an angle |
| [ ] | Pitchfork (Andrews) | `pitchfork` | 3 | 2 | P1 | median line + parallels; labelled P0/P1/P2 |
| [ ] | Schiff pitchfork | `schiff_pitchfork` | 3 | 2 | P2 | shifted median origin |
| [ ] | Modified Schiff pitchfork | `schiff_pitchfork_modified` | 3 | 2 | P2 | midpoint origin |
| [ ] | Inside pitchfork | `inside_pitchfork` | 3 | 2 | P3 | inside variant |
| [ ] | Pitchfan | `pitchfan` | 3 | 2 | P3 | fan rays from the pitchfork origin |
| [ ] | Gann box | `gannbox` | 2 | 3 | P2 | price/time ratio grid |
| [ ] | Gann square | `gannbox_square` | 2 | 3 | P3 | square + fan lines |
| [ ] | Gann square fixed | `gannbox_fixed` | 2 | 3 | P3 | fixed-scale variant |
| [ ] | Gann fan | `gannbox_fan` | 2 | 3 | P2 | 1×1…1×8 angle rays; needs px-scale ratio lock |

(The earlier draft listed a standalone "Fib fan" — TV has no such shape; its
fan tool is `fib_speed_resist_fan`. Row removed.)

Every tool here carries a **levels array** in its style ([README § Properties
& overrides](README.md)): fib retracement `level1..level15.{coeff, color,
visible}` (classic 0…4.236 series visible, spare slots hidden), while the
speed-resist fan/arcs and gann boxes split into `hlevel1–7` / `vlevel1–7`
price/time axes. One `levels(n)` schema block covers the whole family.

## Geometric shapes — 3 / 12 (pack 6)

| ✔ | Tool | API name | Anchors | Pack | Pri | Notes |
|---|---|---|---|---|---|---|
| [ ] | Brush | `brush` | N | 6 | P1 | freehand polyline, point thinning |
| [ ] | Highlighter | `highlighter` | N | 6 | P2 | wide translucent brush |
| [x] | Rectangle | `rectangle` | 2 | — | — | `rect` |
| [ ] | Rotated rectangle | `rotated_rectangle` | 3 | 6 | P3 | edge + width |
| [x] | Circle | `circle` | 2 | — | — | `circle` |
| [x] | Ellipse | `ellipse` | 2 | — | — | `ellipse` |
| [ ] | Triangle | `triangle` | 3 | 6 | P2 | filled 3-anchor shape |
| [ ] | Arc | `arc` | 3 | 6 | P2 | chord + bulge |
| [ ] | Curve | `curve` | 3 | 6 | P2 | quadratic bezier |
| [ ] | Double curve | `double_curve` | 4 | 6 | P3 | cubic bezier |
| [ ] | Polyline | `polyline` | N | 6 | P2 | click-per-vertex, double-click to finish |
| [ ] | Path | `path` | N | 6 | P3 | polyline with arrow end |

## Chart patterns — 0 / 14 (pack 4)

| ✔ | Tool | API name | Anchors | Pack | Pri | Notes |
|---|---|---|---|---|---|---|
| [ ] | XABCD pattern | `xabcd_pattern` | 5 | 4 | P1 | labelled X A B C D + ratio labels |
| [ ] | Cypher pattern | `cypher_pattern` | 5 | 4 | P3 | XABCD variant with fixed ratios |
| [ ] | ABCD pattern | `abcd_pattern` | 4 | 4 | P2 | labelled A B C D |
| [ ] | Triangle pattern | `triangle_pattern` | 4 | 4 | P2 | filled converging pattern |
| [ ] | Three drives pattern | `3divers_pattern` | 7 | 4 | P3 | labelled drives/retracements |
| [ ] | Head and shoulders | `head_and_shoulders` | 7 | 4 | P2 | labelled L-S / H / R-S + neckline |
| [ ] | Elliott impulse wave (12345) | `elliott_impulse_wave` | 6 | 4 | P2 | numbered pivot labels, degree setting |
| [ ] | Elliott correction wave (ABC) | `elliott_correction` | 4 | 4 | P2 | lettered pivots |
| [ ] | Elliott triangle wave (ABCDE) | `elliott_triangle_wave` | 6 | 4 | P3 | |
| [ ] | Elliott double combo (WXY) | `elliott_double_combo` | 4 | 4 | P3 | |
| [ ] | Elliott triple combo (WXYXZ) | `elliott_triple_combo` | 6 | 4 | P3 | |
| [ ] | Cyclic lines | `cyclic_lines` | 2 | 4 | P2 | repeated verticals at the anchor spacing |
| [ ] | Time cycles | `time_cycles` | 2 | 4 | P3 | repeated arcs on the time axis |
| [ ] | Sine line | `sine_line` | 2 | 4 | P3 | sine wave through two anchors |

## Prediction and measurement — 1 / 11 (pack 5)

| ✔ | Tool | API name | Anchors | Pack | Pri | Notes |
|---|---|---|---|---|---|---|
| [ ] | Long position | `long_position` | 1+handles | 5 | P1 | entry/stop/target boxes, R:R + qty/P&L readout |
| [ ] | Short position | `short_position` | 1+handles | 5 | P1 | mirror of long |
| [ ] | Forecast | `forecast` | 2 | 5 | P3 | projected path with outcome marker |
| [ ] | Date range | `date_range` | 2 | 5 | P1 | Δbars + Δtime label |
| [x] | Price range | `price_range` | 2 | — | — | `pricerange` (Δprice + %) |
| [ ] | Date and price range | `date_and_price_range` | 2 | 5 | P2 | both axes |
| [ ] | Bars pattern | `bars_pattern` | 2 | 5 | P3 | copies a bar range as a movable stamp |
| [ ] | Ghost feed | `ghost_feed` | N | 5 | P3 | sketch projected bars segment by segment |
| [ ] | Projection | `projection` | 3 | 5 | P3 | parallelogram price projection |
| [ ] | Sector | — | 3 | 5 | P3 | pie-slice sector; on TV's Drawings List but not (yet) in `SupportedLineTools` |
| [ ] | Fixed range volume profile | `fixed_range_volume_profile` | 2 | 5 | P2 | needs volume histogram compute (04-indicators) |

Anchored volume profile is a tradingview.com platform tool, not in the
Charting Library list — dropped from the parity inventory (we can still ship
it later as an anchored variant of the fixed-range profile).

## Annotation — 6 / 17 (pack 6)

| ✔ | Tool | API name | Anchors | Pack | Pri | Notes |
|---|---|---|---|---|---|---|
| [x] | Text | `text` | 1 | — | — | `text` |
| [ ] | Anchored text | `anchored_text` | 1 | 6 | P3 | pinned to viewport %, not data space (`createAnchoredShape`) |
| [ ] | Note | `note` | 1 | 6 | P2 | collapsible note pin |
| [ ] | Anchored note | `anchored_note` | 1 | 6 | P3 | viewport-pinned note |
| [ ] | Text note | `text_note` | 1 | 6 | P3 | legacy API-only text variant |
| [ ] | Signpost | `signpost` | 1 | 6 | P2 | milestone flag with title/description |
| [x] | Callout | `callout` | 1 | — | — | `callout` |
| [ ] | Comment | `comment` | 1 | 6 | P3 | speech-bubble box |
| [ ] | Balloon | `balloon` | 1 | 6 | P3 | legacy API-only bubble |
| [x] | Price label | `price_label` | 1 | — | — | `pricelabel` |
| [ ] | Price note | `price_note` | 2 | 6 | P3 | price label + pointer line |
| [ ] | Arrow marker | `arrow_marker` | 2 | 6 | P2 | thick label-bearing arrow |
| [x] | Arrow mark up | `arrow_up` | 1 | — | — | `arrowup` |
| [x] | Arrow mark down | `arrow_down` | 1 | — | — | `arrowdown` |
| [ ] | Arrow mark left | `arrow_left` | 1 | 6 | P3 | |
| [ ] | Arrow mark right | `arrow_right` | 1 | 6 | P3 | |
| [x] | Flag mark | `flag` | 1 | — | — | `flag` |

## Icons, stickers & misc — 0 / 5 (pack 6)

| ✔ | Tool | API name | Anchors | Pack | Pri | Notes |
|---|---|---|---|---|---|---|
| [ ] | Icon | `icon` | 1 | 6 | P3 | glyph picker; TV passes a hex `icon` code — one registry entry, glyph param |
| [ ] | Emoji | `emoji` | 1 | 6 | P3 | picker; one registry entry, glyph param |
| [ ] | Sticker | `sticker` | 1 | 6 | P3 | as emoji, larger art set |
| [ ] | Image | — | 1 | 6 | P3 | user image stamp (TV featureset `image_drawingtool`); data-URI in layout doc |
| [ ] | Table | `table` | 2 | 6 | P3 | movable text table on the chart |

## Totals

| Family (TV Drawings List) | Shipped | Total |
|---|---|---|
| Cursors & actions | 4 | 7 |
| Trend tools | 9 | 15 |
| Gann and Fibonacci | 1 | 19 |
| Geometric shapes | 3 | 12 |
| Chart patterns | 0 | 14 |
| Prediction and measurement | 1 | 11 |
| Annotation | 6 | 17 |
| Icons, stickers & misc | 0 | 5 |
| **Total** | **24** | **100** |

Cross-check: 97 rows carry a `SupportedLineTools` API name (the type's full
union, verified against the API reference) + 3 name-less rows (Crosshair ours,
Sector and Image TV-list-only) = 100.

## Plan

1. Land the F4 machinery ([README](README.md)) — labelled N-anchor placement,
   settings dialogs, snapping, templates — before any pack.
2. Ship the trend/cursors **top-up** with the machinery as its proving batch.
3. Ship packs 1–6 in order; within a pack, P1 → P2 → P3. Every tool is one
   `DrawToolDef` + one render case + one hit-test case; anything needing more
   is a machinery gap to fix first.
4. Computed tools (regression trend, anchored VWAP, fixed-range volume
   profile) reuse the indicator engine's series math — no duplicate
   calculators.
5. **Adopt the TV API names as registry ids** (aliasing the current short ids:
   `trend` → `trend_line`, `hline` → `horizontal_line`, …) so saved layouts,
   the object tree, and the [Drawings API](README.md) all speak the official
   vocabulary; keep the old ids as load-time aliases in 07-storage migration.

**Done when:** every table row is `[x]`, each tool is reachable from rail
flyout, palette, and context menu, registered under its official API name,
editable like the original 21, and listed in the Object Tree.
