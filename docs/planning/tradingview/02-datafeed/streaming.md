# Streaming — the realtime plan

> Mirrors TV docs: **Connecting Data → Streaming** (`subscribeBars`, quotes, depth).

![Streaming pipeline](streaming.svg)

## TV feature surface

| TV concept | What it does |
|---|---|
| `subscribeBars` | Push live updates for the forming bar into the chart |
| Quote streaming (`subscribeQuotes`) | L1 last/bid/ask driving watchlist, details, order ticket |
| `subscribeDepth` | L2 book stream driving the DOM ladder |

## Our state

| Piece | Status | Where |
|---|---|---|
| SSE event bus | ✅ | `GET /events` — `AppState.events` broadcast; run-update pings today (`src/server/http.rs`) |
| Client stream hook | ✅ | `useEventStream` (`ui/src/lib/useEventStream.ts`) — native `EventSource`, auto-reconnect, polling as fallback |
| Live bars | 🟡 | `usePolling` re-fetches `/bars` every 15s (`ui/src/lib/usePolling.ts`); no forming-bar ticks |
| L1 quotes | 🔷 | `useQuotes` fakes nothing but settles for daily-bar close/change; `latest_quotes` cache exists, unfed; `coinbase_ws::stream_quotes` exists, unwired (`src/plugins/ingress/data_source/coinbase_ws.rs`) |
| L2 book | 🟡 | `MarketData::Book` streams internal-only (Kraken/Binance/Polymarket/Kalshi `*_ws.rs`) |

## Plan

1. **B1 — quote pipeline** *(first: deepest unblock — watchlist, alerts B2, DOM)*
   - `quant serve` spawns a background task per subscribed symbol running
     `coinbase_ws::stream_quotes` (keyless venues next), writing each `Quote`
     into `AppState.latest_quotes` — exactly the next step `http.rs:48-55`
     documents.
   - `GET /quote/{symbol}` starts answering from the cache (404 only for
     truly-unknown symbols).
   - Each update also publishes a typed SSE event on `/events`
     (e.g. `{"quote": {"symbol": "BTC-USD", ...}}`) alongside today's run pings.
   - UI: `useQuotes` switches from per-symbol daily-bar fetches to one
     `/events` subscription with `GET /quote/{symbol}` as the seed/fallback;
     `Watchlist` + `DetailsPanel` go live without polling `/bars`.
2. **B6 — true `subscribeBars`** *(after B1 proves the stream)*
   - Server aggregates the quote/trade stream into the forming bar per
     (symbol, tf) and emits `{"bar": {...}}` SSE events on close **and** tick.
   - Chart update path becomes: SSE bar event → update last candle in place;
     the 15s `usePolling` drops to a slow reconcile/backstop, matching TV's
     `subscribeBars` semantics.
3. **B4 — book stream → DOM** *(independent)*
   - Expose the internal `MarketData::Book` snapshots: `GET /book/{symbol}`
     (JSON snapshot) + a stream (SSE topic or WS) for deltas.
   - New `DOMPanel` as a `panelRegistry` entry rendering the ladder — live
     depth from a keyless venue (Kraken/Binance) end to end.
4. **Shared plumbing** — one typed event envelope on `/events`
   (`run | quote | bar | book | alert`), so `useEventStream` grows a
   topic-filter instead of each feature opening its own socket; the Tauri
   webview keeps using native `EventSource` (the Tauri HTTP plugin buffers
   whole responses and cannot stream).

**Done when:** the watchlist updates with no `/bars` polling (B1), the forming
candle ticks live and the 15s poll is a backstop only (B6), and a DOM panel
shows live Kraken/Binance depth (B4) — all real venue data over one `/events`
envelope, verified against the venue's own UI.
