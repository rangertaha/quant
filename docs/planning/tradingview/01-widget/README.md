# 01 · Widget — the app shell

> Mirrors TV docs: **Get Started**, **Configuration**, **Customization**.

TradingView ships a `widget` you embed and configure; we *are* the widget — the
Tauri window is the container and `ui/src/App.tsx` is the shell. This folder
covers the shell itself, its configuration surface, and its customization
(theming / localization / custom UI).

![Widget shell wireframe](widget-shell.svg)

## TV feature surface

| TV concept | What it does |
|---|---|
| Widget constructor | Boot the chart with symbol, interval, container, datafeed, locale, theme, feature flags |
| `enabled_features` / `disabled_features` | Toggle ~200 named featuresets (toolbars, behaviors) |
| Overrides | Programmatic style overrides for chart/series/studies |
| Widget methods & events | Runtime API: change symbol/interval, subscribe to events, execute actions |
| Autosize / fullscreen | Layout behavior in the host page |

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

Details: [configuration.md](configuration.md) · [customization.md](customization.md)

**Done when:** the shell boots from one config document, every shell region can
be toggled by a feature flag, and panels react to symbol/interval changes via
the event bus only.
