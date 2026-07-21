# Symbology — symbol info and the catalogue

> Mirrors TV docs: **Connecting Data → Symbology / Trading Sessions**
> (`LibrarySymbolInfo`, session strings, resolution grammar).

![Symbology mapping](symbology.svg)

## TV feature surface

`resolveSymbol` returns a `LibrarySymbolInfo` that drives everything the chart
knows about an instrument. Full field-level contract, mapped to our
`GET /symbols` catalogue entry (`SymbolEntry`, `ui/src/lib/api.ts`):
**✅ exists** · **🟡 planned** (additive catalogue field, venue-sourced) ·
**⏸ deferred** (documented, revisit on trigger) · **— N/A** (no analogue
needed).

### Identity & display

| TV field | Type | Req | What it drives | Ours |
|---|---|---|---|---|
| `ticker` | `string` | ✓ | Unique id used for all datafeed requests (`EXCHANGE:SYMBOL` form; avoid other colons) | ✅ `symbol` + `venue` pair is our key |
| `name` | `string` | ✓ | User-visible name within the exchange (need not be unique) | ✅ `symbol` |
| `base_name` | `string[]` | — | Underlying symbols for spread/synthetic tickers | — no spreads |
| `description` | `string` | ✓ | Legend + search result text | 🟡 |
| `long_description` | `string` | — | Extended description (details widget) | ⏸ |
| `type` | `string` | — | `stock`/`crypto`/`forex`/… — search filters, feature defaults | 🟡 `crypto` now; `prediction` when Polymarket/Kalshi join `Venue` |
| `exchange` | `string` | ✓ | Display: exchange the ticker trades on | 🟡 venue display name |
| `listed_exchange` | `string` | — | Primary listing exchange | — same as `exchange` for us |
| `sector` / `industry` | `string` | — | Details widget classification (stocks) | — ⛔️ext no equities |
| `logo_urls` | `string[]` | — | Symbol logo(s) in legend/search | ⏸ venue-provided icons only, never invented |
| `exchange_logo` | `string` | — | Exchange logo in legend/search | ⏸ |

### Sessions & time

| TV field | Type | Req | What it drives | Ours |
|---|---|---|---|---|
| `session` | `string` | ✓ | Bar alignment, session breaks (grammar below) | ⏸ implicit `24x7` — all venues crypto |
| `session_display` | `string` | — | Displayed hours when they differ from `session` | ⏸ |
| `session_holidays` | `string` | — | `YYYYMMDD,YYYYMMDD,…` non-trading days | ⏸ |
| `corrections` | `string` | — | Irregular days (grammar below): `1000-1845:20181113;1000-1400:20181114` | ⏸ |
| `timezone` | `string` | ✓ | IANA exchange timezone (`America/New_York`, `Etc/UTC`) | ⏸ `Etc/UTC` implicit |
| `subsession_id` / `subsessions` | `string` / `LibrarySubsessionInfo[]` | — | Regular/extended/pre/post sub-sessions for ETH shading (shapes below) | ⏸ with sessions |
| `expired` / `expiration_date` | `bool` / `unix` | — | Expired futures/options handling | 🟡 needed for Polymarket/Kalshi market close |

### Price & volume formatting

| TV field | Type | Req | What it drives | Ours |
|---|---|---|---|---|
| `format` | `'price'\|'volume'` | ✓ | Price-label formatting mode | 🟡 `price` |
| `pricescale` | `number` | ✓ | `10^n` of decimals: tick 0.01 → `minmov 1, pricescale 100`; tick 0.0125 → `minmov 125, pricescale 10000` | 🟡 from venue tick size |
| `minmov` | `number` | ✓ | Min price movement numerator (see above) | 🟡 |
| `minmove2` | `number` | — | Fraction-of-fraction (`x'y'z`) / pips (`10` for forex) | — |
| `fractional` | `boolean` | — | 1/32-style fractional display (`minmov 1, pricescale 32, fractional: true`) | — |
| `variable_tick_size` | `string` | — | Price-dependent ticks: `'0.01 10 0.02 25 0.05'` = 0.01 below 10, 0.02 to 25, 0.05 above | ⏸ some crypto venues have these |
| `volume_precision` | `number` | — | Volume decimals (crypto needs >0) | 🟡 from venue base increment |

### Resolution capabilities (grammar below)

| TV field | Type | Req / default | What it drives | Ours |
|---|---|---|---|---|
| `supported_resolutions` | `ResolutionString[]` | — | The interval menu for this symbol | ✅ `timeframes[]` (backfilled tfs) |
| `has_intraday` | `boolean` | ✓ | May request minute data at all | ✅ implied true |
| `has_seconds` / `has_ticks` | `boolean` | `false` | May request `S` / `T` resolutions | ✅ honest `false` |
| `has_daily` | `boolean` | ✓ | May request `D`; else built from intraday | ✅ implied true |
| `has_weekly_and_monthly` | `boolean` | ✓ | May request `W`/`M`; else built from `D` | 🟡 we serve `1d` and roll up client-side |
| `has_empty_bars` | `boolean` | `false` | Synthesize empty bars for session gaps (incompatible with the `disable_resolution_rebuild` featureset) | — stays `false`: we never fabricate bars; gaps page via `no_data`/`next_time` ([datafeed-api.md](datafeed-api.md)) |
| `build_seconds_from_ticks` | `boolean` | `false` | Build `S` bars from tick data | ⏸ |
| `intraday_multipliers` | `string[]` | `['1']` | Which minute counts the server serves; others built client-side (e.g. serve `1,60`, chart builds `5` from `1`) | ✅ analogue: `timeframes` are served exactly |
| `seconds_multipliers` | `string[]` | — | Same for seconds | ⏸ |
| `daily_multipliers` / `weekly_multipliers` / `monthly_multipliers` | `string[]` | `['1']` | Same for `D`/`W`/`M` | — |
| `visible_plots_set` | `'ohlcv'\|'ohlc'\|'c'` | — | Hide volume / line-only instruments (e.g. indices) | — all OHLCV |

### Data status, currency & price source

| TV field | Type | Req | What it drives | Ours |
|---|---|---|---|---|
| `data_status` | `'streaming'\|'endofday'\|'delayed_streaming'` | — | Legend status dot; `endofday`/`delayed_streaming` also show a "Data is delayed" legend section | 🟡 `endofday` honestly until B6, then `streaming` |
| `delay` | `number` | — | `0` realtime, `−1` end-of-day, `N` = delayed realtime by N seconds (pair with `data_status: 'delayed_streaming'`) | — all venue feeds realtime |
| `currency_code` | `string` | — | Price-scale currency label + conversion menu | 🟡 `quote` currency (e.g. `USD`) |
| `original_currency_code` | `string` | — | Pre-conversion currency | — no conversion |
| `unit_id` / `original_unit_id` / `unit_conversion_types` | `string` / `string` / `string[]` | — | Unit conversion (commodities) | — |
| `price_source_id` / `price_sources` | `string` / `SymbolInfoPriceSource[]` | — | "Price based on: last/bid/mark" selector | ⏸ mark vs last matters for prediction venues |

### Resolution string grammar

`ResolutionString` = `[<multiplier>]<unit>`; bare number = minutes.

| Form | Meaning | Examples |
|---|---|---|
| `<n>T` | ticks | `1T`, `100T` |
| `<n>S` | seconds | `1S`, `30S` |
| `<n>` | minutes (hours are minute counts) | `1`, `5`, `60`, `240` |
| `<n>D` | days | `1D`, `2D` |
| `<n>W` | weeks | `1W`, `3W` |
| `<n>M` | months (`12M` = year) | `1M`, `6M`, `12M` |

The chart requests only resolutions the server declares (via the
`*_multipliers` lists) and **builds the rest client-side** from the nearest
smaller served one. Our analogue today: `timeframes[]` = exactly what's
backfilled (`1m 5m 15m 1h 6h 1d`, `ui/src/types.ts::TIMEFRAMES`); no
client-side rollup except W/M from `1d`.

### Session string spec (documented now, built later)

| Rule | Syntax | Example |
|---|---|---|
| Regular session | `HHMM-HHMM`, end **non-inclusive** | `0930-1600` |
| 24/7 | literal | `24x7` |
| Multiple sessions/day | comma | `0930-1400,1430-1700` |
| Overnight (spans midnight) | start > end, or explicit prev-day `F` suffix (`Fn`, n ≤ 6, days back) | `1700F-2200`, `1900F3-1900` |
| Past-midnight end | times > 2400 | `0930-2730` (09:30 Mon → 03:30 Tue) |
| Day-of-week | `:n…` — 1=Sun … 7=Sat; combine with `\|` | `0900-1400:2` (Mon only), `0930-1630\|0900-1400:2` |
| First trading day | `n;` prefix | `1;0900-1630` (week starts Sunday) |
| Session history | `SESSION#YYYYMMDD/SESSION` (past changes only) | — |

### Advanced semantics — exact contracts, deferred honestly

Edge-case machinery documented now so a future schema lands right; none of it
blocks crypto parity.

| Contract | Exact semantics | Ours |
|---|---|---|
| `corrections` grammar | `SESSION:YYYYMMDD` per entry; multiple dates per session comma-joined **latest first** (`1000-1400:20180308,20180223`); multiple corrections semicolon-joined (`1000-1845:20181113;1000-1400:20181114`) | ⏸ with sessions — 24/7 venues have no irregular days |
| `LibrarySubsessionInfo` | `{id, description, session}` with `id ∈ regular \| extended \| premarket \| postmarket`; `subsession_id` names the one currently displayed (`'regular'` or `'extended'`); drives the extended-hours toggle + ETH shading | ⏸ with sessions |
| Variable tick size | `variable_tick_size` is a **plain string** (no interface): space-separated `tick bound tick bound … tick` — `'0.01 10 0.02 25 0.05'` = 0.01 below 10, 0.02 to 25, 0.05 above; price scale + order ticket round per band | ⏸ some crypto venues tier ticks; single `pricescale`/`minmov` first |
| Futures back-adjustment / settlement-as-close | **No `LibrarySymbolInfo` field exists** — on tradingview.com these are data-side features of continuous futures (Pine `ticker.new(settlement_as_close=…, backadjustment=…)`); a library datafeed bakes adjustments into the bars it serves and would flag the mode via `ticker` variants | ⛔ no futures venues; if continuous contracts ever land, adjusted vs. raw become two catalogue series, never a client-side rewrite |
| `price_sources` | `SymbolInfoPriceSource[]` `{id, name}` (e.g. Spot Price / Ask / Bid / Mark); `price_source_id` picks the one the served bars represent; shown in the series legend | ⏸ matters when Polymarket/Kalshi join — last-trade vs. mark/mid bars must be declared, not guessed |
| Currency conversion | `currency_code` (traded/display) + `original_currency_code` (pre-conversion) + widget `currency_codes` config; menu gated by the `pricescale_currency` featureset; the **datafeed** does the converting — chart just re-requests with `SymbolResolveExtension.currencyCode` | — single-currency pairs; `currency_code` = quote currency only |
| Unit conversion | `unit_id` (shown on price axis) + `original_unit_id` + `unit_conversion_types` (allowed group names) + widget `units` config; datafeed converts on `SymbolResolveExtension.unitId` | — no commodity-style units |

## Our state

| Piece | Status | Where |
|---|---|---|
| Catalogue enumeration | ✅ | `GET /symbols` — one row per (symbol, venue) from the Parquet catalogue (`src/server/symbols.rs::catalogue`) |
| Search | ✅ | `GET /search` over the same entries |
| `SymbolEntry` shape | 🟡 | `{symbol, venue, timeframes[]}` only — none of the 🟡 fields above yet |
| Supported resolutions | 🟡 | `timeframes` = backfilled tfs; no seconds/ticks |
| Sessions / timezone | ⏸ | all venues 24/7 crypto; no session model |
| Price formatting | 🟡 | UI formats generically; no per-instrument `pricescale`/`minmov` |

## Plan

1. **Enrich `SymbolEntry`** with every 🟡 row above — additive fields on
   `GET /symbols` (echoed by `/search`), sourced from venue instrument specs
   at backfill time, stored in the catalogue, never invented: `description`,
   `type`, `exchange`, `base`/`quote` (→ `currency_code`),
   `pricescale`/`minmov` (venue tick size), `volume_precision` (base
   increment), `data_status`, `expired`/`expiration_date` for prediction
   markets.
2. **Wire consumers** — `SymbolSearch` shows description/type; `ChartLegend`,
   price scale, `DetailsPanel`, `Watchlist` format with `pricescale`/`minmov`;
   interval menu keeps deriving from `timeframes` (registry-driven, no
   per-venue special cases).
3. **Sessions — deferred** until a session-bearing venue lands (equities,
   Kalshi hours): then `session`/`timezone`/`session_holidays`/`corrections`
   per the spec above + extended-hours shading (03-chart). The grammar is
   documented here so the schema lands right the first time.
4. **Ticks / seconds — deferred**: needs trade-level aggregation (roadmap
   "custom seconds/tick/range intervals"); until then `has_seconds/has_ticks:
   false` is the honest answer.

**Done when:** `GET /symbols` returns every 🟡 field for every catalogued
instrument with venue-sourced (never fabricated) metadata; search, legend,
scales, and watchlist render from those fields; `resolveSymbol` in
[datafeed-api.md](datafeed-api.md) flips to ✅ with ⏸ rows explicitly deferred.
