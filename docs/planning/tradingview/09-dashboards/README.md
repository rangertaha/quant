# 09 · Dashboards — Grafana-style custom panels

> **Beyond-TV differentiator.** TradingView has nothing like this; Grafana is
> the reference model, and the fund-dashboard screenshots in
> [design-references](../00-architecture/design-references.md) are the visual
> target. User-composable dashboards: a grid of panels, each panel =
> **visualization × query**, persisted like any layout.

![Dashboard builder wireframe](dashboards.svg)

## The Grafana model, mapped onto our architecture

| Grafana concept | Ours | Built from |
|---|---|---|
| Dashboard (grid of panels) | `DashboardDoc` — grid cells of `PanelConfig`s, stored via [07-storage](../07-storage/README.md) (`/dashboards`, same CRUD shape as `/layouts`) | `LayoutStore` pattern |
| Panel | `<VizPanel config>` — chrome + viz + query binding | `<PanelFrame>` + `vizRegistry` |
| Visualization types | `vizRegistry` (L2): `timeseries`, `stat`, `table`, `tree-table`, `quote-tiles`, `heatmap`, `gauge`, `ladder` | `<SeriesRenderer>`, `<StatTile>`, `<DataTable>`, `<Ladder>` |
| Datasource + query | `QuerySpec` union: `{kind:'sql', db, q}` over the **DataFusion `/query` route** — `db` selects a per-concern store (**market-data** Parquet catalog · **analysis** · **orders** SQLite · runs/jobs artifacts) · `{kind:'stream', hook}` (quotes/bars/orders/book SSE) | L0 hooks + new `useQuery(spec)` |
| Query editor | SQL textarea + schema browser (tables the server exposes read-only: bars catalog, runs, orders, fills, jobs) | `<SchemaForm>` + editor |
| Variables/templating | `$symbol`, `$timeframe`, `$venue` interpolated into `QuerySpec`, bound to the dashboard or inherited from `appEvents` (active symbol) | `appEvents`, `AppConfig` |
| Edit mode | drag/resize grid, add-panel picker, per-panel `<SchemaForm>` options | grid lib + registries |
| Time range | dashboard-level range control, panels inherit via `<TimeRangeProvider>` (Grafana's picker ≈ our `RangeBar` presets) | providers ([00-architecture](../00-architecture/components.md)) |
| Shared crosshair | optional per-dashboard `sharedCrosshair` — hover on one graph marks the time on all in scope | `<CrosshairProvider>` |

**Placement — a panel goes anywhere.** One `PanelConfig`, three placement
targets, no re-authoring:
1. a **dashboard grid cell** (drag/resize, the Grafana default);
2. a **dock slot** in the shell — any custom panel can register into the
   right rail or bottom tabs like a built-in (`panelRegistry` entry minted
   from the `PanelConfig`);
3. **its own window**
   ([06-shell/detached-windows](../06-shell/detached-windows.md)) — a
   portfolio dashboard on monitor two is the headline use-case.

## Why this is cheap here and hard elsewhere

- The four heavy primitives (`<SeriesRenderer>`, `<DataTable>`,
  `<PanelFrame>`, hooks) already exist in the
  [component catalogue](../00-architecture/components.md) with other owners —
  dashboards only add `vizRegistry`, `<VizPanel>`, `<StatTile>`, `useQuery`,
  and the grid editor.
- **DataFusion is already in the server.** A read-only `POST /query`
  (SQL → Arrow/JSON, allow-listed tables, row/time limits) turns every store —
  bars catalog, runs, orders, fills, jobs — into a Grafana-grade datasource.
  This is the one backend addition
  ([backend-contract](../00-architecture/backend-contract.md)).
- Our differentiator surfaces (Runs equity curves, bot performance, account
  PnL, job history) become *user-arranged dashboards* instead of hardcoded
  panels — the fund-dashboard screenshots recreated from real data.

## Our state

| Piece | Status |
|---|---|
| Fixed panels (Runs/Bots/Jobs/Account) with hardcoded layouts | ✅ — become default, non-custom dashboards |
| `vizRegistry` · `<VizPanel>` · `<StatTile>` · grid editor · `useQuery` | ⛔ |
| `POST /query` (DataFusion, read-only, allow-listed) | ⛔ backend |
| PnL/equity time-series for account (portfolio-dashboard data) | 🟡 runs artifacts exist; live account series needs B5 state |

## Plan

1. **`vizRegistry` + `<VizPanel>` + `<StatTile>`** — render a hardcoded
   `DashboardDoc` (no editor yet); rebuild the Runs panel as one to prove it.
2. **`POST /query`** (backend): DataFusion SQL, read-only, allow-listed
   tables, limits; `useQuery` hook with refresh interval.
3. **`DashboardDoc` CRUD** in 07-storage (`/dashboards`) + dashboards in the
   layout/tab system + detachable.
4. **Edit mode**: drag/resize grid, add-panel picker, `<SchemaForm>` panel
   options, `$variables`.
5. **Ship defaults as a template gallery**: "New dashboard" opens a picker —
   Portfolio (stat header + PnL series + positions tree), Venue health (quote
   tiles + spreads), Bot fleet (per-bot equity + tables), or blank — each
   template a stock `DashboardDoc` cloned on selection (the screenshots, from
   real data; never a bare empty grid as the only path).

**Done when:** a user builds, saves, detaches, and restores a custom dashboard
querying live data with zero code; the default dashboards are themselves
`DashboardDoc`s, not components.
