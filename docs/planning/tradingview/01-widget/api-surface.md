# API surface — constructor options, widget methods, events

> Mirrors TV docs: **API → `ChartingLibraryWidgetOptions`** (56 constructor
> options) and **`IChartingLibraryWidget`** (82 methods + `subscribe()` events).

![Widget API mapping](api-surface.svg)

## TV feature surface

The widget is configured once via constructor options, then driven at runtime
through methods and event subscriptions. Full catalogue below, mapped to our
surfaces: `AppConfig` ([configuration.md](configuration.md)), the registries,
the planned event bus, and the Tauri window.

## Our state

`commandRegistry` / `contextMenuRegistry` / `panelRegistry` exist;
`AppConfig`, `featureRegistry`, `toolbarRegistry`, and the event bus are
planned in this folder. Status: ✅ have · 🟡 partial · ⛔ planned · — N/A.

## Constructor options (all 56)

| TV option | Meaning | Ours |
|---|---|---|
| `symbol` / `interval` | default symbol & resolution | ✅ `settings.ts` → `AppConfig.symbol/interval` |
| `timeframe` | default visible time frame | ⛔ `AppConfig` field feeding `RangeBar` |
| `timezone` | chart time zone (`exchange` allowed) | 🟡 bottom-bar selector → `AppConfig.timezone` |
| `theme` | light/dark preset | ✅ `useTheme` + `lib/themes.ts` |
| `custom_themes` | override light/dark palettes | ✅ `lib/themes.ts` custom themes |
| `locale` | UI language (21 locales, list in [customization.md](customization.md)) | ⛔ `AppConfig.locale`; `t()` deferred |
| `custom_translate_function` | per-string translation hook | ⛔ `t()` catalogue is the equivalent |
| `datafeed` | data-source implementation | ✅ `quant serve` via `lib/api.ts` (02-datafeed) |
| `enabled_features` / `disabled_features` | featureset toggles | ⛔ `featureRegistry` + `AppConfig.features` ([featuresets.md](featuresets.md)) |
| `overrides` | dot-path chart style overrides | ✅ by-design difference: themes + `ChartSettingsModal` |
| `studies_overrides` | indicator style/input defaults | ⛔ per-indicator defaults in `indicatorRegistry` |
| `settings_overrides` | force values over saved settings | ⛔ `AppConfig` defaults layer |
| `settings_adapter` | custom user-settings storage | ✅ `settings.ts` is the adapter (server-side: 07-storage) |
| `custom_css_url` | inject custom CSS | ✅ CSS custom properties drive all styling |
| `custom_font_family` | chart font | ⛔ theme token |
| `toolbar_bg` | toolbar background color | ✅ theme token |
| `loading_screen` | spinner color/background | — N/A: native app, no embed spinner |
| `header_widget_buttons_mode` | toolbar button look | — N/A: our toolbar design |
| `custom_formatters` / `numeric_formatting` | price/date/time formatting | ⛔ formatting module (03-chart scales) |
| `custom_timezones` | extra time zones | — N/A: standard tz list suffices |
| `time_frames` | range-bar entries | ✅ `RangeBar` list (make configurable) |
| `time_scale` | min bar spacing / visible bars | — N/A: lightweight-charts defaults |
| `custom_indicators_getter` | register custom studies | ✅ `indicatorRegistry` (04-indicators) |
| `studies_access` / `drawings_access` | allow/deny lists for tools | ⛔ `featureRegistry` gates on registries |
| `study_count_limit` | max studies per layout | — N/A: no licensing tier to enforce |
| `favorites` | default favorite types/tools/intervals | ⛔ favorites in registries + `AppConfig` |
| `compare_symbols` | custom compare list | ⛔ compare (03-chart) |
| `symbol_search_request_delay` | search debounce | 🟡 `SymbolSearch` debounce |
| `symbol_search_complete` | override search result mapping | — N/A: we own `SymbolSearch` |
| `additional_symbol_info_fields` | extra Security Info fields | ⛔ `DetailsPanel` extra fields |
| `saved_data` / `saved_data_meta_info` | boot from saved layout object | ⛔ boot from layout document (07-storage) |
| `load_last_chart` | auto-load last layout | ⛔ `AppConfig.loadLastLayout` |
| `auto_save_delay` | autosave debounce (sec) | ⛔ `AppConfig.autoSaveDelaySec` |
| `save_load_adapter` | custom save/load backend | ✅ `lib/layouts.ts` is the adapter |
| `charts_storage_url` / `charts_storage_api_version` / `client_id` / `user_id` | TV save/load REST server | — N/A: local Tauri store; server sync is 07-storage's call |
| `snapshot_url` | server to POST screenshots to | — N/A: save PNG locally instead |
| `image_storage_adapter` | image-drawing storage | — N/A: images live in layout doc |
| `context_menu` | override context menu items | ✅ `contextMenuRegistry` |
| `custom_chart_description_function` | screen-reader chart description | ⛔ a11y pass (deferred) |
| `container` / `library_path` / `nonce` | iframe mount point, assets, CSP | — N/A: native shell, no iframe |
| `width` / `height` / `autosize` / `fullscreen` | widget sizing | — N/A sizing (window is container); fullscreen ⛔ Tauri command |
| `debug` / `workers` | datafeed console logs, worker threads | — N/A: devtools; no worker split |

## Widget methods (all 82, grouped)

| TV methods | Meaning | Ours |
|---|---|---|
| `onChartReady` / `chartReady` / `headerReady` | readiness promises | — N/A: React mount order replaces them |
| `remove` | destroy widget | — N/A: app close |
| `activeChart` / `activeChartIndex` / `setActiveChart` / `chart(index)` / `chartsCount` | per-chart API objects | ⛔ multi-chart: active-pane model (06-shell) |
| `setLayout` / `layout` / `setLayoutSizes` / `resetLayoutSizes` / `unloadUnusedCharts` | multi-chart grid control | ⛔ layout grid (06-shell) |
| `layoutName` / `symbolInterval` | current layout/symbol state | ✅ `settings.ts` + `layouts.ts` state |
| `setSymbol` | change symbol+interval | ✅ setter in shell; becomes event-bus command |
| `getIntervals` / `getStudiesList` / `getStudyInputs` / `getStudyStyles` / `supportedChartTypes` | capability introspection | ✅ read the registries directly |
| `save` / `load` | low-level layout (de)serialization | ✅ `lib/layouts.ts` (07-storage) |
| `saveChartToServer` / `loadChartFromServer` / `getSavedCharts` / `removeChartFromServer` | high-level server save/load | ⛔ layout store CRUD (07-storage) |
| `showSaveAsChartDialog` / `showLoadChartDialog` | save/load dialogs | ✅ `LayoutMenu` |
| `applyOverrides` / `applyStudiesOverrides` / `applyTradingCustomization` | runtime style overrides | ✅ theme switch + settings modal apply live |
| `changeTheme` / `getTheme` / `customThemes` | theme control | ✅ `useTheme` |
| `addCustomCSSFile` / `setCSSCustomProperty` / `getCSSCustomPropertyValue` | CSS variable access | ✅ CSS custom properties everywhere |
| `createButton` / `createDropdown` / `removeButton` | custom toolbar UI | ⛔ `toolbarRegistry` ([customization.md](customization.md) plan 2) |
| `onContextMenu` | context-menu hook | ✅ `contextMenuRegistry` |
| `onShortcut` | custom keyboard shortcuts | 🟡 `commandRegistry` bindings; user-editable keys ⛔ |
| `subscribe` / `unsubscribe` | library events | ⛔ event bus (README plan 3) |
| `showNoticeDialog` / `showConfirmDialog` / `closePopupsAndDialogs` | stock dialogs | ⛔ shared `Dialog` component + imperative helper |
| `takeScreenshot` / `takeClientScreenshot` | snapshot to server / to canvas | ⛔ snapshot command → local PNG |
| `startFullscreen` / `exitFullscreen` | fullscreen control | ⛔ Tauri `setFullscreen` command |
| `selectLineTool` / `selectedLineTool` | active drawing tool | ✅ `drawToolRegistry` + `ToolRail` state |
| `magnetEnabled` / `magnetMode` / `hideAllDrawingTools` / `lockAllDrawingTools` / `drawOnAllChartsEnabled` | drawing-mode watched values | 🟡 magnet/hide/lock in `ToolRail` (05-drawings); draw-on-all ⛔ |
| `undoRedoState` / `clearUndoHistory` | undo/redo stack | ⛔ undo/redo (05-drawings) |
| `crosshairSync` / `dateRangeSync` / `intervalSync` / `symbolSync` / `timeSync` | multi-chart sync (TP only) | ⛔ sync toggles (06-shell) |
| `dateFormat` / `timeHoursFormat` / `currencyAndUnitVisibility` / `navigationButtonsVisibility` / `paneButtonsVisibility` | display watched values | ⛔ `AppConfig` fields + settings |
| `mainSeriesPriceFormatter` | price formatter access | ⛔ formatting module (03-chart) |
| `customSymbolStatus` / `watermark` | legend status items, watermark API | ⛔ legend extras + watermark (03-chart) |
| `news` / `watchList` / `widgetbar` | right-rail APIs (TP only) | ✅ `panelRegistry` + `watchGroups.ts`; news ⛔️ext (06-shell) |
| `resetCache` | reset datafeed bar cache | ✅ refetch in `lib/api.ts` |
| `setDebugMode` | datafeed console logs | — N/A: devtools |
| `getLanguage` | configured locale | ⛔ `AppConfig.locale` |

## `subscribe()` events (all 40) → event bus

| TV events | Ours (event bus name, ⛔ unless noted) |
|---|---|
| `chart_load_requested` / `chart_loaded` | `layout-loading` / `layout-loaded` |
| `onAutoSaveNeeded` | `dirty` → autosave (07-storage) |
| `undo` / `redo` / `undo_redo_state_changed` | `undo-state-changed` (05-drawings) |
| `drawing` / `drawing_event` / `onSelectedLineToolChanged` | `drawing-added` / `drawing-changed` / `tool-changed` |
| `study` / `study_event` / `study_properties_changed` / `series_properties_changed` / `series_event` | `indicator-added` / `indicator-changed` / `series-changed` |
| `indicators_dialog` / `edit_object_dialog` / `study_dialog_save_defaults` / `load_study_template` | dialog lifecycle — only if a consumer needs them |
| `add_compare` / `compare_add` | `compare-added` (03-chart) |
| `timeframe_interval` | `interval-changed` |
| `activeChartChanged` / `layout_changed` / `layout_about_to_be_changed` | `active-chart-changed` / `layout-changed` (06-shell) |
| `panes_height_changed` / `panes_order_changed` | `panes-changed` (03-chart) |
| `chart_theme_changed` | `theme-changed` (✅ `useTheme` effect today) |
| `toggle_header` / `toggle_sidebar` / `widgetbar_visibility_changed` | `region-toggled` (featureRegistry writes) |
| `mouse_down` / `mouse_up` / `dragstart` / `dragend` | — N/A: raw DOM events, we own the DOM |
| `onTick` | ✅ live bar updates via `useEventStream` |
| `onMarkClick` / `onTimescaleMarkClick` / `onPlusClick` | `mark-clicked` / `plus-clicked` (02-datafeed, 08-trading) |
| `onScreenshotReady` | — N/A: local snapshot is synchronous |
| `reset_scales` | `scales-reset` (03-chart) |

## Plan

1. **Type the event bus from the table above** — the ⛔ event names are the
   initial `AppEvents` map; emit from owning components, consume via
   `useAppEvent(name)`.
2. **`AppConfig` absorbs every ⛔ constructor row** — one field each, per
   [configuration.md](configuration.md) plan 1.
3. **`toolbarRegistry` covers `createButton`/`createDropdown`/`removeButton`**
   — register/unregister semantics, named slots.
4. **Dialog helper** — one imperative `dialog.notice/confirm()` used by
   layouts, alerts, and trading confirmations.

**Done when:** every row above is ✅, ⛔-tracked in an owning folder, or — with
a written reason; the event bus ships with the `AppEvents` map from this file.
