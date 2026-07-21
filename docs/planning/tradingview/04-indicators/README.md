# 04 · Indicators — built-ins, settings, custom studies

> Mirrors TV docs: **UI Elements → Indicators**, **Custom Indicators**.

TradingView ships ~100 built-in studies, a three-tab settings dialog, indicator
templates, and a PineJS custom-study API. Our equivalent is
`ui/src/lib/indicatorRegistry.ts`: one `IndicatorDef` per indicator
(`compute(bars, params) → NamedSeries[]`, `pane: 'overlay' | 'lower'`, params,
category), rendered generically — adding an indicator is adding one entry.

![Indicators dialogs wireframe](indicators.svg)

## TV feature surface

| TV concept | What it does |
|---|---|
| Indicators dialog | Search + category sidebar + built-in list (~100 studies) |
| Study settings dialog | **Inputs / Style / Visibility** tabs per indicator instance |
| Indicator templates | Save/apply a named set of indicators with their settings |
| Study limits & panes | Overlay on price or own sub-pane; per-plot styles |
| Custom Indicators (PineJS) | User-authored studies injected via `custom_indicators_getter` |
| Values in legend / data window | Per-plot values at crosshair |

## Our state

| Piece | Status | Where |
|---|---|---|
| Registry model (`IndicatorDef` → generic render) | ✅ | `lib/indicatorRegistry.ts`, `Chart` panes |
| Built-ins: 25 of ~100, in 5 categories | 🟡 | catalogue: [builtins-catalogue.md](builtins-catalogue.md) |
| Indicators menu (search + categories) + palette entries | ✅ | `IndicatorMenu`, `commandRegistry` |
| Settings dialog — **Inputs** tab (param specs) | ✅ | param inputs from `IndicatorParamSpec[]` |
| Settings dialog — **Style** + **Visibility** tabs | ⛔ | colors/line-width/plot toggles per instance |
| Indicator templates (saved sets) | ⛔ | persist via layout document ([07-storage](../07-storage/README.md)) |
| Values at crosshair | ✅ | `DataWindowPanel` |
| Server-computed studies consumed by the chart | ⛔ | `GET /indicators/{kind}` exists (sma/ema udwf), unused — see [custom-studies.md](custom-studies.md) |
| Custom studies (user-authored) | ⛔ | Rhai host exists server-side, not surfaced in the menu |

## Plan

1. **Catalogue expansion (milestone F3)** — batch the missing built-ins by
   family, each one `IndicatorDef`, priority-next-15 first. Full checklist and
   coverage counts: [builtins-catalogue.md](builtins-catalogue.md). Mechanical;
   zero component changes per the registry principle.
2. **Settings dialog: Style + Visibility tabs** — extend the per-instance
   `IndicatorConfig` with `styles: Record<seriesKey, {color, lineWidth,
   lineStyle, visible}>` and `visibility: {intervals?: string[]}`; the dialog
   grows two tabs driven by the def's declared series keys. `compute` output
   stays pure; styling applies at render.
3. **Indicator templates** — save the active indicator set (defs + params +
   styles) as a named template; apply/rename/delete from the indicators dialog.
   Persisted inside the layout document (07-storage), listed in the object tree
   (F2).
4. **Server + custom studies (milestone B6)** — let a def declare
   `source: 'server'` so the chart renders engine-computed series from
   `GET /indicators/{kind}`, then surface Rhai-authored studies in the menu.
   Details: [custom-studies.md](custom-studies.md).

Details: [builtins-catalogue.md](builtins-catalogue.md) · [custom-studies.md](custom-studies.md)

**Done when:** every catalogue row ships as one registry entry visible in menu,
palette, data window, and object tree; each instance has working Inputs/Style/
Visibility tabs; templates round-trip through the layout document; and one
indicator can be flipped to server mode and match the client computation.
