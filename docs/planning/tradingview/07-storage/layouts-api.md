# Layouts API — the layout document and its routes

> Mirrors TV docs: **Saving and Loading Charts** → REST charts-storage API,
> `auto_save_delay` / `onAutoSaveNeeded`, `saved_data` / `load_last_chart`.

![Layout document schema and route flow](layouts-api.svg)

## TV feature surface

- **Chart record** — the REST service stores a chart as an opaque `content`
  blob plus `id`, `name`, `symbol`, `resolution`, `timestamp`; the library
  serializes/deserializes the blob itself.
- **Endpoint scheme** — every route is
  `{charts_storage_url}/{charts_storage_api_version}/<kind>?client={client_id}&user={user_id}`
  with `<kind>` ∈ `charts`, `study_templates`, `drawing_templates`, `drawings`
  (the last needs api version `1.1`). `client_id` groups users, `user_id`
  isolates them; every response is a `{"status": "ok" | "error", …}` envelope.
- **Adapter twin** — the same operations exist as `IExternalSaveLoadAdapter`
  methods when you bypass REST (`save_load_adapter` widget option); the chart
  four are `getAllCharts`, `getChartContent`, `saveChart`, `removeChart`.
- **Autosave** — `auto_save_delay` (seconds) debounces; `onAutoSaveNeeded`
  fires when anything savable changed; host calls `widget.save()`.
- **Restore last chart** — `load_last_chart: true` loads the user's most
  recent chart at boot; `saved_data` injects a specific one.
- **Conflicts** — TV's hosted service is last-write-wins per chart id.

## Our state

- `lib/layouts.ts` — grid presets (`LayoutId`, `LayoutDef`) + `PaneState`
  (symbol, timeframe, venue, chartType, indicators, range) — ✅ but unnamed,
  single, and localStorage-only (`quant.layout`).
- Drawings live outside it (`quant.drawings`, per-symbol) — 🟡, and that
  separation is the model we keep (§4).
- Server: no `/layouts` routes at all — ⛔ (verified against `src/server/http.rs`).

## Plan

### 1. Layout document schema (milestone **F1**, client-side)

One named, versioned document that round-trips through the future API:

```ts
interface LayoutDoc {
  v: 1                          // schema version, migrate on load
  id: string                    // uuid, minted client-side on create
  name: string                  // "Scalping BTC", shown in LayoutMenu
  grid: LayoutId                // '1' | '2h' | '2v' | '3' | '4'
  panes: PaneState[]            // per-pane symbol/timeframe/venue/chartType/
                                //   indicators (IndicatorConfig) /range
  // drawings deliberately NOT here — they live in the per-symbol drawings
  //   document (§4), TV's "save drawings separately" model
  panels: { right: string[]; bottom: string[] }  // visible panel ids
  windows: WindowState[]        // detached OS windows (06-shell
                                //   detached-windows.md): {kind:
                                //   'panel'|'chart', id, bounds, monitor,
                                //   pinnedSymbol?} — reopened on restore
  config: AppConfig             // embedded 01-widget config snapshot
  updated_at: string            // RFC 3339, echoed by the server
}
```

`name`-less autosaves go to a reserved `_last` document (restore-last-chart).

### 2. LayoutDoc content spec vs TV's `content` blob

TV never publishes the blob's schema — the docs call saved states "black
boxes managed by the library", and every object inside carries its own
`version` field so the library migrates old blobs silently on load. What *is*
documented: the layout persists drawings, indicators, and chart settings
(colors, styles), **explicitly excludes the visible time range**, and metadata
rides outside the blob (`ChartData` = `id?`, `name`, `symbol`, `resolution`,
`content`, `timestamp`; `saved_data_meta_info` = `SavedStateMetaInfo` =
`uid`, `name`, `description`). `widget.save()` accepts
`{ includeDrawings: false }` when drawings are stored separately — the blob
and the drawings store are disjoint by construction.

Field-by-field, what must round-trip through `LayoutDoc` (rows marked *obs.*
are observed from real TV saves, the rest documented):

| TV persists (per chart in the layout) | Ours — where it lives |
|---|---|
| symbol + interval + chart style | `PaneState.symbol` / `timeframe` / `chartType` (+ `venue`, ours only) — ✅ |
| main-series style overrides (candle/bar colors, params) *obs.* | `PaneState.seriesStyle` — **add**; today only the global theme |
| studies: registry id + **inputs** + **style overrides** + visibility + pane placement *obs.* | `IndicatorConfig` — must grow `styles`, `visible`, `paneTarget` (04-indicators) |
| drawings: points + style overrides + lock/visibility + `symbol` / `ownerSource` / `groupId` | drawings document (§4), never the blob — our `includeDrawings: false` |
| price-scale state per pane (log/percent, auto-scale, inverted) *obs.* | `PaneState.priceScale` — **add** |
| time-scale bar spacing + right offset *obs.* | `PaneState.timeScale` — **add** |
| visible time range | TV excludes it; we keep `PaneState.range` deliberately (desktop restore feel) |
| multi-chart grid + selected sync toggles (symbol/interval/crosshair/time) *obs.* | `grid` + `sync: SyncSettings` — **add** (06-shell sync codes) |
| per-chart session/timezone override | `PaneState.timezone?` — global default stays in user settings |

Deviation worth keeping: TV's blob is opaque-and-versioned; ours is a typed,
open schema with the same migrate-on-load duty (`v`) — but diffable,
greppable, and server-inspectable.

**Done when:** `save → load → save` of a layout with a styled indicator, a
log-scale pane, and sync enabled produces an identical document (deep-equal
minus `updated_at`) — the table above is the round-trip checklist.

### 3. Server routes (milestone **B3**, `src/server/layouts.rs`)

`LayoutStore` follows `alerts.rs` / `RunStore`: one JSON file per layout under
`<data_dir>/layouts/{id}.json`, written on mutate, reloaded on read; the
document body is stored verbatim (server treats it as opaque except envelope
fields, like TV's `content` blob).

TV contract ↔ our `/layouts` API (all ours ⛔ until B3):

| TV REST (v1.1, `…?client&user`) | TV adapter method | Ours |
|---|---|---|
| `GET …/charts` → `{status, data: [{id, name, symbol, resolution, timestamp}]}` | `getAllCharts(): Promise<ChartMetaInfo[]>` | `GET /layouts` → `[{id, name, updated_at}]` |
| `GET …/charts&chart={id}` → `data: {id, name, content, timestamp}` | `getChartContent(chartId): Promise<string>` | `GET /layouts/{id}` → full `LayoutDoc` |
| `POST …/charts` (form: `name, content, symbol, resolution`) → `{status, id}` | `saveChart(chartData: ChartData): Promise<id>` | `POST /layouts` (JSON body; uuid minted client-side) |
| `POST …/charts&chart={id}` (overwrite) | `saveChart` with existing `id` | `PUT /layouts/{id}` upsert — the autosave path |
| `DELETE …/charts&chart={id}` | `removeChart(id): Promise<void>` | `DELETE /layouts/{id}` |
| `GET`/`POST …/drawings&chart&layout` → `data.state` | `loadLineToolsAndGroups` / `saveLineToolsAndGroups` | `GET`/`PUT /drawings` (§4) |

Deliberate simplifications (single-user desktop app):

- **No `client_id`/`user_id` multi-tenancy** — one Tauri user per
  `quant serve`; the `<data_dir>` *is* the tenancy boundary. Adding a path
  prefix later is additive.
- **JSON + HTTP status codes** instead of TV's multipart forms and
  `{"status": "ok"|"error"}` envelope.
- **No `symbol`/`resolution` in the list envelope** — TV's load dialog shows
  them, but our layouts are multi-pane/multi-symbol, so `name` + `updated_at`
  carry the dialog.

### 4. Drawings document (TV "save drawings separately")

TV's `saveload_separate_drawings_storage` featureset detaches drawings from
the layout blob. `saveLineToolsAndGroups(context)` receives a
`LineToolsAndGroupsState` — `sources: Map<uuid, drawingState | null>` (`null`
= tombstone) and `groups: Map<uuid, uuid[] | null>` — and
`loadLineToolsAndGroups(layoutId, chartId, requestType, ctx)` answers filtered
requests: `allLineTools`, `mainSeriesLineTools` (current symbol),
`lineToolsWithoutSymbol`, `studiesLineTools`. Association is **per-symbol**,
not per-layout: a trendline drawn on BTCUSD appears in every layout showing
BTCUSD.

Our existing `quant.drawings` map is already exactly this shape — keyed by
symbol, shared by every pane and layout — so we keep it and never embed
drawings in `LayoutDoc`:

- **Client** — `quant.drawings: Record<string, Drawing[]>` stays the single
  store; deletion removes the entry (TV's `null` tombstones collapse to plain
  removal — no multi-client merge to protect).
- **Server** — one document: `GET /drawings` / `PUT /drawings` →
  `<data_dir>/layouts/drawings.json`, same envelope + store code as layouts.
- **Filters** — we only need the `mainSeriesLineTools` case (lookup by
  symbol); `studiesLineTools` joins when 05-drawings adds indicator-pane
  drawings.
- **Groups** — TV's `groups` map lands with 05-drawings object-tree grouping;
  until then the field is absent, not empty.

### 5. Autosave, dirty tracking + restore semantics

TV's dirty rule is exactly **"anything undoable"**: any user action that lands
on the undo stack marks the layout unsaved and fires `onAutoSaveNeeded`,
throttled to at most once per `auto_save_delay` seconds (default 5). We adopt
the same rule — *dirty ⇔ the mutation lands in a persisted document* — with
each document keeping its own dirty bit:

| Event-bus mutation | Dirties |
|---|---|
| pane symbol/interval/venue/chart-type change · indicator add/remove/reorder/reconfigure · grid change · panel open/close · pane scale/range change · sync toggle | layout doc |
| drawing create/move/edit/delete/group/style | drawings doc |
| theme/locale/timezone/feature-flag change · favorites/toolbars · watchlist edits | user-settings doc |

Anything *not* undoable (crosshair position, hover, dialog open) never dirties.

- **Debounce** — client-side, `AppConfig.autoSaveDelaySec` (our
  `auto_save_delay`); the mutations above emit `layout-changed` on the event
  bus (01-widget plan) — our `onAutoSaveNeeded` — and one shared debouncer
  flushes every dirty document in a pass: synchronous localStorage
  write-through + one `PUT` per dirty doc.
- **Restore last chart** — boot order: render from localStorage immediately,
  then `GET /layouts/_last` (or `AppConfig.loadLastLayout`'s named id) and
  reconcile — same server-first merge `lib/alerts.ts` uses.
- **Conflicts** — last-write-wins for now; the server echoes `updated_at`, and
  the client keeps the echo so a later CAS/If-Unmodified-Since upgrade is
  additive, not a schema break.

### 6. Snapshot links (TV `snapshot_url`) — deferred

TV's copy-link sharing is a widget option, not the save/load adapter: the
library `POST`s the rendered chart image to a `snapshot_url` endpoint you
host, the server stores it and returns the image URL, and that unlocks the
**Copy link / Open in new tab / Tweet** items in the camera menu
(`header_screenshot` featureset gates the button;
`takeClientScreenshot(options)` returns a canvas for client-side use;
`snapshot_trading_drawings` includes orders/positions). Our call:

- **Now (06-shell)** — client path only: canvas → `toBlob()` → PNG download +
  clipboard copy. No server round-trip, works offline.
- **Deferred** — a `POST /snapshots` route storing PNGs under
  `<data_dir>/snapshots/` and returning a `quant serve` URL: the link only
  resolves inside the LAN/host, so it waits for an actual sharing story.
- **Recorded so nobody wires it wrong**: snapshots are *not* layout state —
  they never touch `LayoutDoc`, the drawings doc, or autosave.

**Done when:** the snapshot button exports a PNG with drawings + indicators
visible, and this doc is the only place a server snapshot route is proposed.

**Done when (whole plan):** save/rename/load/delete named layouts survives restart from
localStorage alone (F1); with a server, layouts sync across machines, autosave
`PUT`s after the debounce window, and a fresh client restores `_last` on boot
with indicator configs intact (B3); a drawing made on a symbol in one layout
appears when any other layout opens that symbol, and syncs via `/drawings`.
