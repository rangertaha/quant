# Portfolio Manager — the `PORT` app

> **Beyond-TV.** TradingView has no portfolio concept; the reference is your
> fund-terminal screenshots (`docs/.imgs/`: portfolio hierarchy, position
> detail, portfolio construction) and the M3 **sleeves** concept the engine
> already carries. This is the app that turns positions/bots/accounts into
> managed portfolios with NAV and attribution.

![Portfolio manager wireframe](portfolio-manager.svg)

## The model

| Concept | Contract |
|---|---|
| `Portfolio` entity | `{id, name, currency, parentId?, members: Member[]}` — a **named hierarchy**: fund → sub-portfolios → leaves. `Member = {kind: 'bot'\|'account'\|'sleeve'\|'filter', ref}` (`filter` = rule-based membership, e.g. "all Kraken accounts") |
| Valuation | NAV per node in the portfolio's valuation currency; positions valued off live quotes (B1) / marks; conversion via symbology currency fields |
| Computed series | per-node `nav`, `pnl` (daily/accum/MTD/YTD), `aror`, `exposure` — computed server-side on a schedule + on fill events, written to the **analysis DB**, queryable via `POST /query` (B7) |
| Attribution | child-node contribution to parent PnL; per-bot attribution joins the Trade Journal's fill analytics |
| Storage | portfolio definitions are **entities** (near-term: JSON store in the `alerts.rs` pattern under `<data_dir>/portfolios/`; grows into the [[data-platform]] entity store with the Entity Viewer) — definitions are shared assets, **not** profile-scoped |

## Views (each = composition, per the screenshots)

| View | Screenshot | Composed of |
|---|---|---|
| **Hierarchy** — tree of portfolios with NAV / Accum / Today / 7D / MTD / AROR columns, zero-asset filter | `portfolio-hierarchy-dashboard` | `<DataTable>` hierarchy mode + `format` (signed+colored) + `<StatStrip>` header |
| **Performance** — Daily & Accum PnL, PnL%, period PnL panels with range brushes | same | `<SeriesRenderer>` + `<TimeRangeProvider>` (one range control, all panels) + optional `<CrosshairProvider>` |
| **Position detail** — per-node assets/positions with grouping chips (by venue / underlying / custom saved views), exposure + margin tables, trades/funding side rail | `portfolio-position-detail-dashboard` | `<DataTable>` saved views + `useQuery` + `useTrades`/funding rows |
| **Construction** — define/edit the hierarchy, membership rules, target allocations; rebalance *suggestions* only (orders always go through the 08 paper path) | `Portfolio_construction` | `<SchemaForm>` (entity schema) + `<DataTable>` + allocation viz |

All views are also `vizRegistry`-reachable, so any of them drops into a
custom dashboard (09) or its own window (06).

## Backend (rows in [backend-contract](../00-architecture/backend-contract.md))

1. Portfolio entity CRUD (`/portfolios`, JSON-store pattern now; entity store later).
2. NAV/PnL series computation → analysis DB (schedule + fill-triggered), exposed via B7 `/query`.
3. Depends on B5 positions/fills for live valuation; runs artifacts already cover backtest-side series.

## Plan

1. Entity + zod schema + `/portfolios` CRUD; Hierarchy view over manually
   defined portfolios valued from existing account state.
2. NAV series job → analysis DB; Performance view via `useQuery`.
3. Position-detail view with grouping chips + saved views.
4. Construction editor + `filter` membership + attribution columns.

**Done when:** the three screenshot views render from real portfolios over
real data; a portfolio node's NAV series is queryable in the Data Browser and
usable as a dashboard panel; rebalance output is suggestions only.
