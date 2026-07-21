# 04 · Indicators — built-ins, settings, custom studies

> Mirrors TV docs: **UI Elements → Indicators**, **Custom Indicators**.

TradingView ships 107 built-in studies (its docs' official Indicators List), a
three-tab settings dialog, indicator templates, and a PineJS custom-study API.
Our equivalent is
`ui/src/lib/indicatorRegistry.ts`: one `IndicatorDef` per indicator
(`compute(bars, params) → NamedSeries[]`, `pane: 'overlay' | 'lower'`, params,
category), rendered generically — adding an indicator is adding one entry.

![Indicators dialogs wireframe](indicators.svg)

## TV feature surface

| TV concept | What it does |
|---|---|
| Indicators dialog | Search + alphabetical built-in list (107 studies — [full catalogue](builtins-catalogue.md)); favorited studies pin to the top with a star (`items_favoriting` featureset + `favorites.indicators: string[]` seed). No "recently used" section in the library dialog — that's tradingview.com only |
| Studies API | `createStudy()` → `EntityId`; `getStudyById(id)` → `IStudyApi` (per-instance ops table below); `getAllStudies()` → `{id, name}[]`; `removeEntity(id)` |
| Governance | `studies_access` white/blacklist + `study_count_limit` (below) |
| Compare/Overlay | **Internal studies**, not a separate subsystem (below) |
| Study settings dialog | **Inputs / Style / Visibility** tabs per indicator instance |
| Study input types | `integer`, `float`, `price`, `bool`, `text` (options), `source` (open/hl2/hlc3/ohlc4…), `color`, `symbol`, `resolution`, `session`, `time`, `bar_time` — full list in [custom-studies.md](custom-studies.md) |
| Study overrides | `studies_overrides` / `applyStudiesOverrides()` — restyle any study by path |
| Indicator templates | Save/apply a named set of indicators with their settings (`study_templates`) |
| Study limits & panes | Overlay on price or own sub-pane; per-plot styles |
| Custom Indicators (PineJS) | User-authored studies injected via `custom_indicators_getter` |
| Studies on studies / other symbols | A study computed over another study's plot or another symbol (`context.new_sym`) |
| Values in legend / data window | Per-plot values at crosshair |

### Study instance API — `createStudy` / `IStudyApi`

`chart().createStudy(name, forceOverlay?, lock?, inputs?, overrides?, options?)
→ Promise<EntityId>`. `inputs` is **positional in metainfo order** (discover via
`getStudyInputs(name)`); `lock: true` strips the user's edit/remove affordances;
`forceOverlay` pins a lower-pane study onto the price pane; `overrides` are
instance-scoped keys *without* the study-name prefix (grammar in
[custom-studies.md](custom-studies.md)). The returned id feeds
`getStudyById(id) → IStudyApi`:

| `IStudyApi` method | Does | Our per-instance op |
|---|---|---|
| `setVisible` / `isVisible` | show/hide instance | eye toggle on `IndicatorConfig` — legend + object tree (F2) |
| `bringToFront` / `sendToBack` | z-order among chart objects | object-tree reorder, shared with drawings ([05-drawings](../05-drawings/README.md)) |
| `paneIndex` / `mergeUp` / `mergeDown` | move study between panes | pane move: overlay ↔ lower / merge two lower panes (planned, Plan 4) |
| `changePriceScale` | pin to left/right/no scale | price-scale pick ([03-chart](../03-chart/README.md) scales) |
| `getInputsInfo` / `getInputValues` / `setInputValues` | read/write inputs | ✅ `IndicatorConfig.params` + Inputs tab |
| `getStyleInfo` / `getStyleValues` / `applyOverrides` | read/write styles | `styles` record (Plan 2) |
| `isUserEditEnabled` / `setUserEditEnabled` | lock an instance | lock flag in object tree (mirrors drawings lock) |
| `onDataLoaded` / `onStudyError` | data/error subscriptions | n/a for client compute; needed as fetch states once `source: 'server'` lands (B6) |
| `applyToEntireLayout` | copy study to every chart in a multi-chart layout | indicator-sync across layout cells ([06-shell](../06-shell/README.md)) |

### Governance — and the Compare-is-a-study insight

- `studies_access: { type: 'black' | 'white', tools: [{ name, grayed? }] }`
  hides (or grays — grayed entries stay listed and fire
  `onGrayedObjectClicked`, TV's upsell hook) studies by display name.
- `study_count_limit` caps concurrent instances (documented minimum 2) — and
  **compared symbols count against it**, because…
- …**Compare and Overlay are internal studies**: `Compare` takes
  `{source, symbol}` inputs (needs server-side spread math), `Overlay` takes
  `{symbol}`, both created via `createStudy` and restyled through the same
  override grammar (`"compare.plot.color"`, `"overlay.candleStyle.upColor"`,
  `"overlay.style": 1`).

**Ours, honestly:** a single-user desktop app has no second party to govern —
allow/deny lists and count caps are **N/A as access control**; presence in
`indicatorRegistry` *is* the whitelist, and removing an entry is the blacklist.
We keep only what's real: a soft instance-count guard is a perf question, not a
governance feature, and is deferred until profiling says otherwise. The Compare
insight we **adopt as a design simplification**: our compare
([06-shell](../06-shell/README.md) compare plan) should be an `IndicatorDef`
overlay with `symbol` + `source` params — panes, legend, settings dialog, data
window, object tree, and layout persistence all come for free, exactly as TV
gets them.

## Our state

| Piece | Status | Where |
|---|---|---|
| Registry model (`IndicatorDef` → generic render) | ✅ | `lib/indicatorRegistry.ts`, `Chart` panes |
| Built-ins: 25 of 107, in 7 categories | 🟡 | catalogue: [builtins-catalogue.md](builtins-catalogue.md) |
| Indicators menu (search + categories) + palette entries | ✅ | `IndicatorMenu`, `commandRegistry` |
| Settings dialog — **Inputs** tab (param specs) | 🟡 | numeric-only `IndicatorParamSpec[]`; TV's bool/text/source types missing |
| Settings dialog — **Style** + **Visibility** tabs | ⛔ | colors/line-width/plot toggles per instance |
| Indicator templates (saved sets) | ⛔ | persist via layout document ([07-storage](../07-storage/README.md)) |
| Values at crosshair | ✅ | `DataWindowPanel` |
| Server-computed studies consumed by the chart | ⛔ | `GET /indicators/{kind}` exists (sma/ema udwf), unused — see [custom-studies.md](custom-studies.md) |
| Custom studies (user-authored) | ⛔ | Rhai host exists server-side, not surfaced in the menu |
| Study-on-study / multi-symbol studies | ⛔️ext | needs second-series feed; later — see [custom-studies.md](custom-studies.md) |
| Per-instance ops (visibility/z-order/pane move/lock) | ⛔ | lands with the object tree (F2); table above |
| Favorites in the indicators dialog | ⛔ | star/pin in `IndicatorMenu`, persisted with settings ([07-storage](../07-storage/README.md)) |
| Governance (`studies_access` / `study_count_limit`) | N/A | single-user; registry presence is the whitelist (see above) |
| Compare as an indicator | ⛔️ext | adopt TV's model: one `IndicatorDef` w/ symbol param — [06-shell](../06-shell/README.md) |

## Plan

1. **Catalogue expansion (milestone F3)** — batch the missing built-ins by
   family, each one `IndicatorDef`, priority-next-15 first. Full 107-row
   checklist and coverage counts: [builtins-catalogue.md](builtins-catalogue.md).
   Mostly mechanical, plus the F3 renderer series kinds (fills, levels,
   offsets, histogram-y) and widened input types (bool/text-options/source)
   from [custom-studies.md](custom-studies.md).
2. **Settings dialog: Style + Visibility tabs** — extend the per-instance
   `IndicatorConfig` with `styles: Record<seriesKey, {color, lineWidth,
   lineStyle, visible}>` and `visibility: {intervals?: string[]}`; the dialog
   grows two tabs driven by the def's declared series keys. `compute` output
   stays pure; styling applies at render.
3. **Indicator templates** — save the active indicator set (defs + params +
   styles) as a named template; apply/rename/delete from the indicators dialog.
   Persisted inside the layout document (07-storage), listed in the object tree
   (F2).
4. **Per-instance ops + favorites (F2, with the object tree)** — add
   `visible`, `locked`, `zOrder`, and `pane` to `IndicatorConfig` and surface
   them as the object tree's row actions (the `IStudyApi` table above is the
   spec); pane move = re-slotting the instance between overlay and lower panes.
   Favorites: a starred-ids list in settings pins entries to the top of
   `IndicatorMenu`.
5. **Compare def (⛔️ext, with 06-shell)** — implement compare as one
   `IndicatorDef` (`pane: 'overlay'`, params: `symbol`, `source`,
   display mode) once the second-series feed exists; no bespoke compare
   subsystem.
6. **Server + custom studies (milestone B6)** — let a def declare
   `source: 'server'` so the chart renders engine-computed series from
   `GET /indicators/{kind}`, then surface Rhai-authored studies in the menu.
   Study-on-study and multi-symbol studies come last, behind the second-series
   feed. Details: [custom-studies.md](custom-studies.md).

Details: [builtins-catalogue.md](builtins-catalogue.md) (107-row official
catalogue) · [custom-studies.md](custom-studies.md) (PineJS contract, plot
types, renderer gaps)

**Done when:** every catalogue row ships as one registry entry visible in menu,
palette, data window, and object tree; each instance has working Inputs/Style/
Visibility tabs plus the per-instance ops (visibility, z-order, pane move,
lock) from the object tree; favorites pin to the dialog top and persist;
templates round-trip through the layout document; one indicator can be flipped
to server mode and match the client computation; and compare ships as a plain
`IndicatorDef` with a symbol input, not a parallel subsystem.
