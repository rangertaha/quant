# Top toolbar — every control

> Mirrors TV docs: **UI Elements → Top Toolbar** (+ Symbol Search, Resolution,
> Snapshots, Save/Load, `createButton`).

![Top toolbar wireframe](top-toolbar.svg)

## TV feature surface

| Control | What it does |
|---|---|
| Symbol search | Symbol dialog; typing on the chart opens it pre-filled |
| Compare / add symbol | Overlay another symbol (percent / price / new pane) |
| Interval | Interval menu with favorites and custom intervals |
| Chart type | Bars / candles / area / … menu, favoritable |
| Indicators | Indicators & metrics dialog |
| Indicator templates | Save / apply named study sets |
| Undo / redo | `header_undo_redo` buttons + `widget.undo()/redo()` |
| Alert · Replay | Create an alert; enter bar replay |
| Multi-layout | Grid preset picker → [multi-chart-layouts.md](multi-chart-layouts.md) |
| Save / load | Layout document menu (`header_saveload`) |
| Quick search | Command search across all chart actions |
| Settings · fullscreen · snapshot | Properties dialog · window toggle · image menu |
| Custom buttons | `createButton()` / `createDropdown()` — embedder controls |

**Symbol Search dialog** — facets by *symbol type* and *exchange*, fed by
`DatafeedConfiguration.symbols_types` / `exchanges` (our `GET /config`,
[02-datafeed](../02-datafeed/README.md)); symbol + exchange logo featuresets;
request debounce (`symbol_search_request_delay`); futures grouped by root
(`ABC2024`/`ABC2025` under `ABC`). With `show_spread_operators` the box accepts
**spread / arithmetic expressions** — `AAPL-TSLA`, `AAPL/GOOG`, `2*MSFT+AAPL`
— which the *server* must resolve into a computed bar series.

Each result row is a `SearchSymbolResultItem` — the type our `GET /search`
response should grow into:

| Field | Type | Req | Notes |
|---|---|---|---|
| `symbol` | string | ✓ | short display name |
| `description` | string | ✓ | instrument description |
| `exchange` | string | ✓ | display exchange/venue name |
| `type` | string | ✓ | facet key — `stock` / `futures` / `forex` / `crypto` / `index` … |
| `ticker` | string | opt | the id actually requested from the datafeed; defaults to `symbol` |
| `logo_urls` | `[string]` \| `[string, string]` | opt | one logo, or two overlapping circles (forex pairs); gated by `show_symbol_logos` |
| `exchange_logo` | string (URL) | opt | gated by `show_exchange_logos` |

Two hooks wrap the dialog: `symbol_search_request_delay` (ms of keystroke
debounce before the search request fires) and
`symbol_search_complete(symbol, searchResultItem?) →
Promise<SymbolSearchCompleteData { symbol, name }>` — a final normalization
step between "what the user picked" and "what the datafeed is asked for"
(`symbol`) plus the human-friendly name shown in the legend (`name`).

**Interval menu** — units: ticks `xT`, seconds `xS`, minutes `x` (hours as
minutes: `60`, `120`), days `xD`, weeks `xW`, months `xM` (years = `12M`).
Availability is data-driven: `DatafeedConfiguration.supported_resolutions`
globally, `LibrarySymbolInfo.supported_resolutions` + `has_seconds` /
`has_ticks` / `seconds_multipliers` / `daily_multipliers` per symbol —
unsupported entries render disabled. Starred favorites pin onto the toolbar
(`favorites.intervals`); `custom_resolutions` adds a type-your-own dialog
(`2h`, `45`, `3D` …) whose results are also favoritable.

**Range bar (`time_frames`)** — the bottom-left range buttons are pure config:
an array of `TimeFrameItem`s, each

```ts
{ text: "<n><y|m|d>",       // lookback span: "3y", "1m", "5d"
  resolution: ResolutionString, // bar size the chart switches to, e.g. "1W"
  title?: string,           // button label; generated from text if omitted
  description?: string }    // tooltip; falls back to title
```

Clicking a button sets *both* the visible span (`text`) and the resolution —
e.g. `{ text: "3y", resolution: "1W", title: "3yr", description: "3 Years" }`.

**Chart type menu** — favorites via `favorites.chartTypes`
(`["Candles","Area","Heiken Ashi",…]`) pinned as toolbar icons.

**Indicators dialog** — text search, star-favorites (`favorites.indicators`),
category tabs; visibility filtered by `studies_access`, count capped by
`study_count_limit`.

**Snapshot menu** — client side: *Download image*, *Copy image*
(`takeClientScreenshot()` → canvas; `hideStudiesFromLegend` option). Server
side: *Copy link*, *Open in new tab*, *Tweet image* POST the PNG to the
embedder's `snapshot_url` and get a public URL back. `snapshot_trading_drawings`
includes orders/positions.

**Formatting extension points (`custom_formatters`)** — one constructor
object overrides number/date rendering shell-wide:

| Hook | Signature | Formats |
|---|---|---|
| `dateFormatter` | `CustomFormatter` | date shown over the time scale on hover |
| `timeFormatter` | `CustomFormatter` | bottom-toolbar clock (time-zone row) |
| `tickMarkFormatter` | `(date: Date, type: TickMarkType) → string` — **UTC in**, not local | time-axis tick labels |
| `priceFormatterFactory` | `(symbolInfo, minTick) → ISymbolValueFormatter \| null` | price scale **and** watchlist/details numbers |
| `studyFormatterFactory` | `CustomStudyFormatterFactory` | custom-study plot values |

`ISymbolValueFormatter` is the per-symbol number formatter behind the factory:
`format(price, options?)` (sign handling), `formatChange(current, prev,
options?)`, and `parse(value)` returning a success-or-error result — i.e. it
formats *and* validates user-typed prices (order tickets, alert levels).

## Our state

| Control | Status | Where |
|---|---|---|
| Symbol button → SymbolSearch (`GET /search`) | 🟡 flat list; no type/exchange facets, no logos, no spreads — `/search` rows are `SymbolEntry { symbol, venue, timeframes }` only, none of the other `SearchSymbolResultItem` fields; debounce exists (no config knob) | `tv/TopToolbar.tsx` · `tv/SymbolSearch.tsx` · `lib/api.ts` |
| Interval menu | 🟡 fixed list; no favorites, no custom dialog, no per-symbol gating | `tv/TopToolbar.tsx` |
| Range bar | 🟡 works, but presets are a hardcoded `RANGES` array, not config | `tv/RangeBar.tsx` |
| Number/date formatting | 🟡 ad-hoc `toFixed(2)` / locale calls scattered per component; no formatter module, floats only | `Watchlist.tsx` · `tv/DataWindowPanel.tsx` · … |
| Chart type menu (`chartTypeRegistry`) | 🟡 no favorites | `tv/TopToolbar.tsx` |
| Indicators menu (`indicatorRegistry`) | 🟡 search ✅; no favorites/categories | `tv/IndicatorMenu.tsx` |
| Layout menu (grid presets) | ✅ | `tv/LayoutMenu.tsx` |
| Settings | ✅ | `tv/ChartSettingsModal.tsx` |
| Quick search ≡ CommandPalette (⌘K) | ✅ | `tv/CommandPalette.tsx` |
| Replay | ✅ | `tv/ReplayBar.tsx` |
| Undo / redo | ⛔ no history stack anywhere | lands with **F4** machinery (see below) |
| Compare / add symbol | ⛔ | milestone **F5** |
| Snapshot / screenshot export | ⛔ | milestone **F1** |
| Fullscreen | ⛔ | milestone **F1** |
| Custom buttons | ⛔ | `toolbarRegistry`, see [01-widget/customization.md](../01-widget/customization.md) |

Covered elsewhere: alert creation → [08-trading](../08-trading/README.md) (B2);
indicator templates → [04-indicators](../04-indicators/README.md) (F2);
save/load menu → [07-storage](../07-storage/README.md) (F1/B3).

## Plan

1. **Symbol search dialog** — add type + exchange facet chips fed by
   `GET /config` (02-datafeed); recent-symbols row from localStorage; debounce
   input. **`GET /search` schema addition**: grow `SymbolEntry` toward
   `SearchSymbolResultItem` — add `description`, `type` (the facet key),
   `exchange` (display venue), optional `ticker` and `logo_urls` /
   `exchange_logo` — fields the venue catalogue actually has; omitted
   otherwise, never invented. Facet chips then filter on the server-sent
   `type`/`exchange` instead of the client-side `groupFor()` heuristic in
   `lib/watchGroups.ts`. A `symbolSearchComplete` hook slot in `AppConfig`
   (TV's `symbol_search_complete`) normalizes picked → requested symbol.
   **Spread/arithmetic expressions are deferred**: they are a
   *computed-series* backend feature (evaluate `AAPL/GOOG` over aligned bars —
   a natural DataFusion query), not a UI toggle; tracked with the F6/compare
   family, not here.
2. **Interval favorites + custom dialog** — star toggle in the menu persists
   `favorites.intervals` into the layout/user-settings doc (F1); starred
   intervals render as toolbar pills; a "custom…" entry parses `xT/xS/x/xh/xD/
   xW/xM`; per-symbol gating disables entries the venue can't serve (RangeBar
   already consumes resolution rules).
3. **Chart-style + indicator favorites** — same star model on
   `chartTypeRegistry` / `indicatorRegistry` entries; favorites are registry
   metadata + one persisted list each, no new components.
4. **Compare** (F5) — compare menu mirroring `IndicatorMenu`: pick a symbol via
   `SymbolSearch`, fetch bars, render normalized (% / price) series; listed in
   legend + object tree, removable like an indicator.
5. **Snapshot** (F1) — lightweight-charts `takeScreenshot()` composited with
   the drawings overlay onto one canvas → **PNG download + copy-image**
   (Clipboard API) now; *copy-link* needs a server image store → deferred until
   after B3. Toolbar camera button + `commandRegistry` entry.
6. **Fullscreen** (F1) — Tauri `setFullscreen` toggle: toolbar button, `F11`,
   palette command.
7. **Undo / redo** — TV ships `header_undo_redo`; we have no equivalent. The
   command/undo stack is built once in **F4** (drawing machinery needs it
   first); the toolbar buttons + ⌘Z/⇧⌘Z + palette entries land here when F4's
   stack exists. Scope: drawing + indicator + pane-state mutations.
8. **Custom buttons** — `toolbarRegistry` with named slots (`left`, `right`):
   panels / bots / plugins register a button or menu without touching
   `TopToolbar.tsx` (TV's `createButton()`/`createDropdown()` as a registry).
9. **Range-bar config** — replace `RangeBar.tsx`'s hardcoded `RANGES` with
   `AppConfig.rangeBar: TimeFrameItem[]`-shaped entries (`text` / `resolution`
   / `title` / `description`, 01-widget configuration doc): each button sets
   span *and* resolution like TV, the tooltip comes from `description`, and
   embedding surfaces (Tauri windows, future panels) can supply their own set
   without touching the component.
10. **Formatting module** — one `lib/format.ts` mirroring `custom_formatters`:
   `dateFormatter` / `timeFormatter` / `tickMarkFormatter` (UTC-in, feeding
   lightweight-charts' `localization.timeFormatter` / `tickMarkFormatter`)
   plus a `priceFormatterFactory(symbolInfo, minTick)` returning an
   `ISymbolValueFormatter` (`format` / `formatChange` / `parse`) consumed by
   the price scale, watchlist, details, data window, and later order tickets.
   **Decimal-aware by design**: the factory formats from the server's decimal
   strings / `pricescale`-`minmove` rules, not from `f64` round-trips — the
   exact-price principle (Parquet Decimal128 migration, task #36) reaches the
   screen through this one seam. `parse` is the validation path for typed
   prices (alerts B2, tickets 08-trading).
11. **Shortcuts + palette equivalence** — every toolbar action is also a
   `commandRegistry` entry reachable via ⌘K:

   | Shortcut | Action | Status |
   |---|---|---|
   | ⌘K | Command palette | ✅ |
   | type a symbol | Opens SymbolSearch pre-filled | ✅ |
   | ⌘Z / ⇧⌘Z | Undo / redo | ⛔ F4 |
   | F11 | Fullscreen toggle | ⛔ F1 |
   | ⌥S | Snapshot to PNG | ⛔ F1 |
   | ⌥A | Quick alert (context menu too) | ⛔ B2 |

**Done when:** symbol search has type/exchange facets + recents driven by
server-sent `SearchSymbolResultItem` fields (facets no longer client-guessed);
interval, chart-type, and indicator favorites persist and pin to the toolbar;
the range bar renders from `AppConfig.rangeBar` `TimeFrameItem` data; every
on-screen price goes through `lib/format.ts`'s decimal-aware
`ISymbolValueFormatter` (no bare `toFixed` on prices); compare, snapshot
(download + copy-image), and fullscreen ship on real data; undo/redo works
over F4's stack with toolbar + shortcut + palette entry points; every toolbar
control has a palette twin; a panel can add a toolbar button through
`toolbarRegistry` with zero `TopToolbar.tsx` changes.
