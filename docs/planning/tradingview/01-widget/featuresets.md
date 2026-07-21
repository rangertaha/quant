# Featuresets — full TV flag catalogue

> Mirrors TV docs: **Customization → Featuresets** (~190 named flags in
> `enabled_features` / `disabled_features`), grouped as on the docs page.

![Featureset coverage](featuresets.svg)

## TV feature surface

Every UI element and behavior in the TV widget is gated by a named boolean
featureset. This is the complete flag list mapped to our equivalent: an
existing component (✅/🟡), a planned `featureRegistry` flag or feature (⛔,
with owning folder), external-data-blocked (⛔️ext), or honest N/A (—) with the
reason. Grouped rows cover a whole flag family.

## Our state

`featureRegistry` does not exist yet ([configuration.md](configuration.md) plan
2). The tables below are its seed list: every ⛔ "flag" row becomes a registry
entry; ✅ rows get a flag only if hiding that region is useful.

## Catalogue

### Context menus

| TV flag | Default | Ours |
|---|---|---|
| `context_menus` | On | ✅ `contextMenuRegistry`; master flag `context-menu` planned |
| `pane_context_menu` | On | ✅ `ChartContextMenu` on pane right-click |
| `legend_context_menu` | On | ⛔ legend context menu (03-chart) |
| `scales_context_menu` | On | ⛔ price/time-scale context menus (03-chart) |

### Legend

| TV flag | Default | Ours |
|---|---|---|
| `legend_widget` | On | ✅ `ChartLegend`; flag `legend` planned |
| `edit_buttons_in_legend` + `delete_button_in_legend` + `format_button_in_legend` + `show_hide_button_in_legend` | On | 🟡 rows render; hide/settings/remove row buttons planned (03-chart) |
| `legend_inplace_edit` | On | ⛔ in-place symbol/interval edit in legend (03-chart) |

### Header panel

| TV flag | Default | Ours |
|---|---|---|
| `header_widget` | On | ✅ `TopToolbar`; flag `top-toolbar` planned |
| `header_symbol_search` | On | ✅ `SymbolSearch` |
| `header_resolutions` | On | ✅ interval controls in `TopToolbar` |
| `header_chart_type` | On | ✅ chart-type menu (`chartTypeRegistry`) |
| `header_indicators` | On | ✅ `IndicatorMenu` |
| `header_settings` | On | ✅ `ChartSettingsModal` trigger |
| `header_quick_search` | On | ✅ `CommandPalette` |
| `header_compare` | On | ⛔ compare/add-symbol (03-chart) |
| `header_fullscreen_button` | On | ⛔ fullscreen command (README plan 4) |
| `header_screenshot` | On | ⛔ snapshot command |
| `header_undo_redo` | On | ⛔ undo/redo stack (05-drawings) |
| `show_interval_dialog_on_key_press` | On | ⛔ type-digits-to-change-interval shortcut |

### Symbol search & spread operators

| TV flag | Default | Ours |
|---|---|---|
| `symbol_search_hot_key` | On | 🟡 palette hotkey exists; bare type-to-search planned |
| `show_spread_operators` + `compare_symbol_search_spread_operators` + `studies_symbol_search_spread_operators` + `hide_exponentiation_spread_operator` + `hide_reciprocal_spread_operator` | Off | — N/A: no synthetic spread symbology in `quant serve` (revisit in 02-datafeed) |

### Storage & settings

| TV flag | Default | Ours |
|---|---|---|
| `use_localstorage_for_settings` | On | ✅ `lib/settings.ts` (localStorage) |
| `save_chart_properties_to_local_storage` | On | ✅ `lib/chartConfig.ts`; migrating into `AppConfig` |

### Visibility of controls & visual elements

| TV flag | Default | Ours |
|---|---|---|
| `left_toolbar` | On | ✅ `ToolRail`; flag `tool-rail` planned |
| `hide_left_toolbar_by_default` | Off | ⛔ same flag, default-off variant |
| `timeframes_toolbar` | On | ✅ `RangeBar`; flag `range-bar` planned |
| `go_to_date` | On | ✅ go-to-date in bottom bar |
| `timezone_menu` | On | ✅ timezone selector in bottom bar |
| `header_saveload` | On | ✅ `LayoutMenu` |
| `show_right_widgets_panel_by_default` | On | ✅ `RightRail` default-open; flag `right-rail` planned |
| `property_pages` + `show_chart_property_page` + `chart_property_page_scales` | On | ✅ `ChartSettingsModal` pages; scales page 🟡 |
| `chart_property_page_right_margin_editor` + `show_percent_option_for_right_margin` | On/Off | ⛔ right-margin setting (03-chart) |
| `control_bar` | On | ⛔ zoom/scroll nav buttons over chart (03-chart) |
| `countdown` | On | ⛔ bar-close countdown on price scale (03-chart) |
| `symbol_info` | On | 🟡 `DetailsPanel` ≈ symbol info; legend menu entry planned |
| `symbol_info_long_description` + `symbol_info_price_source` | Off | ⛔️ext needs richer symbol metadata from venues |
| `display_market_status` | On | ⛔️ext session/market-status data (02-datafeed) |
| `pre_post_market_sessions` | Off | ⛔️ext extended-hours sessions (02-datafeed) |
| `show_symbol_logos` + `show_exchange_logos` + `show_symbol_logo_in_legend` + `show_symbol_logo_for_compare_studies` | Off/On | ⛔️ext logo assets per venue |
| `chart_style_hilo` + `chart_style_hilo_last_price` | Off | ⛔ `hilo` entry in `chartTypeRegistry` (03-chart) |
| `show_average_close_price_line_and_label` | Off | ⛔ average-close line (03-chart) |
| `main_series_scale_menu` | On | ⛔ scale settings button, bottom-right (03-chart) |
| `scales_date_format` + `scales_time_hours_format` | On | ⛔ date / 12-24h format settings (03-chart) |
| `hide_price_scale_global_last_bar_value` | Off | ⛔ last-value label toggle (03-chart) |
| `hide_resolution_in_legend` + `use_last_visible_bar_value_in_legend` + `display_legend_on_all_charts` | Off | ⛔ legend display options (03-chart, 06-shell) |
| `show_object_tree` + `object_tree_legend_mode` | On | ⛔ object tree (05-drawings) |
| `items_favoriting` | On | ⛔ favorites in chart-type/interval/tool registries |
| `snapshot_trading_drawings` | Off | ⛔ include orders/positions in snapshot (08-trading) |
| `source_selection_markers` | On | ⛔ series/indicator selection markers (05-drawings) |
| minor label-formatting flags: `dont_show_boolean_study_arguments`, `hide_last_na_study_output`, `hide_main_series_symbol_from_indicator_legend`, `hide_unresolved_symbols_in_legend`, `use_na_string_for_not_available_values`, `use_symbol_name_for_header_toolbar`, `always_show_study_symbol_input_values_in_legend`, `hide_object_tree_and_price_scale_exchange_label`, `hide_image_invalid_symbol` | mixed | — N/A: TV legend-formatting minutiae; our legend format is our own |
| `adaptive_logo` + `move_logo_to_main_pane` (Elements Placement) + `remove_library_container_border` + `border_around_the_chart` | mixed | — N/A: TV branding / iframe container styling |
| `always_show_legend_values_on_mobile` + `show_zoom_and_move_buttons_on_touch` | Off | — N/A: mobile/touch UI (desktop Tauri app) |
| `clear_price_scale_on_error_or_empty_bars` + `display_data_mode` + `popup_hints` | On/Off | — N/A: engine/hint behaviors handled our way (real-data-only, CSS tooltips) |

### Behavior

| TV flag | Default | Ours |
|---|---|---|
| `chart_scroll` + `chart_zoom` + `mouse_wheel_scroll` + `mouse_wheel_scale` + `pressed_mouse_move_scroll` + `axis_pressed_mouse_move_scale` | On | ✅ lightweight-charts interaction options |
| `right_bar_stays_on_scroll` + `shift_visible_range_on_new_bar` + `fix_left_edge` | mixed | ✅ lightweight-charts timeScale options |
| `library_custom_color_themes` | On | ✅ `lib/themes.ts` |
| `allow_arbitrary_symbol_search_input` | Off | 🟡 `SymbolSearch` free-text entry |
| `legend_bar_change_colors_based_on_value` | Off | 🟡 `ChartLegend` change coloring |
| `volume_force_overlay` | On | 🟡 volume pane placement option (04-indicators) |
| `create_volume_indicator_by_default` (+`_once`) | On | ⛔ default-volume `AppConfig` option (04-indicators) |
| `save_shortcut` | On | ⛔ Ctrl+S → `commandRegistry` binding (07-storage) |
| `insert_indicator_dialog_shortcut` | On | ⛔ `/` shortcut → `commandRegistry` binding |
| `accessible_keyboard_shortcuts` | Off | ⛔ keyboard navigation pass (a11y, deferred) |
| `aria_crosshair_price_description` + `aria_detailed_chart_descriptions` | Off | ⛔ ARIA chart descriptions (a11y, deferred) |
| `custom_resolutions` | Off | ⛔ custom-interval input in toolbar |
| `datasource_copypaste` | On | ⛔ copy/paste drawings & indicators (05-drawings) |
| `disable_legend_inplace_resolution_change` + `disable_legend_inplace_symbol_change` | Off | ⛔ with legend in-place edit (03-chart) |
| `keep_selected_group_on_tool_creation` | Off | ⛔ drawing groups (05-drawings) |
| `auto_enable_symbol_labels` | On | ⛔ with compare (03-chart) |
| `confirm_overwrite_if_chart_layout_with_name_exists` | Off | ⛔ layout-save dialog (07-storage) |
| `study_templates` | Off | ⛔ indicator templates (07-storage) |
| `header_in_fullscreen_mode` + `side_toolbar_in_fullscreen_mode` | Off | ⛔ with fullscreen command |
| `two_character_bar_marks_labels` | Off | ⛔ with bar marks (02-datafeed) |
| `seconds_resolution` + `tick_resolution` | Off | ⛔️ext sub-minute resolutions in `quant serve` (02-datafeed) |
| `pre_post_market_price_line` | Off | ⛔️ext extended-hours data (02-datafeed) |
| `horz_touch_drag_scroll` + `vert_touch_drag_scroll` + `pinch_scale` + `long_press_floating_tooltip` | On | — N/A: touch gestures (desktop app) |
| `iframe_loading_compatibility_mode` + `iframe_loading_same_origin` | Off | — N/A: no iframe |
| `charting_library_debug_mode` + `setDebugMode`-adjacent | Off | — N/A: browser devtools |
| engine-internal flags: `chart_drag_export`, `constraint_dialogs_movement`, `cropped_tick_marks`, `determine_first_data_request_size_using_visible_range`, `disable_pulse_animation`, `disable_resolution_rebuild`, `end_of_period_timescale_marks`, `hide_price_scale_if_all_sources_hidden`, `inactivity_gaps`, `lock_visible_time_range_on_resize`, `lock_visible_time_range_when_adjusting_percentage_right_margin`, `low_density_bars`, `no_min_chart_width`, `request_only_visible_range_on_reset`, `secondary_series_extend_time_scale`, `studies_extend_time_scale`, `saveload_separate_drawings_storage`, `study_symbol_ticker_description`, `study_overlay_compare_legend_option`, `uppercase_instrument_names` | mixed | — N/A: TV engine internals; lightweight-charts + our layout doc make these decisions |

### Trading Platform

| TV flag | Default | Ours |
|---|---|---|
| `right_toolbar` | On | ✅ `RightRail`; flag `right-rail` planned |
| `hide_right_toolbar` + `hide_right_toolbar_tabs` | Off | ⛔ same flag, variants |
| `add_to_watchlist` | On | ✅ `Watchlist` add |
| `multiple_watchlists` | On | ✅ `lib/watchGroups.ts` |
| `watchlist_context_menu` | On | 🟡 `contextMenuRegistry` on watchlist rows |
| `watchlist_import_export` + `watchlist_sections` | On | ⛔ watchlist import/export + sections (06-shell) |
| `watchlist_cross_tab_sync` | On | — N/A: single-window Tauri app |
| `trading_account_manager` + `open_account_manager` | On | 🟡 `AccountPanel`; docked account manager (08-trading) |
| `order_panel` + `order_info` + `order_panel_close_button` + `order_panel_undock` + `show_order_panel_on_start` | On/Off | 🟡 `OrderPanel`; full order-ticket options (08-trading) |
| `buy_sell_buttons` | On | ⛔ buy/sell buttons in legend (08-trading) |
| `chart_crosshair_menu` | On | ⛔ price-scale plus-button quick trade (08-trading) |
| `chart_hide_close_position_button` + `chart_hide_close_order_button` | Off | ⛔ with on-chart order/position lines (08-trading) |
| `chart_property_page_trading` | On | ⛔ trading section in settings (08-trading) |
| `dom_widget` + `static_dom` + `show_dom_first_time` | Off | ⛔ Depth of Market widget (08-trading) |
| `trading_notifications` + `show_trading_notifications_history` | On | ⛔ trade toasts + notifications log (08-trading) |
| `legend_last_day_change` + `show_last_price_and_change_only_in_series_legend` | Off | ⛔ legend trading options (03-chart) |
| `drawing_templates` | On | ⛔ drawing templates (05-drawings, 07-storage) |
| `chart_template_storage` | Off | ⛔ chart templates (07-storage) |
| `header_layouttoggle` + `support_multicharts` | On | ⛔ multi-chart layouts (06-shell) |
| `keep_object_tree_widget_in_right_toolbar` | Off | ⛔ object tree placement (05-drawings) |
| `show_symbol_logo_in_account_manager` + `show_symbol_logo_in_close_position_dialog` + `show_symbol_logo_in_cancel_order_dialog` | On | ⛔️ext logo assets |
| `broker_button` + `always_pass_called_order_to_modify` + `prefer_symbol_name_over_fullname` + `prefer_quote_short_name` | On/Off | — N/A: multi-broker plumbing; `quant serve` is the one broker |

## Plan

1. **Seed `featureRegistry` from this catalogue** — every ⛔ "flag" row above
   with an existing owner component becomes a registry entry at birth
   (`top-toolbar`, `tool-rail`, `right-rail`, `range-bar`, `legend`,
   `context-menu`, `go-to-date`, `save-load`, `trading`, …).
2. **Track feature rows in their owning folders** — rows pointing at 02–08 are
   backlog items there; this file stays the single coverage checklist.
3. **Re-audit against TV docs quarterly** — the flag list grows with TV
   releases; diff this page against the docs page and append.

**Done when:** every flag above is either honored by `featureRegistry`, tracked
in its owning folder, or has a written N/A reason — no unmapped flags.
