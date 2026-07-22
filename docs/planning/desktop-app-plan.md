# Quant Desktop App - Plan

A living plan for the Tauri desktop app (`src-tauri/` + `ui/`). Every feature the
user requests is captured here. Each item records **frontend status**, the
**backend (`quant serve`) status**, and what's needed to finish.

> Architecture (decided): Tauri v2 shell, React + TypeScript + Vite frontend, a
> **pure HTTP client** to `quant serve`. API calls route through
> `@tauri-apps/plugin-http` (no CORS needed). The app can only surface what the
> REST API exposes — several requested features therefore require **new backend
> endpoints** before the UI can be real.

Legend: ✅ done · 🟡 partial · 🔷 frontend-ready, backend missing · ⛔ blocked (backend greenfield)

---

## 0. Foundation — ✅ built
- Tauri v2 shell (`src-tauri/`), identifier `com.rangertaha.quant-terminal`, 1440×900.
- `tauri-plugin-http` wired; capability scope allows localhost + https.
- React+TS+Vite in `ui/`; `lightweight-charts` v5, `@tauri-apps/api`, `@tauri-apps/plugin-http`.
- Typed API client (`ui/src/lib/api.ts`), connection settings (URL + bearer token) persisted locally.
- Polling hook; three-column terminal layout; dark theme.

## 1. TradingView-style charting — 🟡
**Requested:** "all the features of a TradingView app"; **look like
tradingview.com/chart and have all the same features**, plus our custom features.

> Reality check: the tradingview.com/chart page is a multi-year commercial
> product (Pine Script editor, hundreds of indicators, ~40 drawing tools, alerts
> engine, screener, multi-chart layouts, news, replay). We can match the **look**
> (left tool rail, top toolbar with symbol search/timeframe/chart-type/indicators,
> right watchlist+details panel, bottom tabs) and an **expanding subset** of
> features using `lightweight-charts`, but "all the same features" is a long
> roadmap, not a single build. Tracked incrementally below.

### 1a. Match the TradingView chart *layout/look* (near-term)
Done: left tool rail, top toolbar (symbol search/tf/chart-type/indicators), right
tabbed panel, bottom tabs, dark theme, **on-chart OHLC legend** (follows crosshair),
**bottom timeframe-range bar** (1D…All, wired to /bars `from`), **grouped watchlist**
(CRYPTO/STOCKS/INDICES/FX sections via `watchGroups.ts` registry, collapsible, with
Last/Chg/Chg% columns fed by `useQuotes` daily-bar quotes), **far-right icon strip**
(`RightRail` registry — icons drive the controlled right-panel tab; alerts/calendar/
news dimmed as "soon"), **details card polish** (big last price, ▲/▼ change chip,
day-range meter, O/H/L/C/Vol grid). §1a layout/look **complete**.
Original plan:
- Left vertical drawing-tool rail; top toolbar (symbol search modal, timeframe
  dropdown, chart-type toggle cand/line/area/bars, indicators button, settings,
  fullscreen); right panel with tabbed Watchlist / Details / (custom) Bots;
  bottom tab bar (custom: Runs / Jobs / Pine-equivalent = rhai). Dark TV theme.
### 1b. TradingView chart *features* (incremental backlog)
- ✅ Candlestick + volume from `GET /bars`; crosshair, zoom/pan, fit-content.
- ✅ Symbol input, venue picker, timeframe switcher (1m–1d), watchlist.
- ✅ SMA/EMA overlays (client-side, display-only — see parity note).
- ⛔/backlog toward full TradingView surface:
  - Drawing tools (trendlines, fib, rectangles, text).
  - Full indicator library + indicator settings dialogs; multi-pane (RSI/MACD sub-charts).
  - Multiple chart layouts / grid; saved templates & workspaces.
  - ✅ **Price alerts** (crossing + desktop notification) — `alerts.ts` (`useAlerts`
    + localStorage), `AlertsPanel` (registered right-slot panel, far-right rail icon
    now live). Alerts fire on a genuine *crossing* (tracks previous price) against
    the active symbol's bar close and every watchlist quote; triggered state
    persists. Indicator-crossing alerts + bar replay remain backlog.
  - Real-time streaming updates: 🟡 **live-run SSE wired** — `useEventStream`
    subscribes to `/events` (native EventSource; server now sends CORS on that
    public route since the Tauri HTTP plugin can't stream) and refetches runs/jobs
    on each ping. Bars/quotes/fills still poll; a `/bars` or trade WS is the next
    step for true tick streaming.
  - ✅ **Indicator parity endpoint:** `GET /indicators` (kinds) + `GET /indicators/{kind}`
    (series) compute via the SAME `udwf::registry()` incremental code the engine and SQL
    window functions use, over the SAME bars `/bars` returns — so a server-backed overlay
    can't drift from the engine. Client methods `indicators()`/`indicator()` added; a
    value-level test asserts the endpoint matches the engine bar-for-bar. Chart still
    defaults to the JS overlays for zero-latency redraw; switching them to the endpoint is
    a follow-up (fetch on symbol/tf change, cache).

## 2. Secrets management — ✅ (real API)
**Requested:** manage secrets.
- ✅ `SecretsPanel` (Settings → Secrets): list (`GET /secrets`), set (`POST /secrets`),
  delete (`DELETE /secrets/{name}`), test (`POST /secrets/{name}/test`).
- ✅ Values are write-only; UI shows name + `sha256:` fingerprint only, never material.
- Backend note: secrets are **in-memory only** today (lost on restart; no keyring,
  no file load in `serve`). Persistence is roadmap M9.

## 3. Plugin configuration — 🟡 MVP landed (schema + conf.d + endpoints + UI)
**Done this pass:** `src/server/plugins.rs` — `FieldSpec`/`PluginKind`/`PluginDescriptor`,
hand-written `registry()` (coinbase, kraken, webhook), `validate()` (unknown/type/enum
→ `PLUGIN.UNKNOWN_FIELD`/`PLUGIN.BAD_CONFIG`), `PluginStore` reading/writing
`conf.d/<name>.toml`, secret fields bound by name (values never leave `SecretStore`).
Endpoints: `GET /plugins`, `GET /plugins/{name}`, `PUT /plugins/{name}/config` (auth;
bad field/type = 400; `PLUGIN.NOT_FOUND` = 404). `config_dir` added to `AppState`.
Frontend `PluginsPanel` now drives the real contract (enable toggle, typed field
editors, secret-name binding). Unit + endpoint tests green (incl. "never leaks secret values").
**Deferred:** startup fail-fast load/validate-all, precedence chain, config.toml
sections, connectivity health, migration, CLI `config`/`plugin` verbs, platform
config-dir separation (conf.d currently under data_dir), constructing live plugins
from the resolved config (today it's config storage + schema, not yet wired into
plugin construction), registering `PLUGIN.*` in status-codes.md.

## 3-old. Plugin configuration — original gap analysis
**Requested:** every plugin (venues, signal sources, notifiers, strategies,
indicators, …) is configured with **defaults from the config file** and
**overridable via the API**; both config **and** secrets; managed in app Settings.
- ✅ Frontend: `PluginsPanel` (Settings → Plugins) targets a proposed contract —
  `GET /plugins`, `PUT /plugins/{name}/config`. Renders per-plugin field editors
  (string/number/boolean/enum/secret); secret-typed fields bind to the Secrets store
  by name. Degrades to an honest "not exposed yet" message until the server ships it.
- ⛔ Backend (all greenfield — confirmed by codebase mapping):
  - No app-level `Config` struct / config-file loader. `docs/config.md` documents
    `config.toml` + `conf.d/*.toml` plugin drop-ins with `[plugin]/[config]/[secrets]`
    tables and flag>env>user>system>default precedence — **none implemented.** Only
    two explicitly-named signal-source TOML files are parsed on the CLI today.
  - No unified plugin registry / capability model. Registration is hand-written
    tables per type (`for_venue` match, `BrokerRouter::register`, `build_job` match,
    `udwf::registry()`), with no config-field schema (`FieldSpec`).
  - No config endpoints. Need `GET /plugins` (list + effective config, defaults from
    file, health), `GET/PUT /plugins/{name}/config`, plus persistence and a
    re-resolve/rebuild path (plugins are built once at startup from CLI args today).
  - Secret-name binding (`[secrets] field = "name.key"` → resolve from `SecretStore`
    at construction) is documented but unwritten; only `CoinbaseBroker::Credentials`
    is shaped to receive `Secret`s.

## 5. Customizable theme — done
`ui/src/lib/themes.ts` theme registry (TradingView Dark, Midnight, Matrix, Light) —
a theme is a set of CSS custom properties; adding one = one entry. `useTheme()`
applies the palette to `:root` (all `var(--x)` update live) and returns it so the
chart canvas recolors too (background/grid/axes/candles/volume/drawings react to
theme changes). Settings -> Appearance: pick a preset, customize individual swatches
(bg/panel/border/text/accent/up/down) with color pickers, persisted locally. All app
CSS migrated off hardcoded hex onto the variable palette.

## 6. Native desktop-shell features — ✅ (this pass)
**Requested:** native Tauri-shell integration, distinct from the web-app
feature surface above (§1–5) — things that only make sense because this is a
real OS-level app, not a browser tab.
- ✅ **System tray** — `src-tauri/src/lib.rs::build_tray`: tray icon (app's
  default window icon), left-click shows+focuses the main window, right-click
  context menu (Show/Hide/Quit). `tauri` crate's `tray-icon` feature enabled.
- ✅ **Native app menu** — File (Export Layout…, Import Layout…, Quit) / View
  (Toggle Fullscreen, Reload) / Help (About Quant Terminal, Check for
  Updates…). Quit/Reload/Fullscreen are handled natively (no frontend
  round-trip); Export/Import/Check-updates emit a `menu://*` event the
  frontend subscribes to (`ui/src/lib/nativeMenu.ts`) since they need React
  state (the open layout document, the update flow).
- ✅ **Single-instance lock** — `tauri-plugin-single-instance`, registered
  first per the plugin's own requirement; a second launch focuses the
  existing window instead of opening a duplicate.
- ✅ **Native OS notifications** — `tauri-plugin-notification` +
  `ui/src/lib/nativeNotify.ts`; price alerts (`alerts.ts`) now route through
  the native notification center in the desktop build, falling back to the
  browser Notification API in plain-browser dev/deploy.
- ✅ **Native file dialogs for layout import/export** — `tauri-plugin-dialog`
  + `tauri-plugin-fs` + `ui/src/lib/layoutIO.ts`; "Export Layout…"/"Import
  Layout…" in the Layout menu and the File native menu. Native save/open
  dialog + filesystem write/read in the desktop build; Blob download / file
  `<input>` in the browser build. Imported JSON is validated through the same
  `isLayoutDoc` guard the store's own load path uses, so a malformed file
  can't corrupt the workspace.
- 🟡 **Auto-updater (scaffolded, not configured)** — `tauri-plugin-updater` +
  `tauri-plugin-process` registered; `ui/src/lib/updater.ts` +
  Settings → About "Check for Updates" / "Install & Restart". Deliberately
  **not** wired to a real signing key or release endpoint — see
  `docs/desktop-updater-setup.md` for the (user-run) setup steps. Until then
  the check surfaces whatever error the plugin throws verbatim, rather than
  guessing "not configured" (a loop-pass finding: pattern-matching the error
  text risked misreporting a real network/DNS failure the same way).
- Capabilities updated (`src-tauri/capabilities/default.json`):
  `notification:default`, `dialog:default`, `updater:default`,
  `process:default`, `fs:allow-read-text-file`/`fs:allow-write-text-file`
  scoped to `**` (unrestricted path) — narrowed to only these two text-file
  operations, nothing else in `fs:*`. A loop-pass finding caught an earlier
  `$HOME/**` scope silently failing Export/Import for any path the native
  save/open dialog let the user pick outside the home directory (a mounted
  drive, `/media`, another OS drive letter); the OS dialog is itself the
  access control here (the app never guesses a path — the user explicitly
  picked it), so scope-restricting on top of that only broke legitimate
  choices without adding real protection.
- Verified: `cargo build` + `cargo clippy --all-targets` clean against the
  real `tauri`/plugin crates (2.9.5+ resolved to 2.11.5); frontend gate green
  (tsc, 142/142 vitest, build, lint unchanged at 3 pre-existing warnings).
  **Tauri-native pieces specifically (tray icon, native menu, native file
  dialogs) still not verified interactively** — this sandbox has no display
  server for the packaged desktop binary. Needs a manual pass on an actual
  desktop before calling those fully done.
- **Live browser-UI verification (2026-07-22):** once a Chrome session
  connected mid-loop, drove the plain-browser dev build (`npm run dev` + the
  vite proxy) against a real `quant serve` instance with real BTC-USD data.
  Confirmed live: drawing-lock gating survives click+keyboard-delete while
  locked and correctly resumes when unlocked; the replay cursor resets on a
  symbol switch (verified via the toolbar button's DOM class, not just
  eyeballing); the context-menu price-in-lower-pane fix (right-clicking an
  RSI pane correctly omits "Create alert"/"Copy price"); Renko renders
  correctly with a live feed; a draft alert note survives a right-dock tab
  switch (the keep-mounted fix). This same live session is what surfaced the
  tab-strip overflow bug below — a class of bug pure code review can't catch,
  since it only manifests through actual DOM layout measurement.
- **Found live, fixed (2026-07-22):** the right-dock's tab strip (`Watchlist/
  Details/Data Window/Objects/Alerts/Trade/Bots` — 7 labels) is wider than
  its ~300px panel with no `overflow-x` boundary anywhere in the ancestor
  chain, so the overflow silently leaked all the way to the document root
  (`#root`), which is horizontally scrollable by default. Any horizontal
  scroll of the page — reproduced via clicking "Save & sign in" in Settings,
  but a real user could trigger the identical thing via Tab-key focus
  navigation through the tab buttons — shifted the entire fixed-width app
  layout and pushed the left toolbar/drawing rail off-screen (elements still
  fully "visible" per computed style, just positioned outside the viewport).
  Pre-existing, not introduced by this session's Tabs.tsx keep-mounted
  change. Fixed with three layered containment rules (`.tab-strip` scrolls
  within itself, `.tabs-container` gets `min-width: 0`, `.tv-right` gets
  `overflow-x: hidden` as a hard boundary) so this can't recur as more tabs
  are added later.

## X. Cross-cutting: highly modular, extensible architecture (directive)
Every feature axis should be a **registry** — adding a capability = adding one entry,
mirroring the backend (`udwf::registry()`, `server::plugins::registry()`). Targets:
- **Indicator registry** (frontend) — `IndicatorDef {id,label,pane,params,compute}`; chart +
  menu render from it. ✅ landing this pass. Adding an indicator = one entry.
- **Panel registry** — tabbed panels (Watchlist/Details/Bots/Runs/Jobs/Rhai) register with
  metadata; layout renders from the list. ✅ `panelRegistry.tsx`: `PanelDef {id,slot,label,
  order,render(ctx)}` + `panelsForSlot()`; App builds a `PanelContext` bag and both right &
  bottom docks render from the registry. Adding a panel = one entry, no App.tsx change.
- **Drawing-tool registry** — tools declare id/glyph/behavior. ✅ `drawToolRegistry.ts`:
  `DrawToolDef {id,glyph,title,order,ready,place,clears,crosshair}`; `ToolRail` renders
  from it and `Chart` reads behavior from it (`place:'hline'` → click-to-draw, `clears`
  → wipe drawings, `crosshair` → magnet/normal mode). Adding a tool = one entry.
- **Chart-type registry** ✅ `chartTypeRegistry.ts`: `ChartTypeDef {id,glyph,title,order,
  addTo(chart,palette),toData(bars),onData?}`; each def owns its own bar→series transform
  (`toData`) — OHLC passthrough, close-only value, or a rewrite like Heikin Ashi — so the old
  `shape:'ohlc'|'value'` flag is gone. `TopToolbar` renders the switch from it and `Chart`
  builds the main series from it. 10 types (candles, hollow, heikin, bars, high-low, line,
  step, area, baseline, columns). Adding a chart type = one entry. **command/action
  registry** driven by server `/bots/{n}/actions` — the Rhai panel already renders action
  buttons dynamically from that endpoint.
- Backend already registry-based; keep new plugin kinds/venues/indicators additive.

All frontend modularity registries are now in place: indicator, panel, drawing-tool, chart-type.

## 4. Bot management — 🟡 state ✅ · source view+edit ✅ · custom actions ✅ · hot-reload ✅ (slices 1–2)
**Slice 1:** `Strategy::source()/actions()/run_action()` (defaults for Rust bots);
`RhaiBot` retains source + captures `fn action_*` at compile; `Supervisor::run_action`;
endpoints `GET /bots/{name}/source`, `GET /bots/{name}/actions`,
`POST /bots/{name}/actions/{action}` (sandboxed — actions return values, cannot place
orders). Frontend Rhai tab loads source + runs actions.
**Slice 2 (this pass):** `PUT /bots/{name}/source` → `Supervisor::reload_bot` →
`BotHandle::reload_source` → `RhaiBot::reload`. A reload recompiles/validates exactly as
deploy (broken edit rejected, running script untouched), swaps decision logic in place
**preserving position/state**, and **refuses** a changed instrument or signal contract
(`SCRIPT.RELOAD_CONTRACT_CHANGED` — those are wired into the SignalRegistry at deploy) and
a compiled-in Rust bot (`SCRIPT.NOT_SCRIPTED`). Target memo reset so the first post-reload
bar re-evaluates. Frontend Rhai tab: editable textarea + "Save & reload" (dirty-tracked);
domain-no surfaced inline. Codes catalogued; routes documented. 388 lib tests green.
**Deferred (slice 3):** action arguments; host-fn effect channel if actions must mutate
trading state; in-app CodeMirror editor with syntax highlighting.

## 4-old. Bot management — original gap analysis
**Requested:** manage bots, change state, **edit code**, **add registered actions**,
**execute custom registered actions** — custom actions are registered from rhai
scripts and show up in the App UI.
- ✅ View bots (`GET /bots`): name, instrument, state, sleeve, position, target.
- ✅ Change state via `POST /commands`: pause / resume / flatten / kill / release,
  with target selector, reason, dry-run (`OrderPanel`).
- ⛔ Edit code (rhai bot source):
  - Bots load from `--bot name=path:sleeve` files at startup. No endpoint to read or
    write a bot's script. Need `GET/PUT /bots/{name}/source`, validation/compile
    (`RhaiBot::compile`), and hot-reload/restart of the bot.
  - Frontend TODO: in-app code editor (e.g. CodeMirror) with compile/validate.
- ⛔ Custom registered actions from rhai:
  - No "registered action" concept exists in the rhai host or the API. Need: a way
    for a rhai script to register named actions (with param specs); the server to
    enumerate them (`GET /bots/{name}/actions` or `GET /actions`) and execute them
    (`POST /actions/{id}` / `POST /bots/{name}/actions/{action}`); results surfaced.
  - Frontend TODO: render registered actions as buttons/forms in the bot panel;
    execute and show results. (Same forward-compatible pattern as PluginsPanel.)

---

## Backend work queue (the actual bottleneck)
The desktop app is a client; these unlock the requested features. Rough order:
1. **Config layer**: `Config` struct + loader, platform config dir, `conf.d` scan,
   precedence/merge (realize `docs/config.md`).
2. **Plugin registry + schema**: uniform enumeration of plugins and their config
   fields; secret-ref binding into `SecretStore`.
3. **Plugin config endpoints**: `GET /plugins`, `GET/PUT /plugins/{name}/config` (+persist).
4. **Bot source endpoints**: `GET/PUT /bots/{name}/source` (+compile/reload).
5. **Custom actions**: rhai registration API + `GET`/`POST` action endpoints.
6. **Live feed**: WS/SSE for streaming bars/quotes/fills (replaces polling).
7. **Indicator parity endpoint**: `GET /indicators` backed by `udwf`.
8. **Secret persistence / keyring** (roadmap M9).

## Plugin-config backend — implementation plan (in progress)
Realizes `docs/config.md` §"Plugin config" + `docs/extending.md` `FieldSpec`.
- **Phase 1 — schema + registry:** `FieldSpec{key,type,required,default,options,secret,help}`,
  `PluginKind`, `PluginDescriptor{name,kind,fields}`, hand-written `registry()` (matches
  `udwf::registry()` convention; extending.md confirms hand-written, not `inventory`).
  Seed: coinbase (DataSource+Broker), kraken (DataSource), http/ws signal source, webhook notifier.
  Validation → error codes `PLUGIN.UNKNOWN_FIELD`, `PLUGIN.BAD_CONFIG`, `PLUGIN.MISSING_REQUIRED`.
- **Phase 2 — config store:** resolve config dir via `directories`; read `conf.d/<name>.toml`
  (`[plugin] enabled`, `[config]`, `[secrets]`); effective = FieldSpec defaults ⊕ file. API
  overrides persist back to conf.d. Secret fields resolve by name from `SecretStore`.
- **Phase 3 — endpoints:** `GET /plugins`, `GET /plugins/{name}`, `PUT /plugins/{name}/config`
  (auth; validate; never accept/return secret values — those stay on `/secrets`).
- **Phase 4 — frontend:** light up `PluginsPanel` against the real contract.
- **Phase 5 — rigor:** unit tests, register `PLUGIN.*` in status-codes.md, update doc status banners; `make check` green.
Deferred from config.md for now: full precedence chain, config.toml sections, migration, CLI `config`/`plugin` verbs, connectivity-health probes.

## Open decisions
- Build the backend features (Rust) as part of this effort, or keep the app as a
  thin client and land endpoints separately? (Most §3/§4 items are backend-first.)
- How much of the full TradingView surface (§1 backlog) to pursue vs. a focused
  trading terminal.

---

## TradingView reverse-engineering (2026-07-20)

Captured live from `tradingview.com/chart` (DOM + network) to ground the parity
work in TradingView's actual component architecture rather than guesses.

### Data-flow components (from network capture)
The chart page is a **Datafeed-driven** app. History bars and realtime quotes do
**not** travel over HTTP — they stream over a JWT-authenticated WebSocket
(`WEBSOCKET_HOST` global; `pushstream-multiplexer` bundle). The HTTP calls seen:

| Endpoint (observed) | Role | Our status |
|---|---|---|
| `WEBSOCKET_HOST` (wss, JWT) | history `getBars` + realtime `subscribeBars` | `GET /bars` REST poll; **no datafeed adapter, no stream** |
| `scanner.tradingview.com/symbol?symbol=EXCH:SYM&fields=…` | symbol metadata for Details panel (52w hi/lo, sector, perf, greeks) | Details panel exists, no data route |
| `scanner.tradingview.com/*/scan` (POST) + `symbol-search-dialog` | symbol search / screener | no `/symbols` or `/search` route |
| `api/v1/symbols_list/{active,colored}/` | server-persisted watchlists + row colors | localStorage only |
| `charts-storage.tradingview.com/charts-storage/get/{user,layout}/sources?chart_id&layout_id&symbol` (GET+JWT) | **persist drawings + studies per layout** | nothing |
| `news-mediator.tradingview.com/…/news?filter=symbol:EXCH:SYM&streaming=true` | symbol news | stub |
| `chart-token/?image_url&user_id` | server-rendered snapshot share | none |

**Takeaway:** the backbone to build the clone around is a **datafeed adapter**
(`onReady`/`searchSymbols`/`resolveSymbol`/`getBars`/`subscribeBars`) over the Rust
catalog, plus a `charts-storage`-style save/load route for drawings + layouts.
This reshapes Phase 4 below.

### UI structure (from DOM `data-name` capture)
- **Header toolbar** (l→r): symbol search · data-type · compare · interval · chart
  type · Indicators dialog · indicator templates · alert · bar replay · layout setup ·
  save/manage layouts · quick search · settings · fullscreen · snapshot · publish.
- **Left drawing rail — 8 flyout groups**: `cursors`, `trend-line`,
  `gann-and-fibonacci`, `patterns`, `prediction-and-measurement`, `geometric-shapes`,
  `annotation` (text), `font-icons`; then `measure`, `zoom`, `magnet`, keep-drawing
  mode (`drawginmode`), `lockAllDrawings`, `hide-all`, object tree.
- **Right widgetbar tabs**: watchlist/details/news (`base`), `alerts`,
  `object_tree` (+ Data Window), `screener`, `pine`, `calendar`, `community`,
  `notifications`, `help`.
- **Bottom / price axis**: date-range tabs (1D 5D 1M 3M 6M YTD 12M 60M ALL),
  `go-to-date`, `time-zone-menu`, price-scale adjustment (`adj`, splits/dividends),
  currency/unit label selectors, on-chart buy/sell buttons.

### Phase 1 delivered (2026-07-20)
- Fixed timeframe mismatch: UI now `1m,5m,15m,1h,6h,1d` (server-accepted; `4h` 400'd).
  Added `binance` venue. (`ui/src/types.ts`)
- Chart types added: **Hollow candles, Heikin Ashi, Baseline** — each registry
  entry owns its own bar→series transform. (`ui/src/lib/chartTypeRegistry.ts`)
- Indicators: extended compute contract to **multi-series** (`NamedSeries`) and
  added **VWAP, Bollinger Bands, MACD (+histogram), Stochastic, ATR**, rendered in
  dedicated panes. (`ui/src/lib/indicators.ts`, `indicatorRegistry.ts`, `Chart.tsx`)

### Revised phase plan
- **Phase 2 — Drawing tools engine**: overlay/primitive canvas on lightweight-charts;
  expand left rail into the 8 flyout groups above; measure/magnet/keep-drawing/lock/
  hide-all; persist drawings per symbol (localStorage → backend `charts-storage`).
- **Phase 3 — Workspace shell**: multi-chart grid layouts, save/manage layouts,
  symbol compare, fullscreen, snapshot, quick-search (Cmd+K), indicator templates,
  timezone menu, go-to-date.
- **Phase 4 — Backend (datafeed-first)**: `GET /symbols` catalogue + `/search`;
  datafeed adapter contract; realtime bar/quote stream (WS/SSE) to replace polling;
  expand server indicator registry (RSI/MACD/BBands/ATR/VWAP/Stoch to match udwf);
  `charts-storage`-style drawings+layouts persistence; symbol-metadata route for the
  Details panel; wire `submitJob` (backfill/backtest/sweep) into the UI.

### Phase 2 delivered (2026-07-20) — drawing-tools engine
- Custom canvas drawing engine over lightweight-charts (`ui/src/lib/drawings.ts`):
  drawings are anchored in **time+price** and stay pinned to candles across pan/
  zoom/range changes (time⇄pixel via interpolated logical indices). Pure module
  (render + hit-test + magnet snap), shared by the interaction layer.
- Tools: trend, ray, extended line, horizontal line, horizontal ray, vertical
  line, rectangle, **fib retracement**, text, **measure** (ephemeral). Registry:
  `ui/src/lib/drawToolRegistry.ts` (groups + control toggles).
- Left rail rewritten into TradingView **flyout groups** (cursors/lines/fib/
  shapes/annotation/tools) + a **control strip** (magnet snap-to-OHLC, keep-
  drawing, lock, hide, remove). `ui/src/components/tv/ToolRail.tsx`.
- Interactions: drag to create 2-anchor tools, click for 1-anchor, chart-click to
  select, Delete to remove, Escape to cancel. Drawings **persist per symbol** in
  localStorage (stand-in for the `charts-storage` route).
- Verified: tsc + vite build green; rail/flyouts/controls confirmed live at
  localhost:5173. Drawing on live candles pending a running `quant serve`.
- Follow-ups (task #5): ✅ drag-move/endpoint-edit, ✅ style picker (`DrawStyleBar`),
  ✅ ellipse/circle/arrows added; still open: gann/patterns/pitchforks, text
  double-click edit, backend persistence.

### Phase 3 delivered (partial) — workspace shell + drawing/indicator expansion
- **Command palette (Cmd/Ctrl+K)** — `ui/src/lib/commandRegistry.ts` +
  `ui/src/components/tv/CommandPalette.tsx`. A command is data: `buildCommands(ctx)`
  assembles the list from the other registries (symbols, timeframes, chart types,
  indicators, drawing tools) plus app actions, so the palette grows automatically as
  those registries do. Arrow-key nav, Enter to run; opened from anywhere via a global
  key handler in `App.tsx`.
- **Data Window panel** — `ui/src/components/tv/DataWindowPanel.tsx`, registered in
  `panelRegistry.tsx` (right slot, order 25). Shows OHLCV and every active indicator's
  value at the crosshair (last value at/before the hovered time), fed by the shared
  `hover` + `indicators` `PanelContext`.
- **Drawing tools: drag-move + endpoint edit + style bar** — `Chart.tsx` now supports
  translating a whole drawing or dragging a single anchor handle; the selected drawing
  gets a floating **`DrawStyleBar`** (color swatch, line width, delete). Tool set grew
  to **21** (added parallel/flat channels, ellipse/circle, arrow/arrow-up/arrow-down,
  price label, callout, flag, price range) across grouped flyouts.
- **Chart types → 10** — added High-low, Step line, Columns via a new
  `ui/src/lib/chartTransforms.ts` (per-point up/down coloring sampled from the live
  theme). Each chart type owns its `toData` transform (see registry note above).
- **Indicators → 25, categorized** — `indicatorRegistry.ts` now carries a `category`
  (Moving Averages / Oscillators / Trend / Volatility / Volume); `indicators.ts` adds
  WMA, HMA, Momentum, ROC, CCI, Williams %R, Awesome/Ultimate Oscillator, OBV, MFI,
  CMF, ADX/DMI, Supertrend, Parabolic SAR, Keltner, Donchian, StdDev (overlay + lower
  panes). The `IndicatorMenu` groups by category.
- Still frontend-only/localStorage; backend datafeed + charts-storage persistence
  (Phase 4) unchanged. Remaining Phase 3: multi-chart layouts, symbol compare,
  fullscreen, snapshot, timezone/go-to-date, undo/redo.

---

## TradingView feature catalog (2026-07-20, from live UI)

Explored the live TradingView UI to enumerate its full feature surface. Every
item below maps onto an existing **registry** (drawToolRegistry / indicatorRegistry
/ chartTypeRegistry / panelRegistry) — adding one = one registry entry, no
component changes. This is the extensibility contract we hold to.

### Drawing tools — full taxonomy (drawToolRegistry backlog)
The left rail's 6 real groups and every tool inside them:

- **Lines** — Trendline, Ray, Info line, Extended line, Trend angle, Horizontal
  line, Horizontal ray, Vertical line, Crossline · *Channels*: Parallel channel,
  Regression trend, Flat top/bottom, Disjoint channel · *Pitchforks*: Pitchfork,
  Schiff, Modified Schiff, Inside pitchfork.
- **Fibonacci / Gann** — Fib retracement, Trend-based fib extension, Fib channel,
  Fib time zone, Fib speed resistance fan, Trend-based fib time, Fib circles, Fib
  spiral, Fib speed resistance arcs, Fib wedge, Pitchfan · *Gann*: Gann box, Gann
  square fixed, Gann square, Gann fan.
- **Patterns** — *Chart patterns*: XABCD, Cypher, Head and shoulders, ABCD,
  Triangle, Three drives · *Elliott waves*: impulse (1-5), correction (A-B-C),
  triangle (A-B-C-D-E), double combo (W-X-Y), triple combo (W-X-Y-X-Z) · *Cycles*:
  Cyclic lines, Time cycles, Sine line.
- **Prediction & measurement** — *Forecasting*: Long position, Short position,
  Position forecast, Bars pattern, Ghost feed, Sector · *Volume-based*: Anchored
  VWAP, Fixed range volume profile, Anchored volume profile · *Measurers*: Price
  range, Date range, Date and price range.
- **Geometric shapes** — *Brushes*: Brush, Highlighter · *Arrows*: Arrow marker,
  Arrow, Arrow mark up, Arrow mark down · *Shapes*: Rectangle, Rotated rectangle,
  Path, Circle, Ellipse, Polyline, Triangle, Arc, Curve, Double curve.
- **Annotation** — *Text & notes*: Text, Note, Price note, Pin, Table, Callout,
  Comment, Price label, Signpost, Flag mark · *Content*: Image, Post, Idea.

Currently shipped (Phase 2): trend, ray, extended, hline, hray, vline, rect, fib
retracement, text, measure. The rest are registry entries + a renderer/hit-test
case in drawings.ts (task #5).

### Indicators dialog structure (indicatorRegistry backlog)
Dialog "Indicators, metrics, and strategies" with tabs **Indicators / Strategies
/ Profiles / Patterns**, categories **Personal** (My scripts, Purchased),
**Built-in** (Technicals, Fundamentals), **Community** (Editors' picks, Top,
Trending), **Store**. Built-in Technicals is ~100+ scripts; the common set to
prioritize (alphabetical sample seen live): Accumulation/Distribution, ADX,
Arnaud Legoux MA, Aroon (+Oscillator), ATR, Awesome Oscillator, Balance of Power,
Bollinger Bands (+%b, BandWidth), Bull Bear Power, Chaikin Money Flow/Oscillator,
Chande Momentum, Chandelier Exit, Choppiness Index, CCI, Connors RSI, Coppock
Curve, … plus MACD/RSI/Stochastic/VWAP already shipped in Phase 1.

Shipped (Phase 1): SMA, EMA, VWAP, Bollinger, RSI, MACD, Stochastic, ATR. The
rest are one registry entry each (`compute → NamedSeries[]`).

### Header / dialogs observed (Phase 3 backlog)
- **Chart type** menu, **interval** menu (with "1 day in 1 minute intervals"
  style range presets + Timezone), **Indicators** dialog (above), **Alert**,
  **Bar Replay**, **layout grid selector** (multi-chart), **Object tree /
  properties**, per-drawing **floating style toolbar** (`floating-toolbars`
  bundle), and the left rail's **magnet / keep-drawing / lock / hide** controls
  (shipped in Phase 2).

---

## Deep-dive discovery log (2026-07-20)

Systematic walkthrough of TradingView UI areas beyond the toolbar/tools/indicator
surface already cataloged above. Each is a **new feature detail** to fold into the
roadmap. (Areas already documented — object tree, data window, watchlist, replay
controls — omitted as not-new.)

### Chart right-click context menu
Copy price · Paste drawing (Ctrl+V) · **Add alert on <sym> at <price>** (Alt+A) ·
**Buy N @ price limit** (Alt+Shift+B) / **Sell N @ price stop** / **Add order**
(Shift+T) · Lock vertical cursor line by time · Table view · Object tree… ·
Chart template · Remove drawings · Settings… · Trade · Reset chart.
→ chart needs a right-click menu (quick alert, quick order, copy price, per-chart
settings, reset). Registry-driven `contextMenuRegistry`.

### Chart Settings dialog — tabs
**Symbol · Status line · Scales and lines · Canvas · Trading · Alerts · Events.**
Options seen: Price source, body/border/wick styling, Line vs Gradient fill,
Precision, Timezone, and a **settings Template** (save/apply a style preset).
`Events` = show dividends/splits/earnings markers on the chart.

### Symbol search — data-type filters
All · Stocks · Funds · Futures · Forex · Crypto · Indices · Bonds · Economy ·
Options · (More). Our symbol search should carry a type-filter row.

### Interval menu — full taxonomy
**Ticks** (1/10/100/1000) · **Seconds** (1/5/10/15/30/45) · **Minutes**
(1/2/3/5/10/15/30/45) · **Hours** (1/2/3/4) · **Days** (1D/1W/1M/3M/6M/12M) ·
**Ranges** (1/10/100/1000) · **Add custom interval…** + favorites.
Far beyond our 6 timeframes; most need backend agg support (Phase 4).

### Alert creation dialog
**Condition** (source = Price/indicator/drawing; operator e.g. Crossing;
"Add condition" for compound) · **Trigger** (Once only / Every time / Once per bar) ·
**Expiration** (date-time or open-ended) · **Message** (templated) ·
**Notifications** (App, Toasts, email, webhook). Quick "Add alert" from the chart
context menu (Alt+A). → the concrete shape of Phase 7's alert engine.

### Screener (right widgetbar)
Market/country selector · screen **presets** ("All stocks", …) · **Sector** filter ·
event filters (Upcoming earnings) · column view sets (Overview/Performance/
Valuation/…) · sortable symbol table (8,000+ rows). → Phase 8 screener panel.

### Calendar (right widgetbar)
Three event types — **Economic · Earnings · Dividends** — with day navigation
("Today"), per-day counts, and a time-ordered event list with country flags.
→ Phase 8 calendar panel.

### Misc
- "Manage layout drawings" — drawings can be scoped layout-wide (sync across the
  charts in a layout), distinct from per-symbol drawings.
- On-chart **buy/sell widget** (SELL/BUY price buttons top-left of the chart) —
  ties to Trading Panel / broker selection (roadmap §9).
