# Customization — theming, localization, custom UI

> Mirrors TV docs: **Customization** (themes, overrides, custom CSS,
> localization, custom toolbar buttons, context-menu customization) and
> **Get Started → Keyboard shortcuts**.

![Customization wireframe](customization.svg)

## TV feature surface

- **Themes** — built-in light/dark + `custom_themes` palettes, runtime switch.
- **Overrides** — dot-path style overrides for everything on the chart (model below).
- **Custom CSS** — `custom_css_url` + ~30 `--tv-color-*` variables (full list below).
- **Localization** — 21 locales + `custom_translate_function` (contract below).
- **Custom toolbar buttons** — `createButton()` / `createDropdown()` in the top toolbar.
- **Context-menu customization** — add/remove items per object.
- **Keyboard shortcuts** — default table + `onShortcut()` (catalogue below).

### Overrides model (type level)

Source: [customization/overrides](https://www.tradingview.com/charting-library-docs/latest/customization/overrides/) →
[ChartPropertiesOverrides](https://www.tradingview.com/charting-library-docs/latest/api/interfaces/Charting_Library.ChartPropertiesOverrides/).

Every visual property is addressable by a **dot path** (e.g.
`mainSeriesProperties.candleStyle.upColor`), applied via the `overrides`
constructor option or `applyOverrides()` at runtime; parallel catalogues exist
for drawings, indicators (`studies_overrides`), user settings
(`settings_overrides`), and trading visuals. `ChartPropertiesOverrides` is
**~200+ keys** in these families (values: color string · number · boolean ·
enum; the interface is string-indexable):

| Family | ~Keys | Representative keys |
|---|---|---|
| `mainSeriesProperties.*` | ~80 | `style`, `showCountdown`, `priceLineColor`, `bidAsk.*`, `highLowAvgPrice.*` |
| — per-style groups: `candleStyle` · `barStyle` · `lineStyle` · `areaStyle` · `baselineStyle` · `columnStyle` · `hollowCandleStyle` · `haStyle` · `renkoStyle` · `pbStyle` · `kagiStyle` · `pnfStyle` · `hiloStyle` · `hlcAreaStyle` | 6–14 each | `candleStyle.upColor`, `candleStyle.wickDownColor`, `barStyle.thinBars`, `areaStyle.linewidth` |
| `paneProperties.*` | ~15–20 | `background`, `backgroundType`, `vertGridProperties.color`, `legendProperties.*`, `separatorColor` |
| `scalesProperties.*` | ~10–15 | `textColor`, `fontSize`, `showSeriesLastValue`, `crosshairLabelBgColorLight` |
| `crossHairProperties.*` | ~5 | `color`, `width`, `style` |
| `timeScale.*` / time props | ~8 | `rightOffset`, `barSpacing` |
| chart-level | ~12 | watermark, volume visibility, `tradingProperties.*` (TP tier) |

**Our equivalent (by-design difference):** we do not replicate the dot-path
API. The same knobs live as **theme tokens** (`lib/themes.ts`) + typed
settings (`ChartSettingsModal`, per-style params in `chartTypeRegistry`,
per-indicator defaults in `indicatorRegistry`). The parity requirement is
*coverage*, not the path syntax: every family above must have a home —
pane/scales/crosshair → theme tokens; `mainSeriesProperties.<style>Style` →
`chartTypeRegistry` params ([03-chart](../03-chart/README.md)); studies →
`indicatorRegistry` (04); drawings → drawing defaults (05); trading → 08.

### CSS custom properties → our theme tokens

Source: [CSS-Color-Themes](https://www.tradingview.com/charting-library-docs/latest/customization/styles/CSS-Color-Themes/).
TV exposes ~30 `--tv-color-*` variables (set in a `custom_css_url` file under
`:root:not(.theme-dark)` / `.theme-dark:root`, or at runtime via
`setCSSCustomProperty()` / `getCSSCustomPropertyValue()`). Complete list,
mapped to our CSS custom properties (ours are already the styling mechanism —
this is a naming audit, not new machinery):

| TV variable | Controls | Our token |
|---|---|---|
| `--tv-color-platform-background` | page behind the widget | `--bg` (app background) |
| `--tv-color-pane-background` | toolbar/pane chrome bg | `--panel-bg` |
| `--tv-color-toolbar-button-background-hover` / `-expanded` / `-active` / `-active-hover` | toolbar button states | `--btn-hover-bg`, `--btn-active-bg` |
| `--tv-color-toolbar-button-text` / `-hover` / `-active` / `-active-hover` | toolbar button text/icon | `--fg`, `--fg-muted`, `--accent` |
| `--tv-color-item-active-text` | active toggle text | `--accent` |
| `--tv-color-toolbar-toggle-button-background-active` / `-active-hover` | magnet/lock toggle fill | `--accent` (audit: dedicated toggle token) |
| `--tv-color-toolbar-divider-background` | toolbar dividers | `--border` |
| `--tv-color-toolbar-save-layout-loader` | save-layout spinner | `--fg-muted` |
| `--tv-color-bar-mark-background-color` | bar-mark tooltip bg | ⛔ marks (02-datafeed) |
| `--tv-color-popup-background` | menu/dialog bg | `--panel-bg` |
| `--tv-color-popup-element-text` / `-hover` / `-active` | menu item text states | `--fg`, `--accent` |
| `--tv-color-popup-element-background-hover` / `-active` | menu item bg states | `--btn-hover-bg` |
| `--tv-color-popup-element-divider-background` | menu dividers | `--border` |
| `--tv-color-popup-element-secondary-text` / `-hint-text` | muted/hint text | `--fg-muted` |
| `--tv-color-popup-element-toolbox-*` (6 vars: text, text-hover, text-active-hover, background-hover, background-active-hover) | inline toolboxes in menus | covered by button-state tokens |

### Localization (type level)

Source: [core_concepts/Localization](https://www.tradingview.com/charting-library-docs/latest/core_concepts/Localization/).

- **21 supported locales**: `ar`, `ca_ES`, `de`, `en`, `es`, `fr`, `he_IL`,
  `id_ID`, `it`, `ja`, `ko`, `ms_MY`, `pl`, `pt`, `ru`, `sv`, `th`, `tr`,
  `vi`, `zh`, `zh_TW`. Unsupported locale → falls back to English with a
  console warning.
- **`custom_translate_function(originalText, singularOriginalText, translatedText)`**
  — per-string hook; return a replacement string or `null` to keep the
  library's translation. This is exactly our planned `t()` seam: the `en`
  catalogue key is the original text, later locales are lookup tables.
- **RTL** (`ar`, `he_IL`): flips toolbars/dialogs only — **never the chart
  canvas**. Same rule for us if we ever ship RTL.

### Keyboard shortcuts → `commandRegistry` bindings

Source: [getting_started/Shortcuts](https://www.tradingview.com/charting-library-docs/latest/getting_started/Shortcuts/).
TV's full default table (macOS: ⌘/⌥/⇧ for Ctrl/Alt/Shift). `onShortcut()`
overrides/adds (v31+: key-code based); `insert_indicator_dialog_shortcut` /
`save_shortcut` featuresets disable two of them; `accessible_keyboard_shortcuts`
enables the a11y navigation mode. Ours = binding on the owning
`commandRegistry` entry (⛔ = command and/or binding still to add).

| Shortcut | TV action | Ours |
|---|---|---|
| `Ctrl+K` | quick search | ✅ `CommandPalette` |
| `/` | open indicators dialog | ⛔ bind to `IndicatorMenu` |
| `.` | load layout dialog | ⛔ 07-storage layouts dialog |
| `Ctrl+S` | save layout | ⛔ save command (07-storage) |
| `Ctrl+Z` / `Ctrl+Y` | undo / redo | ⛔ undo stack (05-drawings) |
| type letters | change symbol | ⛔ bare type-to-search ([featuresets.md](featuresets.md)) |
| type digits / `,` | change interval | ⛔ interval-entry shortcut |
| `←` `→` (+`Ctrl` further) | move chart by bars | ✅ lightweight-charts pan (audit keys) |
| `Ctrl+↑` / `Ctrl+↓` | zoom in / out | ⛔ zoom commands |
| `Shift+wheel` / `Ctrl+wheel` | scroll / zoom area | ✅ renderer |
| `Alt+G` | go to date | 🟡 control exists; bind key |
| `Alt+S` | take snapshot | ⛔ snapshot command |
| `Alt+R` | reset chart | ⛔ reset command |
| `Alt+I` / `Alt+L` / `Alt+P` | invert / log / percent scale | ⛔ scale commands (03-chart) |
| `Alt+Z` or `Tab` | keyboard navigation mode | ⛔ a11y (deferred, tracked) |
| `Alt+T` `Alt+H` `Alt+V` `Alt+C` `Alt+F` | draw trend/horizontal/vertical/cross line, fib | ⛔ drawTool commands (05-drawings) |
| `Alt+Shift+R` | draw rectangle | ⛔ drawTool command |
| `Shift` while drawing | constrain: square/circle/45°, Gann increments, measure | ⛔ modifier handling in `drawings.ts` |
| `Ctrl+C` / `Ctrl+V` | copy / paste object | ⛔ object clipboard (05-drawings) |
| `Ctrl+drag` / `Ctrl+click` | clone / multi-select drawing | ⛔ 05-drawings |
| `Ctrl` while moving point | toggle magnet | ⛔ magnet mode (05-drawings) |
| `Ctrl+Alt+H` | hide all drawings | ⛔ watched-value command |
| arrows / `Shift+drag` | nudge / axis-lock move | ⛔ 05-drawings |
| `Tab` / `Shift+Tab` | switch charts (TP) | ⛔ multi-chart (06-shell) |
| `Alt+Enter` | maximize chart in layout (TP) | ⛔ 06-shell |
| `Alt+W` | add symbol to watchlist (TP) | ⛔ watchlist command (06-shell) |
| `↓`/`Space` · `↑`/`Shift+Space` · `Ctrl+A` · `Shift+↑↓` | watchlist navigation/selection (TP) | ⛔ `WatchlistPanel` keys (06-shell) |
| `Shift+B` / `Shift+S` | market buy / sell (TP) | ⛔ 08-trading |
| `Shift+Alt+B` / `Shift+Alt+S` | limit buy / sell (TP) | ⛔ 08-trading |
| click / `Ctrl+click` DOM cell · `Shift+Alt+C` | limit / stop order · center DOM (TP) | ⛔ 08-trading DOM |

Shortcuts we have that TV lacks stay: palette-first UX, `F11` fullscreen
(README plan 4).

## Our state

- Themes + runtime switch + `AppearancePanel` — ✅ (`lib/themes.ts`, `useTheme`).
- CSS custom properties drive all component styling — ✅ (equivalent of custom CSS).
- Overrides coverage — 🟡 knobs scattered across themes/settings; families unmapped.
- Localization — ⛔ (English-only, strings inline).
- Custom toolbar buttons — ⛔ (toolbar is fixed).
- Context menu — ✅ registry-driven (`contextMenuRegistry`), extensible by design.
- Shortcuts — 🟡 palette only; `commandRegistry` entries have no `binding` field yet.

## Plan

1. **Theme completeness** — audit that every chart/series/scale color comes from
   theme tokens (no literals in `Chart.tsx`/`drawings.ts`); add a user-defined
   theme editor in `AppearancePanel` (clone built-in → edit tokens → save into
   the layout/user-settings store). Use the TV `--tv-color-*` table above as
   the audit checklist — every row needs an "our token" that exists.
2. **Overrides coverage map** — for each `ChartPropertiesOverrides` family,
   record its home (theme token / `chartTypeRegistry` param / registry
   default) in the owning folder's doc; no dot-path API, but no orphan family.
3. **Toolbar extension point** — `toolbarRegistry`: components (bots, plugins,
   panels) can register a button/menu into named slots (`left`, `right`) —
   TV's `createButton()` as a registry.
4. **Shortcut bindings** — add `binding?: string[]` to `commandRegistry`
   entries + one global key handler; seed from the table above as commands
   land (TV's `onShortcut()` becomes "register a command with a binding").
   User rebinding deferred; storage slot reserved in `AppConfig`.
5. **Localization (deferred, low priority)** — wrap user-facing strings in a
   `t()` helper with an `en` catalogue now so later locales are mechanical; do
   not translate yet. Registries carry `label` fields already — they become
   catalogue keys. Target locale list = TV's 21 above.
6. **Context menu growth** — keep adding entries via `contextMenuRegistry` as
   features land (alerts Alt+A, trading Alt+Shift+B, object actions); no
   structural work needed.

**Done when:** a saved custom theme restyles chart + drawings + panels with no
literal colors left and every `--tv-color-*` row maps to a live token; every
`ChartPropertiesOverrides` family has a documented home; a panel can add a
toolbar button without touching `TopToolbar`; every shipped command with a TV
default shortcut carries that binding; all new strings go through `t()`.
