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

The exact contract per type (REST routes take `?client={client_id}&user={user_id}`):

| Type | TV REST | TV adapter methods | Content shape |
|---|---|---|---|
| Study (indicator) | `GET`/`POST`/`DELETE …/study_templates[&template={name}]` | `getAllStudyTemplates() → {name}[]` · `getStudyTemplateContent(meta) → string` · `saveStudyTemplate({name, content})` · `removeStudyTemplate(meta)` | `content` = opaque JSON string of studies + inputs + styles; `createStudyTemplate({saveSymbol, saveInterval})` can embed symbol/interval |
| Drawing | `GET`/`POST`/`DELETE …/drawing_templates&tool={toolName}[&name={name}]` | `getDrawingTemplates(toolName) → string[]` · `loadDrawingTemplate(toolName, templateName) → string` · `saveDrawingTemplate(toolName, templateName, content)` · `removeDrawingTemplate(toolName, templateName)` | style JSON, **namespaced per tool** — names unique per `toolName`, listed per tool |
| Chart | *none — adapter/low-level only* | `getAllChartTemplates() → string[]` · `getChartTemplateContent(name) → ChartTemplate` · `saveChartTemplate(newName, theme)` · `removeChartTemplate(name)` | theme/style object (colors, background, scales) |

Two TV quirks worth copying deliberately or not: templates are **name-keyed**
(saving under an existing name overwrites; rename = save + delete), and drawing
templates are **per-tool** — a "red thick" preset for trendlines never shows up
in the Fib retracement picker.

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

Mapping to TV's contract: our `id` + `name` keying is a deliberate deviation
from TV's name-keying — renames don't break references from layouts. The
`tool: DrawingKind` field *is* TV's `toolName` namespace
(`getDrawingTemplates(toolName)` ≙ filtering our list by `tool`), and typed
`indicators: IndicatorConfig` / `style` objects replace TV's opaque `content`
strings — we own both ends, so nothing needs to be opaque.

#### Content shapes, type by type

TV keeps template `content` opaque strings except the chart template (the one
it types). Below: TV's documented envelope + what the blobs hold (*obs.* =
observed from real saves, not contractual) → the typed fields ours persist.

**Indicator (study) template.** TV meta is `StudyTemplateMetaInfo = {name}` —
nothing else, no id or timestamp; `content` holds the study list, each entry
with its study id, **inputs** and **style overrides** (*obs.*), plus optional
symbol/interval when saved via `createStudyTemplate({saveSymbol, saveInterval})`.

| Ours (`IndicatorTemplate`) | Holds |
|---|---|
| `indicators: IndicatorConfig[]` | ordered studies — `kind` (registry id), `inputs`, `styles`, `visible`, `paneTarget` (same grown `IndicatorConfig` as layouts-api §2) |
| *(no symbol/interval)* | deliberate — TV's `saveSymbol`/`saveInterval` skipped; templates stay symbol-agnostic |

**Drawing template.** TV content is a per-tool style JSON string
(color/width/dash/font/fill…), namespaced by `toolName`; styles only — never
points or coordinates.

| Ours (`DrawingTemplate`) | Holds |
|---|---|
| `tool: DrawingKind` | ≙ TV's `toolName` namespace (list filtered by it) |
| `style: DrawingStyle` | stroke color/width/dash, fill + opacity, text font/size/color — exactly the `DrawStyleBar` field set; **no points** |

**Chart template.** The one TV types: `ChartTemplate.content?:
ChartTemplateContent = { chartProperties?: { paneProperties, scalesProperties },
mainSourceProperties?: any, version?: number, [key: string]: any }`.

| TV field | Ours (`ChartTemplate.style`) |
|---|---|
| `chartProperties.paneProperties` | background, grid, watermark, legend visibility |
| `chartProperties.scalesProperties` | axis text color/size, scale lines |
| `mainSourceProperties` | main-series style — candle/bar/area colors, wick/border (≙ `PaneState.seriesStyle` keys) |
| `version` | our `v` — migrate-on-load, same rule as `LayoutDoc` |
| open `[key: string]: any` | not copied — closed schema; unknown keys dropped with a console warning on import |

**Done when:** each of the three shapes round-trips `save → load → apply →
re-save` unchanged, and applying an indicator template on a different symbol
reproduces inputs *and* styles exactly.

- **Apply flows** — drawing template: picked in `DrawStyleBar` / on-create
  default per tool; indicator template: entry in the indicators menu +
  palette (≙ `createStudyTemplate`/`applyStudyTemplate`, without
  symbol/interval embedding); chart template: entry in `ChartSettingsModal`
  ("Save as… / Apply").
- **Persistence** — localStorage write-through +
  `<data_dir>/layouts/templates.json` via `GET/PUT /templates` (one document
  holding all three lists; `alerts.rs` pattern). Templates are referenced by
  layouts but never embedded — deleting a template leaves applied styles
  baked into the layout, TV-style.

### 2. User-settings document (TV "save user settings" = our `AppConfig` split)

TV's contract is `ISettingsAdapter`: `initialSettings` (a key→value object
seeded at boot), `setValue(key, value)` and `removeValue(key)` — both required,
both string→string, fired on every preference change (favorites, toolbars,
chart properties…); the default path is browser localStorage via the
`use_localstorage_for_settings` featureset. Our mapping: the user-settings
document fetched by `GET /settings` plays `initialSettings`; every settings
mutation is our `setValue` — write-through to localStorage, then the same
debouncer as layouts coalesces into one `PUT /settings`; key deletion before
the `PUT` is `removeValue`. We keep values as typed JSON, not strings.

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
