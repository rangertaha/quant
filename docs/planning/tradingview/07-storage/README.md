# 07 · Storage — saving and loading charts

> Mirrors TV docs: **Saving and Loading Charts** (REST charts storage, API
> handlers, low-level `save_load_adapter`, saving drawings separately, saving
> user settings, autosave, templates).

TradingView offers three ways to persist charts; we collapse them into one
**two-tier model**: browser `localStorage` as the offline cache and fast boot
path, `quant serve` as the source of truth on disk — the same split
`lib/alerts.ts` already uses against `/alerts`.

![Two-tier storage flow](storage.svg)

## TV feature surface

| TV concept | What it does |
|---|---|
| REST charts-storage API | TV-hosted (or self-hosted) HTTP service storing charts/templates per user |
| API handlers (`save_load_adapter`) | Low-level callbacks — you implement get/save/remove for charts and templates |
| `charts_storage_url` + high-level API | Built-in save/load dialogs talking to the REST service |
| Save drawings separately | Drawings stored apart from the chart so they sync across layouts |
| Save user settings | `settings_adapter` / `use_localstorage_for_settings` — user prefs distinct from charts |
| Autosave | `auto_save_delay` + `onAutoSaveNeeded` — debounced background save |
| Restore last chart | `saved_data` / `load_last_chart` at construction |
| Templates | Chart templates, drawing templates, indicator (study) templates |

## Our state

| Piece | Status | Where |
|---|---|---|
| Grid layout presets (client) | ✅ | `ui/src/lib/layouts.ts` — `LAYOUTS`, `PaneState`, localStorage `quant.layout` |
| Drawings persistence | 🟡 | per-symbol map in localStorage `quant.drawings` (`App.tsx`) — client-only |
| Watchlist + groups | 🟡 | localStorage `quant.watchlist` — client-only |
| User settings | 🟡 | scattered keys: `quant.connection`, `quant.theme`, chart config — no single document |
| Alerts (the pattern to copy) | ✅ | `src/server/alerts.rs` + `lib/alerts.ts` — server JSON + localStorage fallback |
| Server layout routes | ⛔ | no `/layouts` or charts-storage routes in `src/server/http.rs` |
| Templates (drawing/indicator/chart) | ⛔ | none |
| Autosave / restore-last-chart | ⛔ | no debounced save, boot reads scattered keys |

## The two-tier model

- **Tier 1 — localStorage cache**: every store writes through to localStorage
  synchronously; boot renders from it instantly, offline works fully.
- **Tier 2 — `quant serve` source of truth**: `GET/PUT /layouts` (+ templates,
  user settings) persisting JSON under `<data_dir>/layouts/`, following the
  `alerts.rs` / `RunStore` pattern (write file on mutate, reload on read).
  Server wins on conflict shape; last-write-wins on content (see
  [layouts-api.md](layouts-api.md)).

What persists, and in which document:

| Data | Document | Doc |
|---|---|---|
| Named layouts (panes, grid, per-pane symbol/interval/type, indicators, drawings, panels) | layout document | [layouts-api.md](layouts-api.md) |
| Drawing / indicator / chart-style templates | template documents | [templates-settings.md](templates-settings.md) |
| User settings (`AppConfig` split: theme, locale, feature flags, connection) | user-settings document | [templates-settings.md](templates-settings.md) |
| Watchlists + groups | user-settings document | [templates-settings.md](templates-settings.md) |

## Plan

1. **F1 (frontend)** — define the layout document schema in `lib/layouts.ts`,
   unify the scattered keys into it, add save/load/rename UI in `LayoutMenu`,
   autosave debounce off the event bus (`layout-changed`).
2. **B3 (backend)** — `/layouts` CRUD routes persisting to
   `<data_dir>/layouts/*.json` in the `alerts.rs` pattern; client sync layer
   mirroring `lib/alerts.ts` (server first, localStorage fallback).
3. **Templates + user settings** — separate small stores, same tiering
   ([templates-settings.md](templates-settings.md)).

**Done when:** a named layout saved on one machine loads on another pointing at
the same `quant serve`; the app boots offline from cache; deleting localStorage
then reconnecting restores everything from the server.
