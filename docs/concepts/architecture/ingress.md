# Ingress — the components

> **Status: mixed.** The `DataSource` port, the four crypto adapters, the
> Coinbase L1 quote feed, and the Kalshi book engine are built; the Kalshi live
> socket is wired but not integration-tested, and `SignalSource` is partly built.
> The [top-level architecture](../../diagrams/00-architecture.svg) shows where
> this block sits; this page zooms into its components.

Ingress is the left edge of the system — everything the outside sends in becomes
a typed value here, normalized before it reaches a store or the engine. Two
ports carry it: **`DataSource`** (prices) and **`SignalSource`** (features).

![Ingress block](../../diagrams/08-ingress.svg)

## The `DataSource` port

`source.rs` defines the contract every venue fills; `for_venue(venue)` is the one
place a `Venue` becomes a concrete adapter, returning `Result<Box<dyn DataSource>>`
so a named-but-unbuilt venue is a clear error, not a fake adapter. Callers hold
only the trait.

![DataSource port](../../diagrams/13-datasource-port.svg)

The port carries three access modes: **backfill** (`candles` — paginated REST →
`Bar`s), **live trades/quotes** (`stream_trades` / `stream_quotes` over an
`mpsc`), and **live book** (`stream_book` → `MarketData`). A venue advertises
which market-data levels it serves via `supported_levels()`.

### Venue adapters

Each adapter translates one venue's symbology, timeframe menu, and error
signalling into the port. They are deliberately uniform — that uniformity *is*
the port — so they are compared here rather than drawn one by one:

| Adapter | Class | Backfill (candles) | Live | Levels | Auth |
|---|---|---|---|---|---|
| `coinbase.rs` / `coinbase_ws.rs` | crypto | ✅ REST, 6h candle | trades + **L1 quotes** (`ticker`) | L1 | none (public) |
| `binance.rs` / `binance_ws.rs` | crypto | ✅ klines | trades (`@trade`) + **L2 book** (`@depth20`) | L2 | none (public) |
| `kraken.rs` / `kraken_ws.rs` | crypto | ✅ OHLC | **L2 book** (v2 `book`) | L1·L2 | none (public) |
| `massive.rs` / `massive_ws.rs` | crypto | ✅ aggregates (Polygon) | trades (`XT`) | — | `MASSIVE_API_KEY` |
| `kalshi.rs` / `kalshi_ws.rs` | prediction | ✗ book-first | **L2 book** (`orderbook_delta`) | L1·L2 | RSA-PSS signed |
| `polymarket.rs` / `polymarket_ws.rs` | prediction | ✅ `prices-history` | **L2 book** (CLOB `market`) | L1·L2 | none (public) |

- **`coinbase`** — the reference adapter and the only live broker today; offers
  the full timeframe menu including the 6-hour candle Kraken lacks.
- **`kraken`** — OHLC backfill + a keyless L2 book (`kraken_ws`, v2 `book`); it
  disagrees with Coinbase in three ways the port must absorb (symbology `XBTUSD`,
  no 6h candle, errors as HTTP-200 bodies).
- **`binance`** — klines backfill + public trade + keyless L2 depth sockets.
- **`massive`** — Polygon-backed; REST candles (`--venue massive`, keyed by
  `MASSIVE_API_KEY`) + a live trade WS. A flat-file bulk parser exists and is
  tested but is not yet wired to a CLI ingest path.
- **`kalshi`** — a prediction-market adapter; **book-first** (no candles), see
  below.
- **`polymarket`** — a prediction-market adapter, all keyless: CLOB
  `prices-history` candles (probability series → single-price bars) + an L2 book
  websocket (probabilities used directly as price). Its egress broker is disarmed
  (L2-auth reads only; order placement unbuilt).

## Live websocket feeds

`stream_trades` / `stream_quotes` / `stream_book` dispatch by venue to a per-venue
socket module. Each connects, (authenticates), subscribes, parses, and forwards
over an **`mpsc`** — chosen over `broadcast` because drop-on-lag is
scheduler-dependent, and nondeterminism upstream of a deterministic core is a
bug. Malformed frames are dropped at the boundary, never forwarded.

![Live feeds](../../diagrams/15-ws-feeds.svg)

`aggregate` (in `data/`) folds trade `Tick`s into closed `Bar`s — the single
tick→bar path shared by backtest, paper, and live, so bar construction is
exercised by tests rather than running only where no test reaches.

## The Kalshi book

Kalshi quotes a binary contract as two cent-priced sides (`yes` / `no`).
`KalshiBook` (`kalshi_ws.rs`) folds an `orderbook_snapshot` + `orderbook_delta`s
and **normalizes** them into one venue-neutral YES book in probability space — a
`yes` order at `c`¢ is a bid at `c/100`; a `no` order at `c`¢ is an ask at
`(100−c)/100` — emitting a standard `BookSnapshot` / `Quote`.

![Kalshi book normalization](../../diagrams/14-kalshi-book.svg)

`kalshi_auth.rs` signs `timestamp + method + path` with **RSA-PSS/SHA-256** and
sends the `KALSHI-ACCESS-*` headers on the socket upgrade; credentials come from
`KALSHI_API_KEY_ID` / `KALSHI_PRIVATE_KEY`. Only the key id and a per-request
signature ever leave the process. See
[prediction-markets.md](../../planning/prediction-markets.md).

## The `SignalSource` port

The features side: `SignalSource` adapters (`funding_rate`, `http`, `ws`,
`channel`) bring non-price series in. Each value is validated at the boundary —
**no look-ahead** (a value cannot claim to be knowable before its event) and a
**staleness budget** — then written to the `SignalStore` (Parquet, per-name
history), so a bot is backtestable against the same signals it trades on live.

## Component index

| File | What it is |
|---|---|
| `data_source/source.rs` | the `DataSource` trait + `for_venue` factory |
| `data_source/coinbase.rs` · `coinbase_ws.rs` | Coinbase backfill + trade/quote sockets |
| `data_source/binance.rs` · `binance_ws.rs` | Binance klines + trade socket |
| `data_source/kraken.rs` | Kraken OHLC backfill (no live feed) |
| `data_source/massive.rs` · `massive_ws.rs` | Polygon/Massive aggregates + trade socket |
| `data_source/kalshi.rs` · `kalshi_ws.rs` · `kalshi_auth.rs` | Kalshi book-first adapter + signed auth |
| `signal_source/*` | `SignalSource` adapters (funding_rate · http · ws · channel) |
