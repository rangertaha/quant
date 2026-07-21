# Layouts API — the layout document and its routes

> Mirrors TV docs: **Saving and Loading Charts** → REST charts-storage API,
> `auto_save_delay` / `onAutoSaveNeeded`, `saved_data` / `load_last_chart`.

![Layout document schema and route flow](layouts-api.svg)

## TV feature surface

- **Chart record** — the REST service stores a chart as an opaque `content`
  blob plus `id`, `name`, `symbol`, `resolution`, `timestamp`; the library
  serializes/deserializes the blob itself.
- **Autosave** — `auto_save_delay` (seconds) debounces; `onAutoSaveNeeded`
  fires when anything savable changed; host calls `widget.save()`.
- **Restore last chart** — `load_last_chart: true` loads the user's most
  recent chart at boot; `saved_data` injects a specific one.
- **Conflicts** — TV's hosted service is last-write-wins per chart id.

## Our state

- `lib/layouts.ts` — grid presets (`LayoutId`, `LayoutDef`) + `PaneState`
  (symbol, timeframe, venue, chartType, indicators, range) — ✅ but unnamed,
  single, and localStorage-only (`quant.layout`).
- Drawings live outside it (`quant.drawings`, per-symbol) — 🟡.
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
  drawings: Record<string, Drawing[]>  // per-symbol, TV's "save drawings
                                       //   separately": keyed by symbol so they
                                       //   follow the symbol across panes
  panels: { right: string[]; bottom: string[] }  // visible panel ids
  config: AppConfig             // embedded 01-widget config snapshot
  updated_at: string            // RFC 3339, echoed by the server
}
```

`name`-less autosaves go to a reserved `_last` document (restore-last-chart).

### 2. Server routes (milestone **B3**, `src/server/layouts.rs`)

`LayoutStore` follows `alerts.rs` / `RunStore`: one JSON file per layout under
`<data_dir>/layouts/{id}.json`, written on mutate, reloaded on read; the
document body is stored verbatim (server treats it as opaque except envelope
fields, like TV's `content` blob).

| Route | Behavior | Status |
|---|---|---|
| `GET /layouts` | list envelopes only: `{id, name, updated_at}` | ⛔ |
| `POST /layouts` | create; server echoes doc with fresh `updated_at` | ⛔ |
| `GET /layouts/{id}` | full document | ⛔ |
| `PUT /layouts/{id}` | upsert full document (autosave path) | ⛔ |
| `DELETE /layouts/{id}` | remove file | ⛔ |

### 3. Autosave + restore semantics

- **Debounce** — client-side, `AppConfig.autoSaveDelaySec` (our
  `auto_save_delay`); any store mutation emits `layout-changed` on the event
  bus (01-widget plan) — our `onAutoSaveNeeded` — and the debouncer coalesces
  into one localStorage write + one `PUT /layouts/{id}`.
- **Restore last chart** — boot order: render from localStorage immediately,
  then `GET /layouts/_last` (or `AppConfig.loadLastLayout`'s named id) and
  reconcile — same server-first merge `lib/alerts.ts` uses.
- **Conflicts** — last-write-wins for now; the server echoes `updated_at`, and
  the client keeps the echo so a later CAS/If-Unmodified-Since upgrade is
  additive, not a schema break.

**Done when:** save/rename/load/delete named layouts survives restart from
localStorage alone (F1); with a server, layouts sync across machines, autosave
`PUT`s after the debounce window, and a fresh client restores `_last` on boot
with drawings and indicator configs intact (B3).
