# Datafeed API — method-by-method mapping

> Mirrors TV docs: **Connecting Data → Datafeed API / UDF**.

![Datafeed API mapping](datafeed-api.svg)

## TV feature surface → our equivalent

| TV method | What TV uses it for | Our equivalent | Status |
|---|---|---|---|
| `onReady` | Async boot: exchanges, symbol types, supported resolutions, capability flags | No call needed — client-side static config: `ui/src/lib/chartConfig.ts` + per-instrument `timeframes` from `GET /symbols` | ✅ |
| `searchSymbols` | Type-ahead in symbol search | `GET /search?query=&venue=` → `QuantClient.search()`; case-insensitive substring, prefix-ranked, capped at 50 (`src/server/symbols.rs`) | ✅ |
| `resolveSymbol` | Full `LibrarySymbolInfo` before a chart loads | `GET /symbols` → `SymbolEntry {symbol, venue, timeframes}` — resolves, but the metadata is thin (see [symbology.md](symbology.md)) | 🟡 |
| `getBars` | Historical OHLCV pages | `GET /bars?symbol&tf&venue&from&to` → `QuantClient.bars()`, Unix-seconds bars from the Parquet catalogue | ✅ |
| `subscribeBars` / `unsubscribeBars` | Live bar ticks pushed into the chart | 15s `usePolling` re-fetch of `/bars` + `/events` SSE pings (`useEventStream`); **gap: true streaming — B6** ([streaming.md](streaming.md)) | 🟡 |
| `getQuotes` / `subscribeQuotes` | L1 quotes for watchlist / details / order ticket | `GET /quote/{symbol}` — route **exists but returns 404**: `AppState.latest_quotes` is never populated; `src/server/http.rs:48-55` documents that a background task streaming `coinbase_ws::stream_quotes` into it is the next step — **B1**. Meanwhile `useQuotes` derives last/change from daily bars | 🔷 |
| `getServerTime` | Clock sync for the bar-close countdown | None (`/health` returns `ok` only); trivial to add when the countdown feature lands (03-chart) | ⛔ |
| `getMarks` / `getTimescaleMarks` | Event badges on bars / the time axis | None yet. Planned: an events source — splits/dividends/earnings for equities (⛔️ext), halts/listings for crypto | ⛔ |
| `subscribeDepth` / `unsubscribeDepth` | L2 book for the DOM panel | Internal `MarketData::Book` streams exist for Kraken/Binance/Polymarket/Kalshi (`src/plugins/ingress/data_source/*_ws.rs`) but there is **no HTTP/WS book endpoint** — **B4** | 🟡 |

## The UDF analogue

TV ships **UDF** so integrators don't have to hand-write a datafeed: a fixed
REST protocol (`/config`, `/symbols`, `/search`, `/history`, `/marks`, …) plus
an adapter class that speaks it. We already live on that model: the `quant
serve` REST surface **is** our UDF protocol (routes in `src/server/http.rs`),
and `QuantClient` (`ui/src/lib/api.ts`) is the adapter. Parity work is
therefore always "add/extend a route + a `QuantClient` method", never "invent a
datafeed layer".

## Plan

1. **B1 — quotes** ([streaming.md](streaming.md)): background task feeding
   `latest_quotes`; `/quote/{symbol}` answers; quotes pushed on `/events`.
   Closes the `getQuotes`/`subscribeQuotes` row.
2. **Symbol-info enrichment** ([symbology.md](symbology.md)): grow
   `SymbolEntry` toward `LibrarySymbolInfo`; flips `resolveSymbol` to ✅.
3. **B6 — true `subscribeBars`**: live bar updates over SSE replacing the 15s
   poll; the chart's update path becomes push-driven.
4. **B4 — depth**: `GET /book/{symbol}` snapshot + stream over the existing
   internal `MarketData::Book` feeds; closes `subscribeDepth`.
5. **Marks**: once an events source exists (crypto halts/listings first,
   equity corporate actions ⛔️ext), serve `GET /marks?symbol&from&to` and
   render via the chart markers API. `getServerTime` rides along whenever the
   countdown lands.

**Done when:** every row above is ✅ or carries an explicit deferred milestone;
no method is emulated with fake data — a missing capability returns a real
error (like `/quote`'s 404 today), never a stub value.
