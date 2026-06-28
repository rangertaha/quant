# Layer · Storage

[↑ system](../ARCHITECTURE.md) · [telescope index](README.md)

> One embedded database, in-process — the system's pantry + notebook.

## Where it sits
```
   handlers / operators / ingest ──put/get/candles──►  quant-store  ──►  SurrealKV (on disk)
                                                          (in-process, no server)
```

## Crates
| Crate | Role | Key public API |
|---|---|---|
| **quant-store** [src](../../crates/quant-store/src/lib.rs) | Embedded SurrealDB (pure-Rust SurrealKV backend). Persists candles + backs the generic `DataStore`. | `Store::open(path)`, `save_candles`, `impl DataStore`, `impl MarketData` |

## How it works
- Opens an on-disk embedded DB (`Surreal::new::<SurrealKv>`); no external server.
- Candles are stored as a private `StoredCandle` (plain `f64`/`i64`) with a
  deterministic id (`venue_symbol_tf_ts`) so re-backfilling **upserts** (no dupes).
- Implements `DataStore` (`put`/`get`/`query`) so **in-process plugins** (DAG
  handlers, stream operators) persist through one handle. Out-of-process MCP
  servers do **not** touch it — they return data the host writes.

## Data in / out
- **in:** `Candle`s from `quant-data`; JSON docs from plugins.
- **out:** `Vec<Candle>` (range queries) to backtest/agent; JSON to plugins.

## Zoom in
`cargo doc -p quant-store --open`.
