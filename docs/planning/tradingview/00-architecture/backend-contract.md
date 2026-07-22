# Backend contract — what the server owes the React architecture

The component model is backend-blind above L0: surfaces compose primitives,
primitives read hooks, hooks read `quant serve`. That makes the backend's
obligations exactly enumerable — **each L0 hook / L1 store is a contract, and
these are the ones the server can't fulfill today.** Milestones are the B-track
in [../../tradingview-parity-roadmap.md](../../tradingview-parity-roadmap.md).

![Backend contract map](backend-contract.svg)

## Gaps, by consuming hook/store

| React contract | Backend gap | Milestone | Blocks |
|---|---|---|---|
| `useQuotes` | `AppState::latest_quotes` never populated → `/quote/{sym}` 404s; no quote SSE topic. Need the L1 feed task (17-field payload, 02-datafeed) | **B1** — deepest unblock | live Watchlist/Details, alert firing, ticket price seed, DOM header |
| `useBars` (live) | real-time = 15s poll; no `subscribeBars`-style bar tick on `/events`. Also `/bars` lacks TV's `countBack` / `noData` paging semantics (round-2 finding) | **B6** | chart tick, countdown, replay-to-live handoff |
| `useBook` | internal `MarketData::Book` (Kraken/Binance/Polymarket/Kalshi) has no HTTP/SSE endpoint; `BookSnapshot.bids` needs contract-order sorting | **B4** | `<Ladder>`/DOM panel, click-to-trade |
| `LayoutStore` (server tier) | no `/layouts`, `/drawings`, `/templates`, `/settings` routes — localStorage is the only tier | **B3** | cross-machine layouts, detached-window restore fidelity, template sharing |
| `useOrders` / `usePositions` / `useFills` | no `GET /positions` `/fills` `/balances`; no paper `POST /orders` + `/orders/preview` (risk-gate dry-run); no SSE `order/position/execution/notification` topics | **B5** (last, paper-only) | Account Manager, order ticket, chart trade overlays |
| alerts (server side) | `alerts.rs` stores definitions only; no evaluator, fire-history, or SSE `alert` topic (needs B1 quotes) | **B2** | alert firing with app closed, fire log, notifier delivery |
| `useMarks` | no events store / `GET /marks` (splits, dividends, earnings, halts, listings) | post-B1 | bar marks + timescale marks layers |
| `SymbolSearch` / Details | `/search` response lacks `SearchSymbolResultItem` fields (`type`, `exchange`, `logo_urls`); no `GET /symbol/{sym}/meta` (52w, sector, perf); `/symbols` catalogue misses symbology fields (`pricescale`, `minmov`, `session`, `timezone`) | B-track, small | search facets, Details panel fundamentals, correct price formatting from server truth |
| `SeriesRenderer` `source:'server'` | `/indicators/{kind}` serves only sma/ema; udwf registry needs RSI/MACD/BBands/ATR/VWAP/Stoch to close the client-vs-engine parity gap | **B6** | server-computed studies, bot/chart indicator agreement |
| `useEventStream(topics[])` | `/events` is a single firehose — no topic filtering/subscription params; every new SSE payload above multiplies fan-out | with **B1** (design once) | efficient multi-window streaming (each detached window opens its own stream) |
| `useQuery(spec)` (09-dashboards) | no `POST /query` — read-only DataFusion SQL over the per-concern stores (market-data catalog, analysis, orders, runs/jobs), allow-listed tables, row/time limits, Arrow/JSON out | **B7** (new) | Grafana-style custom panels; portfolio/venue/bot dashboards from real data |
| `useTrades` (tape, 08/pro-features) | no trades SSE topic/route — venue plugins see prints internally, nothing exposed | with **B4** | Time & Sales tape, depth-adjacent viz; later footprint/volume-profile aggregation |
| Rhai Studio (10-apps) | bot source + hot-reload + Rhai host exist ✅; missing: standalone script library CRUD + ad-hoc eval route | with **F8** | script save/load, eval console |
| Entity Viewer (10-apps) | entity CRUD beyond symbols/plugins/secrets — full entity store is the [[data-platform]]/SurrealDB backlog | ⏸ ext | full editor; near-term viewer runs on existing routes |
| Funding/OI Monitor (10-apps, pro-features) | funding-rate + open-interest ingestion from venue plugins → analysis DB (queryable via B7) | ⛔ new (feeds [[arbitrage-support]] too) | funding tables/series, cross-venue funding spread, basis panels |
| Portfolio Manager (10-apps) | portfolio **entity** (named hierarchy grouping bots/accounts/sleeves — extends M3 sleeves; entity store candidate like Entity Viewer) + computed NAV/PnL series per node → analysis DB | ⛔ new (with/after B5 state) | portfolio tree, NAV/AROR columns, allocation + attribution, construction view |
| Profiles (07-storage, Settings app) | `profile` scope on the B3 storage routes (`<data_dir>/profiles/<id>/…`) + profile CRUD | with **B3** | named personas: per-profile settings/keybindings/layouts/dashboards/watchlists |
| News Center (10-apps) | `/news/sources` `/news/feeds` `/news/filters` CRUD + RSS/Atom fetcher task (ETag, dedupe, server-side word filters) + `GET /news` + `news` SSE topic | ⛔ new (keyless — un-blocks the 06 news panel) | headlines panel, source/feed/filter management, filter-driven alerts |
| Risk Monitor (10-apps) | `GET /risk` (config + live utilization) · audited `PUT /risk` (loosening-while-armed rejected server-side) · `GET /risk/schema` · `GET /risk/log` + `risk` SSE (gate decisions) | ⛔ new (gate/sizer already compute it — expose it) | risk UI: gauges, gate log, limits editor; kill-switch reuses `/commands` ✅ |
| Alerts framework (10-apps) | `alerts.rs` rule-model upgrade (price/series/drawing/**query** sources, ok→pending→firing states) + scheduled query-rule evaluator over B7 + `GET /alerts/history` + `alert` SSE + notifier routing w/ cooldown | extends **B2** (+B7 for query rules) | right-click-anywhere alerts, dashboard-panel alerts, Alerts Center |
| Bot Console (10-apps) | `GET /bots/{name}/logs` (ring buffer) + `bot-log` SSE topic (the UI face of the [[observability]] backlog, task #40) · per-bot declared action schemas (`/commands/schema` pattern) · status enrichment (uptime, last-error, live equity/PnL series) | ⛔ new (bots/actions/commands routes ✅) | fleet table, live log tail, schema-rendered custom actions |

## Deferred (documented, not scheduled)

- Seconds/ticks/range **interval aggregation** + server-side Renko/Kagi/P&F.
- **Computed/spread symbols** (`BTC-USD/ETH-USD`) — DataFusion fit.
- **Sessions/corporate-actions data** (session strings, splits/divs adjust,
  currency/unit conversion) — needs an equity-style venue; crypto is 24/7.
- **News source** — external, keyed (⛔ext; data-platform candidate).
- Snapshot-link server (`snapshot_url`) — client PNG covers desktop needs.

## Contract rules (from 02-datafeed, binding on every route above)

Bars strictly ascending, unique times; empty-window vs `noData` distinguished;
countBack satisfied over range when both present; the live tick's first bar
time equals the last history bar time (seam rule); resets are re-snapshots,
not patches; declared `delay` honored. SSE topics carry typed payloads that
match their HTTP snapshot twins — a hook must be able to hydrate from HTTP
and stay live from SSE without shape conversion.

**Done when:** every row's route + SSE topic exists, its hook consumes it with
no client-side shimming, and the two ⛔-deepest consumers (Watchlist live via
B1, chart tick via B6) run with polling deleted.
