# Custom studies — the PineJS contract vs our IndicatorDef

> Mirrors TV docs: **Custom Studies** (`custom_indicators_getter`, Metainfo,
> Plots, Inputs, Constructor) and **Customization → Indicator Overrides**.

TV integrators inject studies via `custom_indicators_getter(PineJS) →
Promise<CustomIndicator[]>`; each is `{name, metainfo, constructor}` and is
indistinguishable from built-ins. Our analogue is `IndicatorDef` client-side
plus two server legs: DataFusion window functions and the Rhai host.

![Compute paths to the chart](custom-studies.svg)

## The TV contract, precisely

**`metainfo`** (StudyMetaInfo, `_metainfoVersion: 53`) declares everything the
dialog and renderer need: `id` (`"<name>@tv-basicstudies-1"`), `description`
(Indicators dialog + object tree) and `shortDescription` (legend + price
scale), `is_price_study` (overlay vs own pane), `is_hidden_study`,
`linkedToSeries`, `format` (`{type: 'price'|'volume'|'percent', precision}`),
`inputs`, `plots` + `styles` (+ `ohlcPlots`), `bands` (horizontal levels),
`filledAreas` (fill between two plots or two bands), `palettes` (color sets
for colorer plots), `defaults` (default styles/inputs/palettes), and
`symbolSource`. **`constructor`** has optional `init(context, inputCallback)`
(fresh-calculation setup; where extra symbols are requested) and required
`main(context, inputCallback)` — called per bar, returns one value per plot
(number, array, or `{value, offset}` for displaced plots). `context` provides
`new_var()` / `new_unlimited_var()` (per-series state), `new_sym(symbol,
period)` + `select_sym()` / `new_ctx()` (**studies on studies / other
symbols**), and the current symbol/interval; `inputCallback(i)` returns input
values by metainfo order. Host-side, `studies_overrides` +
`applyStudiesOverrides()` restyle any study by path (full grammar below), and
**study templates** (`study_templates` featureset + charts storage) save named
indicator sets.

## Overrides grammar & defaults precedence

Override keys are `<study name>.<path>.<property>[.<index>]`, **all
lowercase**, using the *display* names from the dialog (not internal
`plot_0` ids — map them via `getStudyStyles(name)` / `getStudyInputs(name)`):

- **Plot style**: `<study>.<plot>.{color[.i] | linewidth | plottype |
  visible | transparency}` — `"bollinger bands.median.color": "#33FF88"`,
  `"volume.volume.color.0": "#00FFFF"` (indexed = per-palette-slot color;
  unindexed ≡ index 0). Colors are `#RRGGBB` only; transparency `0..100`.
  `plottype` values: `line`, `histogram`, `cross`, `area`, `columns`,
  `circles`, `line_with_breaks`, `area_with_breaks`, `step_line`,
  `step_line_with_breaks`.
- **Inputs**: `<study>.<input name>` — `"bollinger bands.length": 30`.
- **Study-level**: `<study>.precision` — `"average true range.precision": 8`.
- **Disambiguation**: when an input and a plot share a name, suffix the
  segment with `:plot` / `:input` / `:band` / `:area` — MA Cross:
  `"short:input": 12` vs `"short:plot.linewidth": 3`.
- **Instance scope**: keys passed to `createStudy(..., overrides)` or
  `IStudyApi.applyOverrides()` **drop the study-name prefix**
  (`"plot.color"`); `studies_overrides` / `applyStudiesOverrides()` keep it
  and affect every (subsequent) instance. Compare/Overlay obey the same
  grammar (`"compare.plot.color"`, `"overlay.style": 1`).

**Precedence** (later wins): metainfo `defaults` < constructor
`studies_overrides` < user-saved chart settings (storage) < runtime
`applyStudiesOverrides()` < per-instance `createStudy`/`applyOverrides`.

**Our analogue** keeps the same three real layers: `IndicatorDef` declared
defaults < an app-level `indicatorOverrides` settings map keyed
`<defId>.<seriesKey>.<prop>` (theming studies without touching defs) <
per-instance `IndicatorConfig.styles`. Same lookup order, no string-grammar
parser needed — keys are structured, not dotted strings.

## Plot types → our renderer

Our `NamedSeries` is `{key, color, points, style?: 'histogram'}` — TV's model
is per-plot `type` + `plottype` style + palettes. Gap table (tags = milestone):

| TV plot type | Renders | Ours |
|---|---|---|
| `line` · plottype 0 line, 7/8 with-breaks | plain/gapped lines | ✅ |
| `line` · plottype 1 histogram | zero-based bars (MACD hist) | ✅ `style:'histogram'` |
| `line` · plottype 4 area, 5 columns, 9 step | filled/stepped variants | ⛔ F3 (`style: 'area'|'columns'|'step'`) |
| `line` · plottype 3 cross, 6 circles | point markers per bar | ⛔ F3 |
| `bands` + `filledAreas` | h-levels; fill between plots | ⛔ F3 (pivots; Ichimoku/Envelopes cloud) |
| `{value, offset}` displaced plots | plot shifted N bars | ⛔ F3 (Ichimoku senkou/chikou) |
| — (no TV analogue) | per-price histogram | ⛔ F3 `render:'histogram-y'` (Volume Profile) |
| `arrows`, `chars`, `shapes` | up/down arrows; glyphs above/below bar | ⛔ F4 (marker layer shared with drawings; Fractals, MA Cross) |
| `colorer` (palette per bar) | multi-color single plot | ⛔ F4 (per-point color in NamedSeries) |
| `bar_colorer` / `bg_colorer` / `up_colorer` / `down_colorer` | tint candles / background / up-down halves | ⛔ F4 |
| `ohlc_open/high/low/close` + `ohlc_colorer`, `border_colorer`, `wick_colorer`, `text_colorer`, `data`, `dataoffset` | study-drawn candles, invisible data plots | deferred (no catalogue row needs them) |

(That is the full 19-member `StudyPlotType` enum: `line`, `arrows`, `chars`,
`shapes`, the eight colorers, four `ohlc_*` value plots, `data`, `dataoffset`.)

Inputs: the full `StudyInputType` set is `integer`/`float`/`price` (min/max),
`bool`, `text` (options — e.g. SMA/EMA/WMA), `source`
(open/high/low/close/hl2/hlc3/ohlc4), `color`, plus `symbol`, `resolution`,
`session`, `time`, `bar_time`; our `IndicatorParamSpec` is numeric only —
**F3 widens it** to bool/text-options/source (+`color` alongside the Style
tab); symbol/resolution wait for multi-symbol studies (below);
session/time/bar_time deferred (no catalogue row needs them).

## Our state

| Piece | Status | Where |
|---|---|---|
| Client compute path (`IndicatorDef.compute`) | ✅ | `lib/indicatorRegistry.ts` — 25 built-ins, display-only |
| Renderer plot kinds | 🟡 | line + histogram only (`Chart.tsx`); gap table above |
| Param specs beyond numeric | ⛔ | `IndicatorParamSpec` is min/max numbers |
| Engine studies endpoint `GET /indicators/{kind}` | 🟡 | sma/ema via DataFusion udwf (`src/data/udwf.rs`) — **chart never calls it** |
| Client ↔ engine parity | ⛔ | same math implemented twice, never cross-checked |
| `source: 'server'` on `IndicatorDef` | ⛔ | defs are compute-only today |
| Rhai script host (our PineJS) | 🟡 | server-side host + console exist; no indicator surface |
| Studies on studies / other symbols (`new_sym`) | ⛔️ext | needs second-series feed ([02-datafeed](../02-datafeed/README.md)) |

The parity gap is the risk: bots trade on the **engine's** values while the
chart displays the **client's** — a divergence is invisible today.

## Plan

### (a) Renderer parity — F3 (series kinds) / F4 (markers & colorers)

1. **F3 series kinds** — extend `NamedSeries.style` with
   `'area' | 'columns' | 'step' | 'cross' | 'circles'`, add `offset?: number`,
   a `levels` series kind (pivots), a `fill` pairing (two keys → shaded band),
   and `render: 'histogram-y'`. Exactly the set batch 1 of the
   [catalogue](builtins-catalogue.md) needs.
2. **F4 markers & colorers** — per-point `color` (palette analogue: an
   `IndicatorDef` may declare named palettes `{colors, valToIndex}` so the
   Style tab exposes each slot, matching TV's `palettes` +
   `defaults.palettes`), arrow/char/shape markers on the drawings marker
   layer, bar/background colorers. Unlocks Fractals, the Cross defs, Chop
   Zone.
3. **Overrides layer** — the app-level `indicatorOverrides` map from the
   grammar section above, applied between def defaults and per-instance
   styles; ships with the Style tab so both write the same shape.

### (b) Server engine studies — milestone B6

4. **Expand `GET /indicators/{kind}`** beyond sma/ema: RSI, MACD, BBands, ATR,
   VWAP, Stoch as udwf; params via query string, response = the wire shape of
   `NamedSeries[]` aligned to bar timestamps.
5. **`source: 'client' | 'server'` on `IndicatorDef`** — for `'server'` the
   generic renderer fetches instead of calling `compute`; same panes, styles,
   data window, object tree. One field, no new components.
6. **Parity check** — dev-mode toggle overlays both sources and reports max
   deviation; reference-value tests share fixtures between `udwf.rs` and
   `lib/indicators.ts`.

### (c) Rhai custom studies — after B6

7. **Metadata contract** — script exports `indicator_meta()` (id, label,
   category `"Custom"`, pane, params, series keys + styles): our `metainfo`.
   The compute fn maps bars → series: our `main()`. Mirror TV's field names
   where sensible so PineJS studies port mechanically.
8. **Listing + evaluation routes** — `GET /indicators/custom` enumerates
   scripts; evaluation runs through the sandboxed, time-limited host behind
   the same `/indicators/{kind}` shape.
9. **Menu integration** — each script becomes a generated `IndicatorDef` with
   `source: 'server'` under **Custom** in dialog/palette/data window/object
   tree. Editing stays in the Rhai console; a study editor is deferred.
10. **Studies on studies + other symbols** (`new_sym`/`select_sym` analogue) —
   deferred until the multi-symbol feed; then a def may declare another def or
   symbol as its input series.

**Done when:** every F3 series kind renders (batch 1 of the catalogue ships on
them); the overrides layer resolves def defaults → app overrides →
per-instance styles in that order and the Style tab writes the same shape; the
six engine studies serve real series and any def flips to `source: 'server'`
matching its client computation (parity toggle proves it); and a Rhai script
with `indicator_meta()` appears in the dialog and renders with no client code
changes.
