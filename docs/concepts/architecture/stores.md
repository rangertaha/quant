# Stores — the components

> **Status: mixed.** The Market Data store (Parquet catalogue, DataFusion query,
> object-store backend, signal history, aggregation, indicators, reconciliation)
> and the Orders store (the `EventStore` port, SQLite default, Postgres behind a
> feature, projections) are built. The Analysis store is **planned** — designed
> in [data-platform.md](../../planning/data-platform.md), not yet built. The
> [top-level architecture](../../diagrams/00-architecture.svg) shows where this
> block sits; this page zooms into its components.

Persistence is split by **concern, one store per concern**, not by one database
holding everything. Each store owns a single question and the shape best suited
to it: **Market Data** keeps immutable time series as columnar Parquet;
**Analysis** (planned) keeps entities, relations and text as a multi-model
knowledge store; **Orders** keeps the append-only decision log in a transactional
database. Splitting by concern is what lets each pick its own engine — see
[data-platform.md](../../planning/data-platform.md) for the per-shape routing —
rather than forcing one store to be adequate at all three.

![Per-shape store routing](../../diagrams/07-data-platform.svg)

The three concern-stores, and the reference material for each, are:

| Store | Shape | Backend | Concern |
|---|---|---|---|
| **Market Data** (`src/data/`) | columnar time series | Parquet over `object_store` | bars, signals, indicators |
| **Analysis** (planned) | entities · relations · text | SurrealDB | knowledge, news, RAG |
| **Orders** (`src/store/`) | append-only log | SQLite (default) / Postgres | the event-sourced decision log |

See also [storage.md](../../concepts/data/storage.md) for the on-disk layout,
[config.md](../../operate/config.md) for the `[storage]` and `[state]` blocks
that select backends, and [recovery.md](recovery.md) for how the Orders store
underwrites crash recovery.

## 1. The Market Data store

Everything the market publishes, stored so research SQL and the live loop read
the *same* bytes. The default is the local filesystem — a zero-config run needs
no services — with the layout `<venue>/<symbol>/<tf>/<year>.parquet` preserved as
object-store keys, so the same catalogue works on S3 or GCS unchanged.

![Market data store](../../diagrams/10-market-data-db.svg)

### The catalogue (`catalog.rs`)

`Catalog` is the Parquet bar catalogue, partitioned by year so a backfill
rewrites one file rather than the whole history and a range query touches only
the years it needs. `Catalog::new(root)` is the local default; `with_storage`
adopts whatever [`Storage`](#the-object-store-backend-storers) selects.

- **`write(&[Bar])`** merges with what is already stored and is **idempotent**:
  re-running a backfill over a present range is a no-op, and overlapping ranges
  merge rather than duplicating. The fresh bars are sorted *ahead* of the stored
  ones before a stable dedup on `ts_open`, so a re-fetch **replaces** a bar
  captured mid-formation rather than being silently ignored.
- **`read` / `read_range`** return bars oldest-first, optionally clipped to a
  `TimeRange`.
- **`missing_ranges(want)`** is what makes backfill incremental — it returns only
  the sub-ranges of `want` not already stored, so re-running costs one cheap read
  rather than a re-download.
- **`verify`** returns a `VerifyReport` of gaps, duplicates and malformed rows
  (`DATA.GAP_DETECTED`); **`series`** enumerates every `(venue, symbol, timeframe)`
  present by recovering the segments from each key.

Parquet is written SNAPPY-compressed through the object store, which creates any
missing parents on put.

### The query layer (`query.rs`)

`Query` is DataFusion over the catalogue — a query *engine*, not a store. It
reads the same Parquet the catalogue writes, which is why storage and query are
separate concerns: one SQL surface over data other tools can also read, with no
database server involved. `Query::open(catalog, venue, symbol, tf)` registers one
series as the SQL table **`bars`** (through the catalogue's object store, so it
works for any backend); `sql` / `show` run queries. On open it registers every
indicator as a window function (see [udwf](#indicators-indicatorsrs--udwfrs)) so
research SQL and the trading loop are the same arithmetic by construction.

### The object-store backend (`store.rs`)

`Storage` is a single `object_store` backend built from `[storage]` config and
shared by **both** the DataFusion/catalogue layer **and** any plugin needing to
put or get arbitrary bytes — one backend, one credential path, namespaced by key
prefix. The default is the local filesystem; **S3** lives behind the `aws`
feature and **GCS** behind `gcp`, selected at runtime by config. Selecting a
cloud backend in a binary built without its feature fails with a clear message
naming the feature, not a panic at first write. `ObjectStoreExt` gives the
`put`/`get` convenience the plugins use.

### The signal store (`signals.rs`)

`SignalStore` is the Parquet **signal-history** store, separate from bars and
living under `<root>/signals/<name>/<year>.parquet`. It shares the catalogue's
year-partitioning but is built around a stricter invariant: **no look-ahead**.

- Timestamps are stored in **milliseconds** (bars use seconds) and the dedup key
  is the **pair** `(ts_event, ts_available)`, not `ts_event` alone. A source may
  revise a figure — published at 08:05, corrected at 09:00, both describing
  08:00 — and **both observations survive**, because a reader standing at 08:30
  must see the original and one at 09:30 must see the correction.
- **`as_of` / `latest_as_of`** are the point-in-time reads: for each event time,
  the newest revision whose `ts_available <= as_of`; anything published later is
  invisible, as it was at the time. This is the only read a backtest may use.
- **`available_in`** orders by publication for replay; **`has_history_at`** is
  what `quant validate` calls to reject a bot whose signal has no history at its
  window start. History **accrues only forward** — an unrecorded 2023 signal has
  no 2023 history and never will.

### Aggregation (`aggregate.rs`)

`aggregate(ticks, tf, venue, now)` folds trade `Tick`s into **closed** `Bar`s. It
is a **pure function** — no clock, no I/O, no `&mut self` — so the single
tick→bar path is identical in backtest, paper and live, and directly testable.
`now` bounds completeness: the in-progress bucket is **withheld**, because
emitting it would hand a strategy prices from its own future. A quiet bucket
produces no bar at all — a gap `verify` reports, not a fabricated zero-volume bar.

### Indicators (`indicators.rs` + `udwf.rs`)

Indicators are written **once** as streaming structs implementing the `Indicator`
trait (`Sma`, `Ema`, `Rsi`, `Macd`, `Bbands`, plus `Atr` / `Stochastic` / `Vwap`
that need full OHLCV). `udwf.rs` wraps any `Indicator` as a DataFusion window
function via `IncrementalUdwf`, and `registry()` is the **single registration
point**: adding one entry gives you both the incremental struct and the SQL
function, so a second, divergent implementation has nowhere to live. The parity
gate asserts bit-equality between the two paths (`DATA.PARITY_DIVERGENCE`).

### Reconciliation (`reconcile.rs`)

`reconcile(local, official, tolerance_bps)` pairs a locally-aggregated series
against the venue's official candles by bucket and reports every OHLC field that
diverges past tolerance (`BarField`), plus any bucket present on one side only
(`MissingLocal` / `MissingOfficial`). It is **pure and offline** — two bar slices
in, discrepancies out — so it is the same check after a paper session or over the
catalogue. Volume is deliberately not compared; OHLC is what a strategy reads and
what must agree (`DATA.BAR_MISMATCH`).

## 2. The Analysis store (planned)

> **Status: planned — not built.** Designed in
> [data-platform.md](../../planning/data-platform.md); there is no code for it
> yet.

The third concern is knowledge that is not a time series: **entities** (venues,
symbols, issuers), the **relations** between them, ingested **news**, and the
document corpus behind **RAG**. That shape — a graph of typed records with
full-text and vector search — fits neither columnar Parquet nor a transactional
log, so it is planned as a complementary **SurrealDB** multi-model store, additive
alongside the Parquet catalogue and the event log rather than replacing either.

![Analysis store (planned)](../../diagrams/11-analysis-db.svg)

Nothing in the running system depends on it today; it is documented here so the
three-store split is complete and the boundary is clear when it is built.

## 3. The Orders store

The append-only **event log**, and state folded from it. State is a *projection*
of this log — there is no trusted in-memory bookkeeping to lose — which is what
makes crash recovery a re-fold rather than a reconstruction. See
[recovery.md](recovery.md).

![Orders / event store](../../diagrams/12-orders-db.svg)

### The port (`event_store.rs`)

`EventStore` is the append-only log as an **async port**, backend-agnostic. Its
vocabulary is a `LoggedEvent` (a `seq` assigned by the store, `ts`, `bot`, `kind`,
`payload`) carrying a `Record` — `OrderSubmitted`, `OrderFilled`, `OrderRejected`,
`PositionAdjusted`, `CommandApplied`. The interface:

| Method | Purpose |
|---|---|
| `append(ts, bot, record)` | append and commit; returns the assigned `seq`. Must complete **before** the broker is called, or a crash leaves a live order with no record. |
| `read_from(after)` / `read_all` | events from `after` (exclusive), or the whole log from genesis, in sequence order. |
| `len` / `is_empty` | number of events recorded. |
| `save_snapshot(seq, ts, state)` / `latest_snapshot` | persist / read the newest folded snapshot. |

`async` because a network-backed backend genuinely is; the trait is made
dyn-compatible with `async_trait` so a `Projection` folds either backend.

### The SQLite backend (`sqlite.rs`)

`EventLog` is the **default** backend: one file on `sqlx`, WAL journaling and
`synchronous = FULL` so a committed event survives power loss. Losing the tail of
this log means restarting with a position you do not know about — the worst
failure the system has — so durability is chosen over throughput here.
`in_memory()` gives an ephemeral log for tests.

### The PostgreSQL backend (`postgres.rs`)

`PgEventLog` is the same `EventStore` contract against a Postgres server, behind
the **`postgres` feature**. The SQL differs by dialect only (`BIGSERIAL`, `$n`
placeholders, `RETURNING`, `ON CONFLICT`); the semantics are identical, so a
projection folds it the same way. Durability is the server's job (synchronous
commit) — no journal pragmas to set.

### Projections (`projection.rs`)

`Projection` folds the log into state — positions, cash, fees, order counts.
Replay is a **fold, never a re-execution**: it applies recorded outcomes, it does
not re-invoke strategies, sizing, risk or execution, so restarting after 90 days
of logged bars cannot emit thousands of historical orders.

- **`apply`** is the only place state changes; an unknown fill `side` is
  **refused**, not treated as a sell, so a casing change cannot silently invert
  the book.
- **`replay`** folds from genesis; **`restore`** starts from the newest snapshot
  and replays only the tail, bounding recovery time by the snapshot interval.
- **`restore_verified`** re-derives from genesis and **refuses a mismatch**
  (`DATA.SNAPSHOT_MISMATCH`): a snapshot is a cache of a fold, and trusting a
  wrong one silently corrupts every subsequent restart. `save_snapshot`
  serializes the current projection.

### The selector (`mod.rs`)

`open_event_store(&StateConfig, data_dir)` selects the backend from `[state]`
config, returning it behind the `EventStore` port so the rest of the system is
backend-agnostic. SQLite defaults to `<data_dir>/state.db` when no path is given;
selecting the `postgres` backend in a binary built without the feature fails here
with a clear message, mirroring the object-store backends — not a panic at the
first write. This is event sourcing: the log is the source of truth, state is a
fold of it.

![Event sourcing — the fold](../../diagrams/04-state.svg)

## Component index

| File | What it is |
|---|---|
| `data/catalog.rs` | Parquet bar catalogue — year-partitioned, idempotent merge write, `read`/`read_range`, `missing_ranges`, `verify`, `series` |
| `data/query.rs` | DataFusion over the catalogue — registers one series as the SQL table `bars` |
| `data/store.rs` | `Storage` — the `object_store` backend (local default; S3/GCS behind `aws`/`gcp`), shared by DataFusion, plugins and the catalogue |
| `data/signals.rs` | `SignalStore` — Parquet signal history, `(ts_event, ts_available)`-keyed, point-in-time `as_of` reads |
| `data/aggregate.rs` | `aggregate` — the pure tick→closed-bar fold shared by every mode |
| `data/indicators.rs` · `udwf.rs` | incremental `Indicator` structs + their DataFusion window-function wrapper and single `registry()` |
| `data/reconcile.rs` | bar reconciliation — catalogue vs venue candles, worst-`BarField` per bucket (`DATA.BAR_MISMATCH`) |
| *Analysis store* | **planned** — SurrealDB knowledge store (entities · relations · news · RAG); see `planning/data-platform.md` |
| `store/event_store.rs` | the async `EventStore` port + `Record` / `LoggedEvent` vocabulary |
| `store/sqlite.rs` | SQLite `EventLog` — the default backend (WAL, `synchronous = FULL`) |
| `store/postgres.rs` | `PgEventLog` — the PostgreSQL backend behind the `postgres` feature |
| `store/projection.rs` | `Projection` — folds the log into state; `replay` / `restore` / `restore_verified` / `save_snapshot` |
| `store/mod.rs` | `open_event_store(&StateConfig, data_dir)` — selects the backend from config |
