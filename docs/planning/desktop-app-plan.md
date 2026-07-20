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
- **Chart-type registry** ✅ `chartTypeRegistry.ts`: `ChartTypeDef {id,glyph,title,order,shape,
  addTo(chart,palette)}`; `TopToolbar` renders the switch from it and `Chart` builds the main
  series + picks the data shape from it. Adding a chart type = one entry. **command/action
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
