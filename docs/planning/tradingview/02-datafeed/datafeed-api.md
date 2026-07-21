# Datafeed API — method-by-method mapping

> Mirrors TV docs: **Connecting Data → Datafeed API / UDF**
> (`IDatafeedChartApi` + `IExternalDatafeed` + `IDatafeedQuotesApi`).

![Datafeed API mapping](datafeed-api.svg)

## TV feature surface

Boot sequence on first chart load: `onReady` → `resolveSymbol` → `getBars`
(repeated as the user scrolls left) → `subscribeBars`. Quotes and depth are a
separate interface (`IDatafeedQuotesApi`) used by watchlist/details/DOM.

**Required** (Advanced Charts): `onReady`, `resolveSymbol`, `getBars`,
`subscribeBars`, `unsubscribeBars`. **Optional**: `searchSymbols`, `getMarks`,
`getTimescaleMarks`, `getServerTime`, `getVolumeProfileResolutionForPeriod`.
**Trading Platform**: `getQuotes`/`subscribeQuotes`/`unsubscribeQuotes`
required before the Broker API; `subscribeDepth`/`unsubscribeDepth` optional
(gated by `broker_config.supportLevel2Data`).

### Exact signatures

```ts
// IExternalDatafeed
onReady(callback: OnReadyCallback): void                    // async → DatafeedConfiguration

// IDatafeedChartApi
searchSymbols(userInput: string, exchange: string, symbolType: string,
              onResult: SearchSymbolsCallback): void        // → SearchSymbolResultItem[]
resolveSymbol(symbolName: string, onResolve: ResolveCallback,
              onError: DatafeedErrorCallback,
              extension?: SymbolResolveExtension): void     // → LibrarySymbolInfo
getBars(symbolInfo: LibrarySymbolInfo, resolution: ResolutionString,
        periodParams: PeriodParams, onResult: HistoryCallback,
        onError: DatafeedErrorCallback): void
subscribeBars(symbolInfo: LibrarySymbolInfo, resolution: ResolutionString,
              onTick: SubscribeBarsCallback, listenerGuid: string,
              onResetCacheNeededCallback: () => void): void
unsubscribeBars(listenerGuid: string): void
getMarks?(symbolInfo, from: number, to: number,
          onDataCallback: GetMarksCallback<Mark>, resolution): void
getTimescaleMarks?(symbolInfo, from: number, to: number,
                   onDataCallback: GetMarksCallback<TimescaleMark>, resolution): void
getServerTime?(callback: ServerTimeCallback): void          // unix seconds, no ms
getVolumeProfileResolutionForPeriod?(currentResolution: ResolutionString,
    from: number, to: number, symbolInfo): ResolutionString

// IDatafeedQuotesApi
getQuotes(symbols: string[], onDataCallback: QuotesCallback,
          onErrorCallback: QuotesErrorCallback): void       // → QuoteData[]
subscribeQuotes(symbols: string[], fastSymbols: string[],
                onRealtimeCallback: QuotesCallback, listenerGUID: string): void
unsubscribeQuotes(listenerGUID: string): void
subscribeDepth?(symbol: string, callback: DOMCallback): string  // returns subscriberUID
unsubscribeDepth?(subscriberUID: string): void
```

### Parameter and callback contracts

| Type | Shape / semantics |
|---|---|
| `PeriodParams` | `{from, to, countBack, firstDataRequest}` — `from`/`to` unix seconds, `to` **non-inclusive**; `countBack` = min bars the chart needs left of `to` and **takes priority over `from`** (sparse sessions: keep fetching older pages until `countBack` bars are returned); `firstDataRequest` marks the initial load (include the forming bar) |
| `HistoryCallback` | `(bars: Bar[], meta?: HistoryMetadata)` — `meta.noData: true` = no data *and none earlier* (stops paging); `meta.nextTime` = time of the closest bar further in the past (gap, keep paging from there). TV now calls `nextTime` **legacy**: preferred behavior is to return the older bars directly in the current response (countBack rule below) rather than bounce the chart through another request |
| `Bar` | `{time /* ms UTC */, open, high, low, close, volume?}` — ascending, unique times |
| `SubscribeBarsCallback` | `(bar: Bar)` — same `time` as last bar = update forming bar in place; greater = append new bar; earlier times are an error |
| `onResetCacheNeededCallback` | Datafeed calls it when history changed server-side; chart drops its cache and re-runs `getBars` |
| `QuoteData` | `{s: 'ok'\|'error', n: symbol, v: DatafeedQuoteValues}` — error form keeps `n` and returns `s:'error'`; `fastSymbols` = guideline ~10s cadence (DOM/order-ticket symbols), plain `symbols` ~60s. Full `v` field table + our `/quote` payload mapping: [streaming.md](streaming.md) |
| `DOMCallback` | `(data: DOMData)` — `{snapshot: boolean, asks: DOMLevel[], bids: DOMLevel[]}`, both sorted by price ascending; `DOMLevel = {price, volume}`; `snapshot: false` = delta update |
| `ServerTimeCallback` | `(time: number /* unix seconds */)` — drives the bar-close countdown |

### Contract rules our datafeed must honor

Data-integrity rules from TV's Datafeed-API / common-issues pages — the checklist
`/bars` + the B6 stream get tested against:

1. **Strictly ascending, unique bar times** — no duplicates, no out-of-order
   bars, per response and across pages.
2. **D/W/M bar time = 00:00:00 UTC of the trading day**, not session open.
3. **Empty ≠ done**: return an empty array when the requested range has no
   bars but older data exists; `no_data: true` **only** when nothing older
   exists — it permanently stops paging for that (symbol, resolution).
4. **countBack beats the range**: "it is more important to pass the required
   number of bars than to match the `[from, to)` time range" — pad with older
   bars until `countBack` is met; if the range holds more, return them all
   (never truncate).
5. **`firstDataRequest` includes the forming bar** — its close = last trade
   price, so history and realtime agree at the seam.
6. **Realtime never rewrites history**: a pushed bar's time must be ≥ the last
   history bar's time (else TV's `putToCacheNewBar: time violation`); same
   time = replace the whole bar (all OHLCV), greater = append.
7. **Per-subscription routing**: an update goes only to the subscriber whose
   (symbol, resolution) matches — cross-feeding another subscriber is the same
   time-violation bug.
8. **History changed server-side ⇒ reset, don't patch**: after a backfill
   rewrites bars, fire the reset event (our `onResetCacheNeededCallback`
   analogue) so the client refetches instead of merging stale cache.
9. **Delayed data is declared, not hidden**: `delay` (0 realtime, −1
   end-of-day, N seconds delayed) + matching `data_status` — never present
   delayed data as streaming.
10. **Real errors, real absences**: a missing capability returns an error
    (like `/quote`'s 404 today) — never a stub value or fabricated bar.

(TV also requires callbacks be invoked asynchronously and given copies of the
data — a JS-embedding concern that doesn't bind our HTTP client, but the
"never mutate what you handed out" spirit applies to `QuantClient` caches.)

## The UDF analogue — endpoint ↔ `quant serve` route

TV ships **UDF** (a fixed REST protocol + adapter class) so integrators don't
hand-write a datafeed. We already live on that model: the `quant serve` REST
surface (`src/server/http.rs`) is our UDF, `QuantClient`
(`ui/src/lib/api.ts`) is the adapter.

| UDF endpoint | Params → response | `quant serve` route | Status |
|---|---|---|---|
| `GET /config` | → `DatafeedConfiguration`: `supported_resolutions[]`, `supports_search`, `supports_group_request`, `supports_marks`, `supports_timescale_marks`, `supports_time`, `exchanges[]`, `symbols_types[]` | None needed — static client config `ui/src/lib/chartConfig.ts`; per-instrument `timeframes` ride on `GET /symbols` | ✅ |
| `GET /symbols?symbol=` | → one `LibrarySymbolInfo` | `GET /symbols` returns the whole catalogue; client resolves locally | 🟡 thin metadata ([symbology.md](symbology.md)) |
| `GET /symbol_info?group=` | bulk "response-as-a-table" (fields as scalars or arrays) | N/A — our `/symbols` is already a bulk catalogue | ✅ analogue |
| `GET /search?query&type&exchange&limit` | → `SearchSymbolResultItem[]` | `GET /search?query&venue` — substring, prefix-ranked, cap 50 (`src/server/symbols.rs`) | ✅ |
| `GET /history?symbol&resolution&from&to&countback` | → `{s: ok\|no_data\|error, t[], o[], h[], l[], c[], v[], nextTime?}` — `countback` beats `from` | `GET /bars?symbol&tf&venue&from&to` → `Bar[]` JSON; no `countback`, no `nextTime`/`no_data` envelope | 🟡 gaps below |
| `GET /marks?symbol&from&to&resolution` | mark table (`id,time,color,text,label,labelFontColor,minSize`) | Planned `GET /marks` ([marks.md](marks.md)) | ⛔ |
| `GET /timescale_marks?...` | array of `{id,time,color,label,tooltip,shape?}` | Same planned route, `kind=timescale` | ⛔ |
| `GET /time` | → unix seconds (plain number) | None — `/health` returns `ok` only | ⛔ |
| `GET /quotes?symbols=a,b` | → `{s, d: QuoteData[]}` | `GET /quote/{symbol}` — exists but 404s (cache unfed) — **B1** | 🔷 |
| *(none — UDF polls)* | UDF has no push channel | `GET /events` SSE — we're ahead of UDF here | ✅ |

## Our state — method by method

| TV method | Our equivalent | Status |
|---|---|---|
| `onReady` | Static `chartConfig.ts` + `timeframes` from `GET /symbols` — no async boot call needed | ✅ |
| `searchSymbols` | `QuantClient.search()` → `GET /search` | ✅ |
| `resolveSymbol` | `GET /symbols` → `SymbolEntry {symbol, venue, timeframes}` — resolves, metadata thin ([symbology.md](symbology.md)) | 🟡 |
| `getBars` | `QuantClient.bars()` → `GET /bars`; **no `countBack`** (client can't demand "N bars before `to`" across gaps) and **no `noData`/`nextTime`** (client can't distinguish end-of-history from a gap) | 🟡 |
| `subscribeBars` / `unsubscribeBars` | 15s `usePolling` re-fetch + `/events` SSE pings — no forming-bar push — **B6** ([streaming.md](streaming.md)) | 🟡 |
| `getQuotes` / `subscribeQuotes` / `unsubscribeQuotes` | `GET /quote/{symbol}` 404s: `AppState.latest_quotes` never populated (`src/server/http.rs:48-55`) — **B1**; meanwhile `useQuotes` derives last/change from daily bars | 🔷 |
| `getServerTime` | None; trivial `GET /time` when the countdown lands (03-chart) | ⛔ |
| `getVolumeProfileResolutionForPeriod` | N/A until a volume-profile indicator exists (04-indicators); default behavior (use chart resolution) is fine | ⛔ |
| `getMarks` / `getTimescaleMarks` | None — plan in [marks.md](marks.md) | ⛔ |
| `subscribeDepth` / `unsubscribeDepth` | Internal `MarketData::Book` streams only (Kraken/Binance/Polymarket/Kalshi `*_ws.rs`); no HTTP/WS book endpoint — **B4** | 🟡 |

## Plan

1. **B1 — quotes** ([streaming.md](streaming.md)): background task feeds
   `latest_quotes`; `/quote/{symbol}` answers; typed quote events on `/events`.
   Closes the `IDatafeedQuotesApi` rows.
2. **`/bars` paging contract**: add `countback` (priority over `from`, UDF
   semantics) and a `{bars, no_data, next_time}` envelope so deep history
   scroll works across catalogue gaps — small, unblocks correct infinite
   scroll before any streaming work.
3. **Symbol-info enrichment** ([symbology.md](symbology.md)): flips
   `resolveSymbol` to ✅.
4. **B6 — true `subscribeBars`**: SSE bar events, same update-vs-append rule
   as `SubscribeBarsCallback`; 15s poll becomes backstop. Include an
   `onResetCacheNeededCallback` analogue: a `reset` event after backfill jobs
   rewrite history.
5. **B4 — depth**: `GET /book/{symbol}` snapshot + delta stream mirroring
   `DOMData.snapshot` semantics.
6. **Marks + `/time`**: [marks.md](marks.md) route pair; `GET /time` rides
   along with the countdown feature.

**Done when:** every row above is ✅ or carries an explicit deferred milestone;
`/bars` speaks the countback/no_data paging contract and every contract rule
above holds under test (paging across gaps, seam bar, backfill reset); no
method is emulated
with fake data — a missing capability returns a real error (like `/quote`'s
404 today), never a stub value.
