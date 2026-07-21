# Drawing tool catalogue — the full inventory

> Mirrors TV docs: **UI Elements → Drawings** (the drawing toolbar's tool list).

![Coverage by family](catalogue.svg)

The complete tool inventory, family by family, toward TradingView's 110+ list.
`[x]` = shipped in `drawToolRegistry.ts` + `drawings.ts`; `[ ]` = missing.
**Pack** is the F4 build order (machinery → 1 fib → 2 pitchfork → 3 gann →
4 patterns → 5 position → 6 brushes; "top-up" ships with the machinery).
**Pri**: P1 = most used, P2 = standard, P3 = niche. **Anchors** informs the
N-anchor machinery (N = freehand/variable).

We enumerate 96 rail entries below (24 shipped). TV's "110+" additionally
counts its icon/sticker/emoji sets individually — collapsed here into the
single Emoji/Sticker and Image rows.

## Cursors & rail modes

| ✔ | Tool | Anchors | Pack | Pri | Notes |
|---|---|---|---|---|---|
| [x] | Cursor | 0 | — | — | `cursor` |
| [x] | Crosshair | 0 | — | — | `crosshair` |
| [x] | Dot | 0 | — | — | `dot` (magnet crosshair) |
| [ ] | Eraser | 0 | top-up | P2 | click a drawing to delete it |

Rail controls (magnet · keep-drawing · lock-all · hide-all · remove-all) ✅
`TOOL_CONTROLS`. Per-object lock/hide is the Object Tree's job
([object-tree.md](object-tree.md)).

## Lines & channels — 8 / 13

| ✔ | Tool | Anchors | Pack | Pri | Notes |
|---|---|---|---|---|---|
| [x] | Trend line | 2 | — | — | `trend` |
| [x] | Ray | 2 | — | — | `ray` |
| [ ] | Info line | 2 | top-up | P2 | trend line + measure-style stats label |
| [x] | Extended line | 2 | — | — | `extended` |
| [ ] | Trend angle | 2 | top-up | P2 | shows angle in degrees; angle snapping |
| [x] | Horizontal line | 1 | — | — | `hline` (+ price tag) |
| [x] | Horizontal ray | 1 | — | — | `hray` |
| [x] | Vertical line | 1 | — | — | `vline` |
| [ ] | Cross line | 1 | top-up | P2 | hline + vline through one point |
| [x] | Parallel channel | 3 | — | — | `parallel` |
| [x] | Flat top/bottom channel | 3 | — | — | `flat` |
| [ ] | Disjoint channel | 3 | top-up | P3 | independent slopes, filled |
| [ ] | Regression trend | 2 | top-up | P2 | computed base/±σ lines from bars |

## Fibonacci — 1 / 12 (pack 1)

| ✔ | Tool | Anchors | Pack | Pri | Notes |
|---|---|---|---|---|---|
| [x] | Fib retracement | 2 | — | — | `fib`; needs per-level toggles in settings dialog |
| [ ] | Trend-based fib extension | 3 | 1 | P1 | levels projected from the third anchor |
| [ ] | Fib channel | 3 | 1 | P1 | levels parallel to a baseline |
| [ ] | Fib fan | 2 | 1 | P2 | rays through level intercepts |
| [ ] | Fib arcs | 2 | 1 | P2 | concentric arcs at level radii |
| [ ] | Fib time zones | 2 | 1 | P2 | vertical lines at fib bar counts |
| [ ] | Trend-based fib time | 3 | 1 | P3 | time zones from a 3-anchor trend |
| [ ] | Fib wedge | 3 | 1 | P3 | arcs inside an angle |
| [ ] | Fib circles | 2 | 1 | P3 | full circles at level radii |
| [ ] | Fib spiral | 2 | 1 | P3 | golden spiral |
| [ ] | Fib speed resistance fan | 2 | 1 | P2 | price/time grid fan |
| [ ] | Fib speed resistance arcs | 2 | 1 | P3 | arc variant |

## Pitchforks — 0 / 5 (pack 2)

| ✔ | Tool | Anchors | Pack | Pri | Notes |
|---|---|---|---|---|---|
| [ ] | Pitchfork (Andrews) | 3 | 2 | P1 | median line + parallels; labelled P0/P1/P2 |
| [ ] | Schiff pitchfork | 3 | 2 | P2 | shifted median origin |
| [ ] | Modified Schiff pitchfork | 3 | 2 | P2 | midpoint origin |
| [ ] | Inside pitchfork | 3 | 2 | P3 | inside variant |
| [ ] | Pitchfan | 3 | 2 | P3 | fan rays from the pitchfork origin |

## Gann — 0 / 4 (pack 3)

| ✔ | Tool | Anchors | Pack | Pri | Notes |
|---|---|---|---|---|---|
| [ ] | Gann box | 2 | 3 | P2 | price/time ratio grid |
| [ ] | Gann square | 2 | 3 | P3 | square + fan lines |
| [ ] | Gann square fixed | 2 | 3 | P3 | fixed-scale variant |
| [ ] | Gann fan | 2 | 3 | P2 | 1×1…1×8 angle rays; needs px-scale ratio lock |

## Patterns & Elliott — 0 / 14 (pack 4)

| ✔ | Tool | Anchors | Pack | Pri | Notes |
|---|---|---|---|---|---|
| [ ] | XABCD pattern | 5 | 4 | P1 | labelled X A B C D + ratio labels |
| [ ] | Cypher pattern | 5 | 4 | P3 | XABCD variant with fixed ratios |
| [ ] | ABCD pattern | 4 | 4 | P2 | labelled A B C D |
| [ ] | Triangle pattern | 4 | 4 | P2 | filled converging pattern |
| [ ] | Three drives pattern | 7 | 4 | P3 | labelled drives/retracements |
| [ ] | Head and shoulders | 7 | 4 | P2 | labelled L-S / H / R-S + neckline |
| [ ] | Elliott impulse wave (12345) | 6 | 4 | P2 | numbered pivot labels, degree setting |
| [ ] | Elliott correction wave (ABC) | 4 | 4 | P2 | lettered pivots |
| [ ] | Elliott triangle wave (ABCDE) | 6 | 4 | P3 | |
| [ ] | Elliott double combo (WXY) | 4 | 4 | P3 | |
| [ ] | Elliott triple combo (WXYXZ) | 6 | 4 | P3 | |
| [ ] | Cyclic lines | 2 | 4 | P2 | repeated verticals at the anchor spacing |
| [ ] | Time cycles | 2 | 4 | P3 | repeated arcs on the time axis |
| [ ] | Sine line | 2 | 4 | P3 | sine wave through two anchors |

## Position, projection & measurement — 2 / 13 (pack 5)

| ✔ | Tool | Anchors | Pack | Pri | Notes |
|---|---|---|---|---|---|
| [ ] | Long position | 1+handles | 5 | P1 | entry/stop/target boxes, R:R + qty/P&L readout |
| [ ] | Short position | 1+handles | 5 | P1 | mirror of long |
| [ ] | Forecast | 2 | 5 | P3 | projected path with outcome marker |
| [ ] | Bars pattern | 2 | 5 | P3 | copies a bar range as a movable stamp |
| [ ] | Ghost feed | N | 5 | P3 | sketch projected bars segment by segment |
| [ ] | Projection | 3 | 5 | P3 | parallelogram price projection |
| [x] | Price range | 2 | — | — | `pricerange` (Δprice + %) |
| [ ] | Date range | 2 | 5 | P1 | Δbars + Δtime label |
| [ ] | Date and price range | 2 | 5 | P2 | both axes |
| [x] | Measure | 2 | — | — | `measure` (Shift-drag ruler) |
| [ ] | Anchored VWAP | 1 | 5 | P2 | computed series — shares indicator engine ([04-indicators](../04-indicators/README.md)) |
| [ ] | Fixed range volume profile | 2 | 5 | P2 | needs volume histogram compute (04-indicators) |
| [ ] | Anchored volume profile | 1 | 5 | P3 | as above |

## Shapes & brushes — 3 / 12 (pack 6)

| ✔ | Tool | Anchors | Pack | Pri | Notes |
|---|---|---|---|---|---|
| [ ] | Brush | N | 6 | P1 | freehand polyline, point thinning |
| [ ] | Highlighter | N | 6 | P2 | wide translucent brush |
| [x] | Rectangle | 2 | — | — | `rect` |
| [ ] | Rotated rectangle | 3 | 6 | P3 | edge + width |
| [x] | Ellipse | 2 | — | — | `ellipse` |
| [x] | Circle | 2 | — | — | `circle` |
| [ ] | Triangle | 3 | 6 | P2 | filled 3-anchor shape |
| [ ] | Arc | 3 | 6 | P2 | chord + bulge |
| [ ] | Curve | 3 | 6 | P2 | quadratic bezier |
| [ ] | Double curve | 4 | 6 | P3 | cubic bezier |
| [ ] | Polyline | N | 6 | P2 | click-per-vertex, double-click to finish |
| [ ] | Path | N | 6 | P3 | polyline with arrow end |

## Arrows — 3 / 6

| ✔ | Tool | Anchors | Pack | Pri | Notes |
|---|---|---|---|---|---|
| [x] | Arrow | 2 | — | — | `arrow` |
| [ ] | Arrow marker | 2 | 6 | P2 | thick label-bearing arrow |
| [x] | Arrow mark up | 1 | — | — | `arrowup` |
| [x] | Arrow mark down | 1 | — | — | `arrowdown` |
| [ ] | Arrow mark left | 1 | 6 | P3 | |
| [ ] | Arrow mark right | 1 | 6 | P3 | |

## Annotation & notes — 4 / 12

| ✔ | Tool | Anchors | Pack | Pri | Notes |
|---|---|---|---|---|---|
| [x] | Text | 1 | — | — | `text` |
| [ ] | Anchored text | 1 | 6 | P3 | pinned to viewport %, not data space |
| [ ] | Note | 1 | 6 | P2 | collapsible note pin |
| [ ] | Anchored note | 1 | 6 | P3 | viewport-pinned note |
| [x] | Callout | 1 | — | — | `callout` |
| [ ] | Comment | 1 | 6 | P3 | speech-bubble box |
| [x] | Price label | 1 | — | — | `pricelabel` |
| [ ] | Price note | 2 | 6 | P3 | price label + pointer line |
| [ ] | Signpost | 1 | 6 | P2 | milestone flag with title/description |
| [x] | Flag | 1 | — | — | `flag` |
| [ ] | Emoji / sticker | 1 | 6 | P3 | picker; one registry entry, glyph param |
| [ ] | Image | 1 | 6 | P3 | user image stamp (data-URI in layout doc) |

## Totals

| Family | Shipped | Total |
|---|---|---|
| Cursors & modes | 3 | 4 |
| Lines & channels | 8 | 13 |
| Fibonacci | 1 | 12 |
| Pitchforks | 0 | 5 |
| Gann | 0 | 4 |
| Patterns & Elliott | 0 | 14 |
| Position & measurement | 2 | 13 |
| Shapes & brushes | 3 | 12 |
| Arrows | 3 | 6 |
| Annotation & notes | 4 | 12 |
| **Total** | **24** | **96** |

## Plan

1. Land the F4 machinery ([README](README.md)) — labelled N-anchor placement,
   settings dialogs, snapping, templates — before any pack.
2. Ship the lines/cursors **top-up** with the machinery as its proving batch.
3. Ship packs 1–6 in order; within a pack, P1 → P2 → P3. Every tool is one
   `DrawToolDef` + one render case + one hit-test case; anything needing more
   is a machinery gap to fix first.
4. Computed tools (regression trend, anchored VWAP, volume profiles) reuse the
   indicator engine's series math — no duplicate calculators.

**Done when:** every table row is `[x]`, each tool reachable from rail flyout,
palette, and context menu, editable like the original 21, and listed in the
Object Tree.
