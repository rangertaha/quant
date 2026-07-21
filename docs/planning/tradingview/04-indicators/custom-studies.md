# Custom studies — server engine + Rhai vs PineJS

> Mirrors TV docs: **Custom Indicators** (PineJS, `custom_indicators_getter`).

TradingView lets integrators inject user-authored studies: a PineJS module with
`metainfo` (name, plots, inputs, pane) and a `constructor` (per-bar `main()`),
returned from `custom_indicators_getter`, indistinguishable from built-ins in
the dialog. Our analogue has two legs: the **server engine's** DataFusion
window functions, and the **Rhai script host** for user-authored code.

![Compute paths to the chart](custom-studies.svg)

## TV feature surface

| TV concept | What it does |
|---|---|
| `custom_indicators_getter` | Registers custom studies alongside built-ins |
| PineJS `metainfo` | Declares plots, styles, inputs, overlay-vs-pane |
| PineJS `constructor.main()` | Per-bar compute over the symbol's series |
| Study overrides | Host-side default styling for custom studies |

## Our state

| Piece | Status | Where |
|---|---|---|
| Client compute path (`IndicatorDef.compute`) | ✅ | `lib/indicatorRegistry.ts` — 25 built-ins, display-only |
| Engine studies endpoint `GET /indicators/{kind}` | 🟡 | sma/ema via DataFusion udwf (`src/data/udwf.rs`) — **chart never calls it** |
| Client ↔ engine parity | ⛔ | same math implemented twice, never cross-checked at runtime |
| `source: 'server'` in `IndicatorDef` | ⛔ | defs are compute-only today |
| Rhai script host | 🟡 | server-side host + console exist; no indicator surface |
| Rhai studies in the indicators menu | ⛔ | no metadata contract, no listing route |

The parity gap is the risk: bots trade on the **engine's** values while the
chart displays the **client's** — a divergence is invisible today.

## Plan

### (a) Server engine studies — milestone B6

1. **Expand `GET /indicators/{kind}`** beyond sma/ema: **RSI, MACD, BBands,
   ATR, VWAP, Stoch** as udwf implementations; params via query string
   (`?symbol=…&interval=…&period=14`), response = named series aligned to bar
   timestamps (the wire shape of `NamedSeries[]`).
2. **`source` field on `IndicatorDef`** — `'client' | 'server'` (default
   `'client'`). For `'server'`, the generic renderer fetches from
   `/indicators/{kind}` instead of calling `compute`; same panes, styles, data
   window, object tree. One field, no new components.
3. **Parity check** — dev-mode toggle overlays both sources for the same def
   and reports max deviation; reference-value tests share fixtures between
   `udwf.rs` and `lib/indicators.ts`.
4. Server series refresh on the same cadence as bars (poll now, streaming bars
   later — see [02-datafeed](../02-datafeed/README.md)).

### (b) Rhai custom studies — longer term (after B6)

5. **Metadata contract** — a Rhai script exports `indicator_meta()` (id, label,
   category `"Custom"`, pane, params, series keys): our `metainfo`. The compute
   fn maps bars → series: our `main()`.
6. **Listing + evaluation routes** — `GET /indicators/custom` enumerates
   registered scripts; evaluation runs through the existing host (sandboxed,
   time-limited) behind the same `/indicators/{kind}` shape.
7. **Menu integration** — the client maps each listed script to a generated
   `IndicatorDef` with `source: 'server'`; it appears under **Custom** in the
   dialog, palette, data window, and object tree like any built-in. Editing
   lives in the existing Rhai console for now; a study editor is deferred
   (roadmap "Deferred" list).

**Done when:** the six engine studies serve real series; any `IndicatorDef` can
flip to `source: 'server'` and visually match its client computation (parity
toggle proves it); and a Rhai script with `indicator_meta()` shows up in the
indicators dialog and renders on the chart with no client code changes.
