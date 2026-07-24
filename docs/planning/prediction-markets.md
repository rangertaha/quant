# Prediction-market venues: Kalshi & Polymarket

> **Status: ● adapters built.** Both venues are wired end-to-end.
> **Kalshi**: L1/L2 book via the signed websocket (`kalshi_ws`). **Polymarket**:
> a keyless CLOB candle adapter (`polymarket.rs`, `prices-history` → bars), a
> keyless L2 book websocket (`polymarket_ws.rs`), and a **disarmed** L2-auth
> egress broker (`egress/broker/polymarket.rs`) — credentials read by name, order
> placement signs (EIP-712, vector-verified) but never sends — gated on operator sandbox validation; no live trade. `for_venue` returns a
> real adapter for every venue now. This document remains the design reference.
> Composes with [multi-asset.md](multi-asset.md) and
> [market-data-levels.md](market-data-levels.md).

## The venues

| Venue | `Venue` variant | Notes |
|---|---|---|
| Kalshi | `Kalshi` | US-regulated event-contract exchange; REST + WS; USD settlement |
| Polymarket US | `PolymarketUs` | US entity — **distinct** venue: separate registration/endpoints/settlement |
| Polymarket International | `PolymarketIntl` | non-US entity; on-chain (Polygon) CLOB, USDC-settled |

Polymarket US and International are modelled as **separate venues** (not one with
a flag): they differ in regulatory entity, and in general in endpoints and
settlement, exactly the kind of divergence a `Venue` is meant to absorb.

## Why they don't fit the crypto-spot assumptions

- **Symbology.** Not `BASE-QUOTE`. Kalshi identifies a market by series/event
  ticker; Polymarket by condition id / ERC-1155 token id per outcome. The
  engine's `Symbol` (which *requires* a `-`) does not fit — these need a
  symbology translation layer, likely an [`Instrument`](multi-asset.md) carrying
  the event/outcome, not a bare pair.
- **Pricing is bounded.** A contract trades in **[0, 1]** (a probability); it
  settles to 0 or 1 (binary) or a value in range (scalar). Valuation is the
  **payout**, not `qty × price` — this is exactly why `AssetClass::PredictionMarket`
  gets its own class-aware handling (see multi-asset.md).
- **Market data is order-book / CLOB**, not OHLC candles. Both venues expose an
  order book (→ the [L1/L2/L3 model](market-data-levels.md)); some also expose
  price history that could back a candle view.

## Open design fork (decide before the first adapter)

The existing `DataSource` port is **candle-centric** (`candles() -> Vec<Bar>` +
`supported_timeframes`). Two ways to bring prediction markets in:

1. **Reuse `DataSource`/candles** — map each market's price history to `Bar`s.
   Fastest to a chart; loses the book and the 0..1 semantics.
2. **Book-first via the market-data model** — stream L2 book + trades through
   `core::marketdata`, treat candles as a derived/optional view. Truer to the
   instrument; more to build.

Recommendation: **book-first for at least one venue**, because the whole reason
to add prediction markets is the event/outcome book, not another candle source.

## Phased build order

1. **Vocabulary (built)** — `Venue` variants + parsing + `is_prediction_market`;
   `AssetClass::PredictionMarket`. Additive, behavior-preserving. (`for_venue`
   now returns a real adapter for every venue.)
2. **Kalshi book engine (built) — book-first.** `Kalshi` `DataSource`
   (`data_source/kalshi.rs`) advertises L1/L2 and refuses candles.
   `KalshiBook` (`data_source/kalshi_ws.rs`) folds an `orderbook_snapshot` +
   `orderbook_delta`s and **normalizes** Kalshi's cents `yes`/`no` book into a
   venue-neutral YES book in probability space — `yes` → bids, `no` → asks at
   `1 − price` — emitting `BookSnapshot`/`Quote`. Fully unit-tested.
   **Live feed (built):** `kalshi_ws::stream_book` connects with signed auth
   (`kalshi_auth`, RSA-PSS/SHA-256 over `ts+method+path`; creds from
   `KALSHI_API_KEY_ID` / `KALSHI_PRIVATE_KEY`), subscribes `orderbook_delta`, and
   emits `MarketData::Book`; `data_source::stream_book(venue,…)` dispatches it.
   The socket loop is not integration-tested (no live creds here); the signing is
   verified by a sign→verify round-trip. **Pending:** candle history.
3. **Polymarket US + International (built) — keyless CLOB.** `Polymarket`
   `DataSource` (`data_source/polymarket.rs`) serves candles from the public
   `prices-history` (probability series → degenerate single-price bars,
   `PM-<token_id>` symbols); `polymarket_ws.rs` streams the L2 book (probabilities
   used directly, no cents). Both keyless. One adapter serves both entities.
4. **Execution (partial) — disarmed.** `egress/broker/polymarket.rs`: a
   Coinbase-style disarmed broker with CLOB L2 HMAC auth (`test_credentials` does
   an authenticated read), credentials read by name (env / secrets store, never
   hardcoded). `submit` is gated: dry-run when disarmed; when armed it now
   EIP-712-SIGNS the order (vector-verified, `eip712.rs`) and returns
   `LIVE.SANDBOX_VALIDATION_REQUIRED` — signed, deliberately not sent (shares infra with
   the [DEX backlog]), a deliberate follow-up; no live trade is ever placed.

## Non-goals (for now)

On-chain settlement plumbing, wallet key management, and event-resolution
handling are out of scope until the read-only data path for one venue works.

[DEX backlog]: ../../ (task: decentralized crypto exchanges)
