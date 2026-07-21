# 10 · Apps — the workbench framework

> **Beyond-TV.** The shell becomes a **workbench** (VS Code / Bloomberg-
> function model): an *app* is a self-contained tool — Rhai script editor,
> Entity Viewer/Editor, Backtest Lab — that plugs into the same shell,
> windows, commands, and storage as everything else. New tools land as
> `appRegistry` entries over time, never as new wiring.

![App framework wireframe](apps.svg)

## The model

| Concept | Contract |
|---|---|
| `AppDef` (in `appRegistry`, L2) | `{id, name, icon, shortcode, surfaces, commands[], storageNs, backendCaps[], component: lazy}` |
| Surfaces | where it can mount: `page` (bottom-tab workspace), `panel` (rail slot), `cell` (dashboard grid via `<VizPanel>` wrap), `window` (detached) — same `AppHost` renders all four; `PanelHost` (06) generalizes to `AppHost` |
| Launch | command bar shortcode (`RHAI ⏎`, `BTC-USD ENT ⏎` — [pro-features](../00-architecture/pro-features.md)), ⌘K palette, app launcher menu, deep link (`?window=app&app=rhai`) |
| Context | apps read `useLinkGroup()` / `useTimeRange()` like any panel — an Entity Viewer opened from group A follows group A's symbol |
| Storage | per-app namespace in the settings/layout stores (zod-validated, versioned like `LayoutDoc`); apps never touch raw localStorage |
| Isolation | every app mounts in an error boundary + lazy chunk ([quality](../00-architecture/quality.md)); a broken app is a retry card, not a broken shell |
| Backend caps | declared needs (`rhai`, `jobs`, `entities`…) checked against the server at boot — missing cap renders the app's honest "backend not available" state, per the real-data rule |
| **Contribution points** | the VS Code concept, on our registries: an `AppDef.contributes` block registers **namespaced** entries into *any* L2 registry — commands (`app:rhai/run`), context-menu items, toolbar buttons, panels, viz types, marks. Registered on app enable, cleaned up on disable; namespacing prevents collisions. This is how apps extend the whole shell without touching it |
| Inter-app messaging | `openApp(id, context)` over `appEvents` — "open Entity Viewer at BTC-USD" from a context menu, "open Trade Journal filtered to this fill" from a blotter row; context rides the same typed event bus |
| Lifecycle | `enable → activate (lazy mount) → deactivate (unmount, listeners torn down) → disable (contributions removed)`; per-app `storageNs` is versioned and migrated like `LayoutDoc` |

Existing bottom tabs (Bots · Runs · Jobs · Rhai console · Plugins · Secrets ·
Account) **are retrofit as the first apps** — the tab strip becomes the app
strip, and each gains windows/shortcodes/palette presence for free.

## Built-in app roster

| App | Shortcode | Composed of | Backend |
|---|---|---|---|
| **Rhai Studio** — script editor (Monaco), script library, run/eval console, attach-to-bot with hot-reload, saved snippets | `RHAI` | Monaco + `<DataTable>` (library) + console pane | ✅ exists: bot source/hot-reload, Rhai host; add script CRUD route |
| **Entity Viewer/Editor** — browse/edit the platform's entities: instruments, venues, portfolios/accounts, plugins config, secrets (masked) | `ENT` | `<DataTable>` tree + `<SchemaForm>` detail pane (schema from entity type) | 🟡 today: symbols/plugins/secrets routes; full entity CRUD lands with the [[data-platform]]/SurrealDB store |
| **Bot Console** — fleet table, common + custom (schema-declared) actions, live logs, per-bot detail — **full plan: [bot-console.md](bot-console.md)** | `BOT` | `<DataTable>` + `<SchemaForm>` + SSE | logs route = observability #40 (backend-contract) |
| **Backtest Lab** — runs browser, sweep compare, equity overlays, tearsheets | `BT` | `<DataTable>` + `<SeriesRenderer>` + `useQuery` | ✅ runs/jobs routes |
| **Jobs Runner** — submit/watch backfill/verify/sweep jobs | `JOB` | `<SchemaForm>` (from `/jobs/schema`!) + `<DataTable>` | ✅ routes exist; wire `submitJob` |
| **Dashboard Editor** | `DASH` | 09's edit mode *is* an app | B7 |
| **Trade Journal** — execution analytics: slippage vs `seen_price`, fill quality by venue/hour, per-bot attribution ([pro-features](../00-architecture/pro-features.md)) | `TJ` | `useQuery` (fills × bars) + `<DataTable>` + viz | B7 only |
| **Risk Monitor** — risk management UI: gauges, gate log, audited limits editor — **full plan: [risk-monitor.md](risk-monitor.md)** | `RISK` | gauges + `<DataTable>` + `<SchemaForm>` | `/risk` routes (backend-contract) |
| **Data Browser** — explore the per-concern stores: table list, schema, ad-hoc SQL (Monaco), result grid → save as dashboard panel | `DATA` | Monaco + `<DataTable>` + `useQuery` | B7 |
| **Funding/OI Monitor** — cross-venue funding + open interest | `FUND` | `<DataTable>` + viz | funding ingestion (backend-contract) |
| **Portfolio Manager** — portfolio hierarchies, NAV/attribution, construction — **full plan: [portfolio-manager.md](portfolio-manager.md)** | `PORT` | `<DataTable>` hierarchy + `<StatStrip>` + viz + `<SchemaForm>` | portfolio entity + NAV series (backend-contract) |
| **News Center** — headlines panel + manage RSS/Atom sources/feeds/word-filters — **full plan: [news-center.md](news-center.md)** | `NEWS` | `<DataTable>` + `<SchemaForm>` + `useNews` | news CRUD + fetcher + SSE (backend-contract) |
| **Alerts Center** — Grafana-style alerting framework: right-click any graphic → rule; states, policies, history — **full plan: [alerts-center.md](alerts-center.md)** | `AL` | `<SchemaForm>` + `<DataTable>` + contributions | extends B2 + B7 (backend-contract) |
| **Settings** — settings pages auto-generated from zod schemas (core + per-app `storageNs`), keybinding editor, **profile management** (create/clone/switch/export — [07-storage](../07-storage/README.md) §Profiles) | `SET` | `<SchemaForm>` + `<DataTable>` | ✅ /settings (B3) |
| **Notification Center** — one inbox unifying the four event streams: alert fires (`AL`), job completions, gate rejections (`RISK`), news `alert` filters; toasts + history + per-stream mute; header bell badge (contribution) | `NOTIF` | `<DataTable>` + `appEvents` + SSE topics | reuses existing topics |
| **Screener** (later) | `SCR` | `<DataTable>` + `useQuery` | B7 + metadata |

`/jobs/schema` and `/commands/schema` already exist server-side — apps built
from **server-declared schemas + `<SchemaForm>`** are the pattern: the Jobs
app is ~zero bespoke UI, and future server features arrive as apps by
publishing a schema.

## Plan

1. `appRegistry` + `AppHost` (generalize `PanelHost`); retrofit the existing
   tabs as apps; app launcher + shortcodes in the command bar.
2. **Rhai Studio** — first real app (Monaco, library, eval, hot-reload attach).
3. **Jobs Runner** via `/jobs/schema` + `<SchemaForm>` (proves the
   schema-driven app pattern and closes the wire-`submitJob` gap).
4. **Entity Viewer** over today's routes (symbols/plugins/secrets); grows into
   the full editor when the entity store lands.
5. **Backtest Lab** absorbing RunsPanel with compare + overlays.

**Done when:** the tab strip is `appRegistry`-driven; Rhai Studio and Jobs
Runner ship as apps launchable from shortcode/palette/window; an app's
contributions appear in the palette/context menus while enabled and vanish
when disabled; `openApp(id, context)` works from a blotter row; adding a toy
app is one registry entry + one lazy component, no shell edits.
