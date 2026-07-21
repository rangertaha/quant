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
| Snapshot storage (`snapshot_url`) | Widget option, not save/load: library POSTs the chart image to your server, gets back a link (Copy link / Open in tab / Tweet) |

The three integration modes, precisely:

| Mode | Contract | Covers |
|---|---|---|
| REST charts storage | 4 endpoint families — `charts`, `study_templates`, `drawing_templates`, `drawings` (v1.1) — under `{charts_storage_url}/{version}/…?client={client_id}&user={user_id}` | layouts, study + drawing templates, separate drawings; **not** chart templates |
| API handlers (`save_load_adapter`) | `IExternalSaveLoadAdapter` — 18 methods: 4 charts, 4 study-, 4 drawing-, 4 chart-template, 2 line-tools (the pair only with separate-drawings storage) | everything |
| Low-level API | `widget.save()`/`load()`, `createStudyTemplate()`/`applyStudyTemplate()` | layouts + study templates only |

We mirror the REST shape server-side (`/layouts`, `/drawings`, `/templates`,
`/settings` — minus multi-tenancy) and the adapter shape client-side
(`lib/layouts.ts` / `lib/templates.ts` stores are our "adapter"); the
low-level mode is free since our stores are plain functions. TV's separate
`settings_adapter` (3-member `ISettingsAdapter`) maps to the user-settings
document ([templates-settings.md](templates-settings.md)).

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
- **Tier 2 — `quant serve` source of truth**: `GET/PUT /layouts` (+ drawings,
  templates, user settings) persisting JSON under `<data_dir>/layouts/`, following the
  `alerts.rs` / `RunStore` pattern (write file on mutate, reload on read).
  Server wins on conflict shape; last-write-wins on content (see
  [layouts-api.md](layouts-api.md)).

What persists, and in which document:

| Data | Document | Doc |
|---|---|---|
| Named layouts (panes, grid, per-pane symbol/interval/type, indicators, panels) | layout document | [layouts-api.md](layouts-api.md) |
| Drawings — per-symbol, shared across layouts (TV "save drawings separately") | drawings document | [layouts-api.md](layouts-api.md) |
| Drawing / indicator / chart-style templates | template documents | [templates-settings.md](templates-settings.md) |
| User settings (`AppConfig` split: theme, locale, feature flags, connection) | user-settings document | [templates-settings.md](templates-settings.md) |
| Watchlists + groups | user-settings document | [templates-settings.md](templates-settings.md) |
| Dashboards (09) · per-app settings (10, `storageNs`) · keybindings | dashboard docs · user-settings namespaces | [templates-settings.md](templates-settings.md) |
| Snapshot images | **none** — not layout state; client PNG export now, `POST /snapshots` deferred | [layouts-api.md](layouts-api.md) §6 |

## Profiles — named personas over all of it

Single-**user** stays the scoping decision (no auth, no `client_id`/`user_id`);
**profiles** are that one user's named personas — "day-trading", "research",
"demo" — each a complete, switchable state bundle:

- `Profile = {id, name, icon}` + a `profile` scope on **every document above**
  (settings, keybindings, layouts, dashboards, watchlists, app namespaces —
  server files under `<data_dir>/profiles/<id>/…`). Templates and drawings
  default to **shared across profiles** (they're assets, not preferences),
  with per-profile overrides possible.
- Active profile lives outside the bundle (a root pointer); switching tears
  down to the boot path and rehydrates — same code as layout restore. Detached
  windows follow the switching main window.
- Managed in the **Settings app** (10-apps, `SET`): create/clone/rename/
  delete/export-import a profile (a profile export is one JSON — portable
  config, the desktop analogue of TV's user-settings export).
- The paper/live distinction is **not** a profile — arming/kill-switch state
  never rides profile switching (risk gate stays global, 08 policy).

What's *inside* each document is specified field-by-field: the layout blob
spec (TV `content` ↔ `LayoutDoc`, round-trip checklist) in
[layouts-api.md](layouts-api.md) §2, and per-type template content shapes in
[templates-settings.md](templates-settings.md) §1.

## Versioning & migration (TV's lesson)

TV never publishes its saved-content schema. Instead, every persisted object
embeds its own `version` field and the library **migrates on load** — the
compatibility promise is one-directional ("everything from previous versions
should be compatible with the new version; always test after updating") and
old library builds cannot load newer saves. We keep the mechanism but drop
the opacity:

- Every document carries `v` (`LayoutDoc`, all three template types, the
  user-settings doc) and loaders migrate old `v` forward **in memory**; disk
  is rewritten only on the next save, so a pure load never mutates storage.
- Never down-migrate; the server stores bodies verbatim (opaque past the
  envelope), so an older `quant serve` never blocks a newer client.
- Migrations live next to the schema in `lib/layouts.ts` / `lib/templates.ts`
  as pure `(old) → new` steps, chained `v1→v2→…`, unit-tested with a frozen
  fixture per historical version — the test TV tells its integrators to do
  by hand ("test your saved charts after upgrade") becomes CI.

**Done when:** bumping a schema adds one migration step + one frozen fixture,
and loading any historical fixture yields a document deep-equal to a
freshly-saved current one.

## Plan

1. **F1 (frontend)** — define the layout document schema in `lib/layouts.ts`,
   unify the scattered keys into it, add save/load/rename UI in `LayoutMenu`,
   autosave debounce off the event bus (`layout-changed`).
2. **B3 (backend)** — `/layouts` CRUD + `/drawings` routes persisting to
   `<data_dir>/layouts/*.json` in the `alerts.rs` pattern; client sync layer
   mirroring `lib/alerts.ts` (server first, localStorage fallback).
3. **Templates + user settings** — separate small stores, same tiering
   ([templates-settings.md](templates-settings.md)).

**Done when:** a named layout saved on one machine loads on another pointing at
the same `quant serve`; the app boots offline from cache; deleting localStorage
then reconnecting restores everything from the server.
