# 02 · Datafeed — connecting data

> Mirrors TV docs: **Connecting Data** (Datafeed API, UDF, symbology, streaming).

The entire TradingView library is built on one seam: a **datafeed object** the
chart calls for everything it shows — `onReady`, `resolveSymbol`, `getBars`,
`subscribeBars`, quotes, depth, marks. We keep the seam but not the interface:
our datafeed is **`QuantClient`** (`ui/src/lib/api.ts`) speaking HTTP + SSE to
**`quant serve`** (`src/server/http.rs`). TV's ready-made **UDF adapter** (a
REST protocol + adapter class) has a direct analogue: the `quant serve` REST
surface *is* our UDF, and `QuantClient` is the adapter.

![Datafeed overview](datafeed-overview.svg)

## TV feature surface

| TV concept | What it does |
|---|---|
| Datafeed API (JS interface) | ~13 methods the chart calls: config, symbol resolve/search, history, realtime subscriptions |
| UDF adapter | Ready-made REST protocol (`/config`, `/symbols`, `/history`, …) + a datafeed class wrapping it |
| Symbology (`LibrarySymbolInfo`) | Per-symbol metadata contract: description, session, pricescale, resolutions ([symbology.md](symbology.md)) |
| Streaming | `subscribeBars` / `subscribeQuotes` / `subscribeDepth` push updates into the chart ([streaming.md](streaming.md)) |
| Marks | Event badges on bars / the time axis (`getMarks`, `getTimescaleMarks`, [marks.md](marks.md)) |

## Our state

| Piece | Status | Where |
|---|---|---|
| History + catalogue + search | ✅ | `GET /bars`, `GET /symbols`, `GET /search` via `QuantClient` (`src/server/symbols.rs`) |
| Symbol metadata | 🟡 | `SymbolEntry {symbol, venue, timeframes}` only — no description/pricescale/currency |
| L1 quotes | 🔷 | `GET /quote/{symbol}` exists but 404s: `AppState.latest_quotes` never populated (`src/server/http.rs:48-55`) — milestone **B1** |
| Live bars | 🟡 | 15s `usePolling` re-fetch + `/events` SSE pings; no true `subscribeBars` — milestone **B6** |
| L2 depth | 🟡 | internal `MarketData::Book` streams (Kraken/Binance/Polymarket/Kalshi), no HTTP endpoint — milestone **B4** |
| Marks | ⛔ | no event-marker source yet — contract + plan in [marks.md](marks.md) |

## Contents

- [datafeed-api.md](datafeed-api.md) — exact method signatures + callback contracts; the 10 data-integrity rules our datafeed must honor; UDF endpoint ↔ `quant serve` route table
- [symbology.md](symbology.md) — full `LibrarySymbolInfo` field map vs. our catalogue; resolution grammar + session-string spec
- [streaming.md](streaming.md) — the realtime plan: B1 quotes, B6 bar stream, B4 book → DOM
- [marks.md](marks.md) — `Mark`/`TimescaleMark` shapes; events store + `GET /marks` + `marksRegistry` plan

## Plan

1. **B1 quote pipeline** — populate `latest_quotes` from
   `coinbase_ws::stream_quotes`, serve `/quote/{symbol}`, push over SSE
   ([streaming.md](streaming.md)). Deepest unblock: watchlist, alerts, DOM.
2. **Catalogue enrichment** — grow `SymbolEntry` toward `LibrarySymbolInfo`
   ([symbology.md](symbology.md)); sessions and tick/second/range resolutions
   deferred.
3. **B6 true `subscribeBars`** — live bar ticks over SSE replacing the 15s poll.
4. **B4 book endpoint** — expose `MarketData::Book` as `/book/{symbol}` for a
   DOM panel.
5. **Marks** ([marks.md](marks.md)) — an events source (crypto halts/listings
   now; splits/dividends/earnings ⛔️ext on equity data) surfaced as
   bar/timescale markers via a `marksRegistry` over `GET /marks`.
6. **`/bars` paging contract** — `countback` + `no_data`/`next_time` envelope
   (UDF `/history` semantics) so deep scroll works across gaps
   ([datafeed-api.md](datafeed-api.md)).

**Done when:** every TV datafeed method in [datafeed-api.md](datafeed-api.md)
has a live `quant serve` equivalent or an explicit deferred entry, all consumed
through `QuantClient` with real data only — no polling where a stream exists.
