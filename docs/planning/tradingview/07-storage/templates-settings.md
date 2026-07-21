# Templates & user settings — presets apart from layouts

> Mirrors TV docs: **Saving and Loading Charts** → chart templates, drawing
> templates, indicator (study) templates, and **saving user settings**
> (`settings_adapter`, `use_localstorage_for_settings`).

![Template types and settings document](templates-settings.svg)

## TV feature surface

| TV concept | What it does |
|---|---|
| Drawing templates | Named style presets per tool (color/width/font…), applied on create or to a selection |
| Indicator (study) templates | A named set of studies + their inputs/styles, applied to any chart; "apply defaults" |
| Chart templates | Named chart-style presets (candle colors, background, scales) from chart settings |
| Save user settings | Prefs (theme, locale, toolbars, favorites) stored separately from charts, via adapter or localStorage |

The point of all four: they persist **outside the layout**, so a preset made on
one chart is available on every chart.

## Our state

| Piece | Status | Where |
|---|---|---|
| Drawing styles | 🟡 | `DrawStyleBar` edits one drawing; no named presets |
| Indicator sets | 🟡 | `IndicatorConfig` lives per-pane in `PaneState`; no named sets |
| Chart-style settings | 🟡 | `ChartSettingsModal` + `AppearancePanel` + themes; no "save as template" |
| User settings | 🟡 | scattered localStorage keys (`quant.theme`, `quant.connection`, …); `AppConfig` unifies them (01-widget plan) |
| Server persistence | ⛔ | none — no `/templates` or `/settings` routes |

## Plan

### 1. Three template stores (client: milestone **F2**; server: **B3**)

One `lib/templates.ts` owning three typed collections, each a named preset
keyed by id — registry-shaped, like everything else:

```ts
interface DrawingTemplate   { v: 1; id: string; name: string; tool: DrawingKind; style: DrawingStyle }
interface IndicatorTemplate { v: 1; id: string; name: string; indicators: IndicatorConfig }
interface ChartTemplate     { v: 1; id: string; name: string; style: ChartStyleOverrides } // ChartSettingsModal fields
```

- **Apply flows** — drawing template: picked in `DrawStyleBar` / on-create
  default per tool; indicator template: entry in the indicators menu +
  palette; chart template: entry in `ChartSettingsModal` ("Save as… / Apply").
- **Persistence** — localStorage write-through +
  `<data_dir>/layouts/templates.json` via `GET/PUT /templates` (one document
  holding all three lists; `alerts.rs` pattern). Templates are referenced by
  layouts but never embedded — deleting a template leaves applied styles
  baked into the layout, TV-style.

### 2. User-settings document (TV "save user settings" = our `AppConfig` split)

The 01-widget `AppConfig` is split across the two stores by scope:

| Field | Lives in | Why |
|---|---|---|
| symbol, interval, chartType, panes, panels, drawings | **layout doc** | per-workspace state |
| theme, locale, timezone, feature flags, autoSaveDelaySec, loadLastLayout | **user-settings doc** | follows the user, not the chart |
| watchlists + groups, favorite tools/intervals | **user-settings doc** | global across layouts |
| connection (server URL) | localStorage **only** | bootstrap — can't come from the server it points at |

Server side: `GET/PUT /settings` → `<data_dir>/layouts/settings.json`, opaque
body + `updated_at` envelope, same store code as templates.

### 3. Sequencing

F2 ships drawing + indicator templates client-side (localStorage). The
`AppConfig` unification lands with F1/01-widget. B3 adds `/templates` and
`/settings` alongside `/layouts` in the same `layouts.rs` module.

**Done when:** a style preset saved on one chart applies on any other and
survives restart; loading a layout never clobbers theme/locale/watchlist;
deleting localStorage then reconnecting restores templates and settings from
the server; every template type is reachable from the command palette.
