# Symbology — symbol info and the catalogue

> Mirrors TV docs: **Connecting Data → Symbology** (`LibrarySymbolInfo`, sessions, resolutions).

![Symbology mapping](symbology.svg)

## TV feature surface

`resolveSymbol` returns a `LibrarySymbolInfo` that drives everything the chart
knows about an instrument:

| Field | What it drives |
|---|---|
| `ticker` / `name` / `description` | Identity + legend/search display text |
| `type` (`stock`, `crypto`, …) | Search filters, feature defaults |
| `exchange` / `listed_exchange` | Display + search grouping |
| `session` (e.g. `0930-1600`, `24x7`) + `timezone` | Session breaks, extended-hours shading, bar alignment |
| `pricescale` / `minmov` | Price formatting and tick size (e.g. 100/1 → 2 decimals) |
| `has_intraday` / `has_seconds` / `has_ticks` | Which resolutions the chart may request |
| `supported_resolutions` | The interval menu for this symbol |
| `currency_code` (+ conversion) | Price-scale currency label / conversion menu |

## Our state

| Piece | Status | Where |
|---|---|---|
| Catalogue enumeration | ✅ | `GET /symbols` — one row per (symbol, venue), enumerated from the on-disk Parquet catalogue (`src/server/symbols.rs::catalogue`) |
| Search | ✅ | `GET /search` over the same entries |
| `SymbolEntry` shape | 🟡 | `{symbol, venue, timeframes[]}` only (`ui/src/lib/api.ts`) — no description/type/pricescale/currency |
| Supported resolutions | 🟡 | `timeframes` = what's actually backfilled (`1m 5m 15m 1h 6h 1d`, `ui/src/types.ts::TIMEFRAMES`); no seconds/ticks/ranges |
| Sessions / timezone | ⛔ | all current venues (coinbase/kraken/binance) are 24/7 crypto; no session model |
| Price formatting | 🟡 | UI formats generically; no per-instrument `pricescale`/`minmov` |

## Plan

1. **Enrich `SymbolEntry`** toward `LibrarySymbolInfo` — additive fields on
   `GET /symbols` (and echoed by `/search`), sourced from venue instrument
   specs at backfill time, stored in the catalogue, never invented:
   `description`, `type` (`crypto` now; `prediction` when Polymarket/Kalshi
   join the `Venue` enum), `base`/`quote` currency, `pricescale`/`minmov`
   (from the venue's tick size), `exchange` = venue display name.
2. **Wire consumers** — `SymbolSearch` shows description/type; `ChartLegend`,
   price scale, `DetailsPanel`, and `Watchlist` format with
   `pricescale`/`minmov` instead of generic rounding; per-symbol interval menu
   already derives from `timeframes` (keep it registry-driven — no per-venue
   special cases in components).
3. **Sessions — deferred.** Everything catalogued today trades 24/7, so
   `session: 24x7` is implicit. Revisit when a session-bearing venue (equities
   or Kalshi hours) lands; then add `session`/`timezone` fields plus
   extended-hours shading (03-chart).
4. **Ticks / seconds / range resolutions — deferred.** Needs backend
   aggregation from trades (roadmap "custom seconds/tick/range intervals");
   until then `has_intraday: true`, `has_seconds/has_ticks: false` is the
   honest answer.

**Done when:** `GET /symbols` returns enriched entries for every catalogued
instrument with venue-sourced (never fabricated) metadata; search, legend,
scales, and watchlist all render from those fields; `resolveSymbol`'s row in
[datafeed-api.md](datafeed-api.md) flips to ✅ with sessions/ticks explicitly
deferred.
