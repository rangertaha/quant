# 01 · Widget — the app shell

> Mirrors TV docs: **Get Started**, **Configuration**, **Customization**.

TradingView ships a `widget` you embed and configure; we *are* the widget — the
Tauri window is the container and `ui/src/App.tsx` is the shell. This folder
covers the shell itself, its configuration surface, and its customization
(theming / localization / custom UI).

![Widget shell wireframe](widget-shell.svg)

## Doc map

| File | Covers |
|---|---|
| [configuration.md](configuration.md) | `AppConfig` document, featureRegistry, style overrides |
| [customization.md](customization.md) | themes, ~200-key overrides model, ~30 `--tv-color-*` CSS vars → tokens, 21 locales + `custom_translate_function`, full default-shortcut table → `commandRegistry` bindings, toolbar/context-menu extension |
| [featuresets.md](featuresets.md) | full ~190-flag TV featureset catalogue → our mapping |
| [api-surface.md](api-surface.md) | all 56 constructor options, 82 widget methods, 40 events → our mapping |
| [product-tiers.md](product-tiers.md) | Advanced Charts vs Trading Platform matrix, third column = us (we build the Trading Platform tier) |

## TV feature surface

| TV concept | What it does |
|---|---|
| Product tiers | Advanced Charts (chart core) vs Trading Platform (+ trading, widget bar, multi-chart) — matrix in [product-tiers.md](product-tiers.md) |
| Widget constructor | Boot the chart with symbol, interval, container, datafeed, locale, theme, feature flags — 56 options total ([api-surface.md](api-surface.md)) |
| `enabled_features` / `disabled_features` | Toggle ~190 named featuresets (toolbars, behaviors) — full list in [featuresets.md](featuresets.md) |
| Overrides | Dot-path style overrides, ~200+ keys in `ChartPropertiesOverrides` (+ studies/settings/drawings/trading catalogues) — model in [customization.md](customization.md) |
| Widget methods & events | Runtime API: 82 methods (symbol/layout/save-load/dialogs/screenshots) + `subscribe()` with 40 event names |
| Adapters | `save_load_adapter`, `settings_adapter`, `image_storage_adapter` — pluggable storage backends |
| Custom UI hooks | `createButton` / `createDropdown`, `context_menu` override, `onShortcut` custom keybindings |
| Custom CSS | `custom_css_url` + ~30 `--tv-color-*` variables (+ runtime `setCSSCustomProperty`) — list → token mapping in [customization.md](customization.md) |
| Keyboard shortcuts | Default shortcut table (chart, drawings, watchlist, trading) — full table → `commandRegistry` bindings in [customization.md](customization.md) |
| Watched values | Read/write/subscribe state handles: magnet, drawing lock/hide, date/time formats, multi-chart sync |
| Localization | 21 locales via `locale` + `custom_translate_function` per-string hook (contract in [customization.md](customization.md)) |
| Accessibility | `accessible_keyboard_shortcuts`, ARIA description featuresets, `custom_chart_description_function` |
| Autosize / fullscreen | Layout behavior in the host page; `startFullscreen`/`exitFullscreen` |

## Our state

| Piece | Status | Where |
|---|---|---|
| Shell layout (toolbar / rail / chart / right rail / bottom) | ✅ | `App.tsx`, `TopToolbar`, `ToolRail`, `RightRail`, `Tabs` |
| Boot config (symbol, interval, theme persisted) | ✅ | `lib/settings.ts`, `lib/chartConfig.ts` |
| Feature flags surface | ⛔ | no equivalent of `enabled_features` |
| Runtime command surface | 🟡 | `commandRegistry` + palette ≈ "actions"; no event bus |
| Fullscreen | ⛔ | Tauri window API, one command |

## Plan

1. **Config document** — a single typed `AppConfig` (symbol, interval, chart
   type, theme, feature flags, panel visibility) owned by `lib/settings.ts`,
   loaded at boot, saved on change, embedded in the layout document
   ([07-storage](../07-storage/README.md)).
2. **Feature flags** — a `featureRegistry`: named boolean flags consumed by
   shell components (e.g. `hide-tool-rail`, `read-only-chart`, `no-trading`).
   TV's featureset model, but only flags we actually honor.
3. **Event bus** — a tiny typed emitter (`symbol-changed`, `interval-changed`,
   `layout-changed`, `drawing-added`, `alert-fired`) so panels/bots can react
   without prop-drilling; the analogue of widget subscriptions.
4. **Fullscreen** — Tauri `setFullscreen` behind a toolbar button + `F11` +
   palette command.
5. **Keyboard shortcuts** — bindings live on `commandRegistry` entries (TV's
   `onShortcut`); accessibility keyboard-nav + ARIA descriptions deferred but
   tracked in [featuresets.md](featuresets.md).
6. **First-run experience** — a guided empty state instead of an empty
   terminal: connect server → pick a symbol → add a feed/alert, each step a
   real action (palette command), dismissed forever once done (an `AppConfig`
   flag). Honors the real-data rule — guidance, never sample data.
7. **Density + type scale** — `AppConfig.density: 'compact' | 'comfortable'`
   and a UI font-scale token; both are theme-level CSS custom properties so
   every component inherits ([customization.md](customization.md), design-refs
   rule 3).

Details: [configuration.md](configuration.md) ·
[customization.md](customization.md) · [featuresets.md](featuresets.md) ·
[api-surface.md](api-surface.md) · [product-tiers.md](product-tiers.md)

## Implementation notes from TV's guidance

Distilled from TV's [Best Practices](https://www.tradingview.com/charting-library-docs/latest/getting_started/Best-Practices/),
[Troubleshooting](https://www.tradingview.com/charting-library-docs/latest/troubleshooting/) and
[FAQ](https://www.tradingview.com/charting-library-docs/latest/resources/Frequently-Asked-Questions/)
— the parts that transfer to a native reimplementation:

- **500×500 px is TV's smallest meaningful chart size** — below that they say
  hide UI elements. Our shell should degrade the same way: feature flags hide
  rails/toolbars before the chart itself shrinks (`featureRegistry`).
- **Keep extra features outside the chart, integrate via API** — TV's rule
  ("chats, symbol lists, ads live outside the library") is our registry
  principle: panels talk to the chart through commands/events, never reach
  into `Chart.tsx`.
- **Teardown discipline** — TV's #1 memory-leak advice: call `remove()`,
  unsubscribe every data subscription, drop chart references. For us: every
  panel/indicator/drawing unsubscribes from the event bus and WS streams on
  unmount; audit with repeated mount/unmount.
- **Debug mode** — TV ships a `debug` flag that logs how data is loaded and
  resolved; worth one `AppConfig` flag that turns on verbose datafeed/event
  logging in dev.
- **WebSockets for streaming; async callbacks always** — sync callback chains
  caused their "maximum call stack" failures.
- **All times are Unix seconds UTC**; bars ascending with unique times; daily
  bars stamped at 00:00 UTC; a realtime update carries the *bar-start* time.
  The datafeed-side rules (countback under-delivery, `noData` end-of-history,
  no indicator prefetch — load on scroll, re-request only the visible range
  after reconnect) are detailed in [02-datafeed](../02-datafeed/README.md).

**Done when:** the shell boots from one config document, every shell region can
be toggled by a feature flag, and panels react to symbol/interval changes via
the event bus only.
