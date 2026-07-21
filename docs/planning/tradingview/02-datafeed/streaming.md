# Streaming — the realtime plan

> Mirrors TV docs: **Connecting Data → Streaming** (`subscribeBars`, quotes, depth).

![Streaming pipeline](streaming.svg)

## TV feature surface

| TV concept | What it does |
|---|---|
| `subscribeBars` | Push live updates for the forming bar into the chart |
| Quote streaming (`subscribeQuotes`) | L1 last/bid/ask driving watchlist, details, order ticket |
| `subscribeDepth` | L2 book stream driving the DOM ladder |

### Quote payload — `DatafeedQuoteValues` → our `/quote` design

TV's per-symbol quote value object, field by field, with the widgets that
consume each and where our B1 payload sources it. Our raw `Quote`
(`src/core/marketdata.rs`) is `{ts, symbol, bid, bid_size, ask, ask_size}` —
the rest is derived or joined at serve time, never invented.

| TV field | TV consumers | Our source (B1 `/quote` + SSE `quote` event) |
|---|---|---|
| `lp` (last price) | **Required** by order ticket, DOM, buy/sell buttons, details, watchlist | Venue ticker last-trade price (`coinbase_ws` ticker carries it); until a venue supplies it, `Quote::mid()` is **not** a substitute — omit and let the widget show blank |
| `bid` / `ask` | Order ticket, buy/sell buttons, DOM | `Quote.bid` / `Quote.ask` directly |
| `spread` | Order ticket | `Quote::spread()` (`ask − bid`) |
| `ch` / `chp` | Legend, watchlist, details (change vs. prev close) | Derived: `lp − prev_close` / percent, from the daily bar join below |
| `open_price` / `high_price` / `low_price` | Details widget | Today's daily bar from the catalogue (`/bars tf=1d` last row) |
| `prev_close_price` | Legend/watchlist change base | Prior daily bar close |
| `volume` | Details widget | Today's daily bar volume |
| `short_name` | Watchlist, details, news titles | Catalogue `symbol` |
| `exchange` | Details widget | Catalogue `venue` display name |
| `description` | Details, watchlist tooltip | Catalogue `description` (symbology enrichment) |
| `original_name` | Internal symbol aliasing | — N/A, our keys are canonical |
| `rtc` / `rtc_time` / `rch` / `rchp` | Pre/post-market price line + details | — N/A until session-bearing venues exist (24/7 crypto has no extended session) |
| *(custom `[valueName: string]`)* | Custom account-manager columns | ⏸ open map if a panel ever needs venue-specific extras |

Wrapper on the wire stays TV-shaped where it costs nothing:
`GET /quote/{symbol}` → the value object above; the SSE event is
`{"quote": {"symbol": ..., ...values}}`. Bad symbol → real 404 (TV's
`s:'error'` analogue), never a zeroed payload.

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
   - TV's `subscribeDepth` contract, which the `/book` payload mirrors:
     `DOMData = {snapshot: boolean, asks: DOMLevel[], bids: DOMLevel[]}`,
     `DOMLevel = {price, volume}`; **both sides sorted by price ascending**;
     `snapshot: true` = full book, `snapshot: false` = only the changed
     levels (delta). `subscribeDepth` returns a `subscriberUID` string that
     `unsubscribeDepth` takes back.
   - Expose the internal `MarketData::Book` snapshots: `GET /book/{symbol}`
     (JSON snapshot) + a stream (SSE topic or WS) for deltas. Note the
     transform: our `BookSnapshot.bids` are best-first (descending price,
     venue order, `src/core/marketdata.rs`) — the endpoint re-sorts both
     sides ascending to match the DOM contract.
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
