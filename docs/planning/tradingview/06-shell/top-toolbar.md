# Top toolbar — every control

> Mirrors TV docs: **UI Elements → Top Toolbar**.

![Top toolbar wireframe](top-toolbar.svg)

## TV feature surface

| Control | What it does |
|---|---|
| Symbol search | Symbol dialog; typing on the chart opens it pre-filled |
| Compare / add symbol | Overlay another symbol (percent / price / new pane) |
| Interval | Interval menu with favorites and custom intervals |
| Chart type | Bars / candles / area / … menu |
| Indicators | Indicators & metrics dialog |
| Indicator templates | Save / apply named study sets |
| Alert · Replay | Create an alert; enter bar replay |
| Multi-layout | Grid preset picker |
| Save / load | Layout document menu |
| Quick search | Command search across all chart actions |
| Settings · fullscreen · snapshot | Properties dialog · window toggle · image export |
| Custom buttons | `createButton()` — embedders inject their own controls |

## Our state

| Control | Status | Where |
|---|---|---|
| Symbol button → SymbolSearch (`GET /search`) | ✅ | `tv/TopToolbar.tsx` · `tv/SymbolSearch.tsx` |
| Interval menu | ✅ | `tv/TopToolbar.tsx` |
| Chart type menu (`chartTypeRegistry`) | ✅ | `tv/TopToolbar.tsx` |
| Indicators menu (`indicatorRegistry`) | ✅ | `tv/IndicatorMenu.tsx` |
| Layout menu (grid presets) | ✅ | `tv/LayoutMenu.tsx` |
| Settings | ✅ | `tv/ChartSettingsModal.tsx` |
| Quick search ≡ CommandPalette (⌘K) | ✅ | `tv/CommandPalette.tsx` |
| Replay | ✅ | `tv/ReplayBar.tsx` |
| Compare / add symbol | ⛔ | milestone **F5** |
| Snapshot / screenshot export | ⛔ | milestone **F1** |
| Fullscreen | ⛔ | milestone **F1** |
| Custom buttons | ⛔ | `toolbarRegistry`, see [01-widget/customization.md](../01-widget/customization.md) |

Covered elsewhere: alert creation → [08-trading](../08-trading/README.md) (B2);
indicator templates → [04-indicators](../04-indicators/README.md) (F2);
save/load menu → [07-storage](../07-storage/README.md) (F1/B3).

## Plan

1. **Compare** (F5) — a compare menu mirroring `IndicatorMenu`: pick a symbol
   via `SymbolSearch`, fetch its bars, render a normalized (% or price) series
   on the main pane; entries listed in the legend and object tree, removable
   like an indicator.
2. **Snapshot** (F1) — lightweight-charts `takeScreenshot()` composited with
   the drawings overlay canvas onto one canvas → PNG download; toolbar camera
   button + `commandRegistry` entry.
3. **Fullscreen** (F1) — Tauri window `setFullscreen` toggle behind a toolbar
   button, `F11`, and a palette command.
4. **Custom buttons** — `toolbarRegistry` with named slots (`left`, `right`):
   panels / bots / plugins register a button or menu without touching
   `TopToolbar.tsx` (TV's `createButton()` as a registry).
5. **Shortcuts + palette equivalence** — every toolbar action is also a
   `commandRegistry` entry reachable via ⌘K; shortcut map:

   | Shortcut | Action | Status |
   |---|---|---|
   | ⌘K | Command palette | ✅ |
   | type a symbol | Opens SymbolSearch pre-filled | ✅ |
   | F11 | Fullscreen toggle | ⛔ F1 |
   | ⌥S | Snapshot to PNG | ⛔ F1 |
   | ⌥A | Quick alert (context menu too) | ⛔ B2 |

**Done when:** compare, snapshot, and fullscreen buttons ship and work on real
data; every toolbar control has a palette twin; a panel can add a toolbar
button through `toolbarRegistry` with zero `TopToolbar.tsx` changes.
