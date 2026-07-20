# Storage & data

> **Status: built.** The Parquet catalogue, DataFusion query layer, and the
> event store (SQLite default, PostgreSQL optional) all exist. Caveat: the event
> store and projections are exercised by `tests/recovery.rs` but are **not yet
> wired into any runnable command** — nothing outside `src/store/` references
> them. See [index.md](../../index.md).

Two stores, split by access pattern, with one query layer over both. Zero
services.

> **Pluggable backend (built).** The Parquet catalogue reads and writes through
> an `object_store` backend selected by `config.toml` — **local by default**
> (no services), or **S3 / GCS** when built with `--features aws`/`gcp`. The same
> store instance is registered on DataFusion's `SessionContext` and shared with
> plugins (`AppState.storage`), so catalogue bars, query, and plugin blobs all
> ride one backend. See
> [operate/config.md](../../operate/config.md#configtoml) and
> [planning/data-platform.md](../../planning/data-platform.md).

> **Pluggable event store (built).** The append-only event store is a **port**
> (`store::EventStore`) with the backend selected by `[state]` in `config.toml`:
> **single-file SQLite by default** (no services), or **PostgreSQL** when built
> with `--features postgres`. Both speak the same async interface, so projections
> fold either. SQLite is the sensible local/single-node default; Postgres suits a
> shared or multi-instance deployment.

| Data | Store | Why |
|---|---|---|
| Historical bars | Parquet | Immutable, bulk-scanned, compresses well |
| Signal history | Parquet | Same shape; required or bots are unbacktestable |
| Event log | Event store (SQLite ∣ PostgreSQL), append-only | Durability under crash, fsync per txn |
| Open orders, positions, bot state | Event store projections | Mutable, transactional, point lookups |
| Archived terminal orders/fills | Parquet | Immutable once terminal |
| **Query layer over all of it** | **DataFusion** | One SQL surface, joins across sources |

## Why not one store

Orders are OLTP; bars are OLAP. Putting order state in Parquet fails on every
axis that matters:

| Orders need | Parquet gives |
|---|---|
| Mutation (`Accepted → PartiallyFilled → Filled`) | Immutable files; a status change rewrites |
| Transactions | None |
| Small frequent writes | Wants large batches; trickle writes make thousands of tiny files |
| Point lookups | Columnar scan, no indexes |
| Crash safety mid-write | Partial write = corrupt file |

The last one decides it. A crash while appending order state to Parquet can
leave you unable to answer "what orders were open?" — precisely when you need
to. Delta Lake or Iceberg would solve the mutation problem, but commits are
milliseconds versus microseconds and you inherit compaction and vacuum as
chores, to solve a distributed-writer problem that does not exist here.

## DataFusion is a query engine, not a store

It queries Parquet, in-memory Arrow, or anything behind a `TableProvider` — it
stores nothing. Registering SQLite as a table provider gives one SQL surface
over both stores without asking either to do the other's job.

The join that justifies it — execution quality, i.e. *why* a live bot
underperformed its backtest:

```sql
SELECT f.bot_id,
       AVG((f.fill_px - b.close) / b.close) AS avg_slippage,
       COUNT(*)                             AS fills
FROM fills f                                          -- SQLite or Parquet archive
JOIN bars  b ON b.symbol = f.symbol
            AND b.ts_close = ceil(f.ts, '1h')        -- ts_close, NOT bucket start
GROUP BY f.bot_id
```

## Layout

```
data/
  coinbase/BTC-USD/1h/2023.parquet      bars
  coinbase/BTC-USD/1h/2024.parquet
  signals/funding_rate/*.parquet        signal history
  signals/fear_greed/*.parquet
  archive/fills/*.parquet               terminal orders/fills

state.db                                SQLite: event log + projections

runs/
  2026-07-19T14:22-a3f9/                every run, any mode, same shape
    config.toml                           snapshot of what ran
    meta.json                             git sha, mode, data range, seed
    trades.parquet
    equity.parquet
    metrics.json
```

**Every run writes identically-shaped artifacts regardless of mode.** That is
what makes `quant compare <live-run> <backtest-run>` possible — the single most
valuable diagnostic in algo trading.

## Event sourcing

```sql
-- append-only: the source of truth
CREATE TABLE events (
  seq     INTEGER PRIMARY KEY,       -- monotonic, replay order
  ts_ns   INTEGER NOT NULL,
  bot_id  TEXT,
  kind    TEXT NOT NULL,             -- OrderSubmitted|Accepted|Filled|CommandApplied|...
  payload TEXT NOT NULL              -- JSON
);

-- derived projections: rebuildable from events
CREATE TABLE orders    (client_order_id TEXT PRIMARY KEY, venue_order_id TEXT,
                        bot_id TEXT, status TEXT, ...);
CREATE TABLE positions (bot_id TEXT, instrument TEXT, qty TEXT, avg_px TEXT,
                        PRIMARY KEY (bot_id, instrument));
CREATE TABLE bots      (name TEXT PRIMARY KEY, script_hash TEXT, config TEXT,
                        status TEXT, allocation TEXT);
CREATE TABLE scripts   (hash TEXT PRIMARY KEY, source TEXT, submitted_at INTEGER);
```

Four properties this buys:

- **Restart is a replay.** Rebuild `orders` and `positions` from `events`, then
  reconcile against the venue. No trusted in-memory state.
- **Scripts are content-addressed.** Every order traces to the exact script text
  that produced it — how you answer "what code made this trade" months later,
  and what makes hot submission auditable.
- **Per-bot attribution is inherent**, since `bot_id` is on every event.
- **Backtest and live share the schema.** A backtest job writes the same events
  to a run-scoped database file, so comparison operates on identical data.

### Durability

Order events are fsynced before being acted on — **and before the broker is
called**, not after. Never batch-buffer them: losing the tail means restarting
with a position you do not know about, which is the worst failure mode this
system has. This is the specific job SQLite is here to do.

### Snapshots and truncation

An append-only log grows forever, and replay-from-genesis gets slower every
day. Two mechanisms bound it:

```mermaid
flowchart LR
    E["events<br/>seq 0…N"] --> S["snapshot @ seq K<br/>orders · positions · bots · indicators"]
    S --> R["restart = snapshot(K)<br/>+ replay(K…N)"]
    E --> A["archive seq &lt; K<br/>→ Parquet"]
    A --> T["truncate SQLite"]
```

- **Snapshots** are written periodically and on clean shutdown, capturing the
  projections *and* `BotSnapshot` indicator state. Restart loads the newest
  snapshot and replays only events after it, so recovery time is bounded by
  snapshot interval rather than account age.
- **Archived events** move to Parquet before truncation, so the audit trail is
  permanent even though `state.db` stays small. DataFusion queries the archive
  and the live log through one view, so history is seamless.
- **Retention is asymmetric by kind.** Order, fill, and command events are kept
  forever (audit). Bar and tick events — reproducible from the catalog — are
  archived aggressively.

**Snapshots are verified, not trusted.** A snapshot is a cache of a fold, and a
wrong one silently corrupts every subsequent restart. So a periodic job replays
from genesis in a scratch database and asserts equality with the snapshot; a
mismatch is `Critical` and blocks truncation. That check is only possible
because reconciliation results are themselves events — without that, replay
from genesis would legitimately disagree and the assertion would be useless.

## Data commands

```bash
quant backfill BTC-USD --tf 1h --from 2020-01-01   # idempotent, fetches only gaps
quant backfill status                                # what exists, with gaps
quant backfill verify                                # duplicates, gaps, bad OHLC
```

Rules:

- **Idempotent and incremental.** Re-running fetches only what is missing. This
  runs constantly; it must never be a "am I about to re-download two years?"
  decision.
- **Backtests never touch the network.** Reading local Parquet is what makes
  iteration fast and results reproducible.
- **`verify` is not optional.** Venues return duplicate bars, gaps over
  outages, and occasionally bad OHLC where `high < close`. Finding that during
  a backtest is confusing; finding it in `verify` takes seconds.

## Performance target

**A one-year hourly backtest finishes in under a second.** This is a hard
target, not an aspiration. At one second you explore freely; at thirty you
batch your ideas; at two minutes you stop iterating and start rationalizing
whatever you already have.
