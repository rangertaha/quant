# Detached windows — panels (and charts) as OS windows

> Beyond-TV feature. The TV **web library** only offers `order_panel_undock`
> (the order panel floats *inside the page*); real multi-monitor windows are a
> TradingView **Desktop** feature outside the library. We ship a desktop app,
> so we can do what their desktop does — with the library-style shell.

![Detached windows wireframe](detached-windows.svg)

## TV feature surface

| TV concept | What it does |
|---|---|
| `order_panel_undock` featureset | Undocks the Order Ticket into a floating in-page overlay |
| `watchlist_cross_tab_sync` | Syncs watchlist state across browser tabs via `BroadcastChannel` |
| TradingView Desktop windows | True OS windows per chart/panel, multi-monitor (not part of the library) |

## Our state

| Piece | Status | Where |
|---|---|---|
| Panels are self-contained registry entries (render from `quant serve`, no shell props) | ✅ | `lib/panelRegistry.tsx` |
| Multi-window shell | ⛔ | single Tauri window today |
| Cross-window state transport | ⛔ | event bus (01-widget) is in-process only |
| Detached-window persistence | ⛔ | `LayoutDoc.windows[]` — schema reserved in [07-storage](../07-storage/layouts-api.md) |

## Design

1. **`PanelHost` route** — the same bundle, parameterized:
   `index.html?window=panel&panel=<PanelId>&pin=<symbol?>` renders exactly one
   registry panel (or `?window=chart&pane=<n>` for a full `ChartPane`). No new
   components — the registry entry *is* the window content. Works identically
   under plain `window.open` in browser dev.
2. **Window management (Tauri)** — a small `lib/windows.ts`:
   `detachPanel(panelId, opts)` creates a `WebviewWindow` with the route,
   `attachPanel` closes it and restores the dock slot. Detach affordances:
   panel-header button, panel context menu, and a palette command per panel
   ("Detach Watchlist").
3. **Transport** — two layers, each doing what it's good at:
   - **`BroadcastChannel`** carries the app events (`symbol-changed`,
     `interval-changed`, `theme-changed`, `layout-changed`) — all webviews
     share the origin, and it degrades gracefully in browser dev. The
     01-widget event bus gains a `broadcast: true` flag per event type;
     TV's own `watchlist_cross_tab_sync` uses the same primitive.
   - **Tauri events/API** for window lifecycle only: create, focus, bounds,
     monitor placement, close-notification back to the shell.
   - Server data needs no transport at all — every detached panel talks to
     `quant serve` (HTTP + SSE) directly, same as when docked.
4. **Context: follow vs pin** — a detached window defaults to **follow**
   (tracks the main window's active symbol/interval via broadcast); a **pin**
   toggle freezes it to a fixed symbol (`?pin=BTC-USD`) — the multi-monitor
   watchlist/DOM/alerts use-case. Pinned state shows in the window title.
5. **Persistence** — `LayoutDoc.windows[]`:
   `{ kind: 'panel'|'chart', id: PanelId|paneIndex, bounds, monitor,
   pinnedSymbol? }`. Saved on move/close (debounced through the dirty-tracking
   rules in 07-storage), reopened on layout restore. A missing monitor at
   restore falls back to the primary display.
6. **Chart windows** — a detached `ChartPane` joins link groups exactly like a
   docked pane ([multi-chart-layouts.md](multi-chart-layouts.md)); the sync
   flags ride the same `BroadcastChannel`. This is true multi-monitor
   multi-chart — past TV's web library entirely.

## Constraints (accepted)

- Detaching **re-mounts** the panel in a fresh webview — transient component
  state resets. Anything worth keeping must live in the layout document or a
  store, which the architecture already requires.
- A lightweight-charts instance cannot span windows: the unit of detachment is
  a whole pane/panel, never half of one.
- Theme changes broadcast like any other event; a new window reads the current
  theme from `AppConfig` at boot so it never flashes the wrong palette.

## Plan

1. `PanelHost` route + `lib/windows.ts` (`detachPanel`/`attachPanel`,
   Tauri `WebviewWindow` wrapper with browser `window.open` fallback).
2. `broadcast: true` events on the 01-widget bus over `BroadcastChannel`.
3. Detach affordances (panel header · context menu · palette commands).
4. Follow/pin toggle + window-title symbol.
5. `LayoutDoc.windows[]` save/restore (07-storage).
6. Detached `ChartPane` + link-group membership (with F5's sync work).

Lands with **F5** (shares the broadcast/sync layer). Steps 1–3 are
independently shippable before sync exists — a detached panel that only
follows the active symbol is already useful.

**Done when:** any registered panel detaches to an OS window, follows or pins,
survives app restart via the layout document, and a detached chart pane keeps
its link-group sync; closing the app closes and records all children.
