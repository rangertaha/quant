# Market data: L1 / L2 / L3

> **Status: ◐ phase 1 built.** The core shapes exist (`core::marketdata`) and
> **Coinbase L1 quotes stream live** (`coinbase_ws::stream_quotes`). Depth (L2)
> and order-by-order (L3) are modelled but not yet fed by any venue, not stored,
> and not served. This document is the plan. Composes with
> [multi-asset.md](multi-asset.md) and [data-platform.md](data-platform.md).

## The problem

The system is **trade-tick + OHLC-bar only**. `event::Tick` is one trade print;
`types::Bar` is aggregated OHLCV. There is no notion of a **quote** (best
bid/ask), a **book** (depth), or **order-by-order** flow. Yet:

- The desktop UI shows a *pseudo-quote* derived from the last two daily bars
  (`ui/lib/useQuotes.ts`) — not a real bid/ask.
- Server-side alert firing is blocked on a **quote stream that does not exist**
  (`server/http.rs`, `list_alerts`): crossings are evaluated client-side until
  one does.
- Execution quality, spread capture, and any book-aware strategy (market making,
  arbitrage — [arbitrage-support]) need depth the bar model cannot express.

## The three levels

| Level | Shape | What it is |
|---|---|---|
| **L1** | [`Quote`] | best bid/ask + their sizes (top of book) |
| **L2** | [`BookSnapshot`] of [`Level`]s, + [`BookDelta`] | aggregated size per price level, per side |
| **L3** | [`BookDelta`] (`Add`/`Change`/`Remove`) | individual resting orders, keyed by venue order id |

L1 is the smallest and unblocks the most (alerts, a real UI quote). L3 is the
highest-volume and most storage-intensive; L2 is usually derived from an L3
stream or delivered as snapshot + deltas.

## The model (built)

`core::marketdata`, all additive and descriptive — nothing dispatches on it yet:

- `Quote { ts, symbol, bid, bid_size, ask, ask_size }` with `mid()`, `spread()`,
  `is_crossed()`.
- `Level { price, size }`; `BookSnapshot { ts, symbol, bids, asks }` with
  `best_bid()`/`best_ask()`/`to_quote()`.
- `BookDelta { ts, symbol, action }` where `BookAction` is `Add|Change|Remove`;
  `BookSide { Bid, Ask }`.
- `MarketDataLevel { L1, L2, L3 }` — the capability a venue advertises.
- `MarketData { Trade | Quote | Book | Delta }` — the **unified item** a single
  stream or store can carry (with `From` impls and `ts()`/`symbol()`).

**Key decision — separate from the decision `Event` stream.** L1/L2/L3 are a
*real-time feed* for display, alerting, and (later) execution. They are **not**
added to the ordered `Event` enum (`Bar`/`Order`/`Signal`) that drives strategy
decisions and backtests, so the deterministic engine is untouched. A strategy
that wants quotes consumes the market-data feed explicitly.

## Ingestion

- **Capability:** `DataSource::supported_levels() -> &[MarketDataLevel]` (default
  none). A venue claims only what it actually streams — Coinbase advertises `L1`.
- **Live path:** `data_source::stream_quotes(venue, symbol, tx)` mirrors the
  existing `stream_trades` (both `mpsc`, for the same determinism reason).
  Coinbase subscribes the `ticker` channel → `Quote`.
- WS adapters that exist today (`coinbase_ws`, `binance_ws`, `massive_ws`)
  subscribe to trades only; L2/L3 mean new subscribe frames + parsers
  (Coinbase `level2`, Binance `@depth`, Polygon `XQ`/`XL2`).

## Phased build order

1. **Model + Coinbase L1 (built)** — `core::marketdata`, the capability, and a
   live Coinbase `ticker` → `Quote` stream, unit-tested (parse only; the socket
   is not integration-tested here).
2. **L1 consumers (built)** — the server holds a latest-quote cache
   (`AppState.latest_quotes`), **`serve` populates it** from a resilient Coinbase
   quote feed (`stream_quotes_resilient`), and **`GET /quote/{symbol}`** serves
   bid/ask/mid/spread (404 until the first quote arrives). **Still pending:**
   server-side alert crossing evaluation over the cache (unblocks `list_alerts`
   firing), and the UI reading a real bid/ask instead of the daily-bar
   pseudo-quote.
3. **L2 depth** — one venue's `level2` snapshot+delta → `BookSnapshot`/`BookDelta`,
   a `GET /orderbook` route, and a book widget.
4. **L3 + storage** — order-by-order for a venue that offers it; per-shape
   persistence (quotes/book are high-volume — a separate store from the bar
   catalogue, per [data-platform.md](data-platform.md)), not the transient path
   ticks take today.

## Non-goals (for now)

A full in-memory book builder (folding L3 deltas into a maintained order book),
cross-venue book consolidation, and historical depth replay are out of scope
until the live shapes and one venue per level exist.

[`Quote`]: ../../src/core/marketdata.rs
[`Level`]: ../../src/core/marketdata.rs
[`BookSnapshot`]: ../../src/core/marketdata.rs
[`BookDelta`]: ../../src/core/marketdata.rs
[arbitrage-support]: arbitrage
