# Data platform — heterogeneous, dimensional storage

> **Status: ○ design.** Nothing here is built yet. Today the catalogue stores a
> fixed OHLCV bar schema per `(venue, symbol, timeframe)` in Parquet, queried by
> DataFusion (see [concepts/data/storage.md](../concepts/data/storage.md)). This
> document is the target for growing that into a general, multi-source,
> multi-dimensional, multi-media data platform. Part of [planning/](roadmap.md);
> see the [docs index](../index.md).

## The problem

We want to collect and relate data that does not share one shape:

- **The same asset from many sources/brokers** — `BTC-USD` priced by Coinbase,
  Binance, and Kraken at once; the same instrument quoted by multiple brokers.
- **News headlines** — short text, timestamped, tied to symbols.
- **Web-page content** — larger text/HTML documents.
- **Images** — binary blobs (charts, screenshots, scanned filings).

A single store forced to hold all of these serves none of them well. The design
principle is **the right store per data shape, unified by dimensions and
references** — not one database.

## Store per shape

| Data | Store | Why |
|---|---|---|
| Prices/bars — same asset, many sources/brokers | **Parquet + DataFusion** catalogue | columnar time-series; `source` · `venue`/`broker` are **dimensions/partitions** |
| Asset identity across sources (`BTC-USD@coinbase` ≡ `XBTUSD@kraken`) | **SurrealDB** graph | entity resolution — a relations problem |
| News headlines | **SurrealDB** (document + full-text + vector) | text w/ relations to symbols; feeds RAG |
| Web-page content | **object store** (blob) + SurrealDB (chunks + embeddings) | large text: blob → object store, searchable index → DB |
| Images | **object store** (blob) + SurrealDB (ref + metadata + embeddings) | binary never belongs in a row store or a Parquet cell |

These are not three separate ideas — they **compose**:

- **Object store (local · S3 · GCS)** — a **shared byte substrate**, reached
  through one port by **both DataFusion and any plugin**. DataFusion reads/writes
  the **Parquet** catalogue through it; a plugin uses the *same* store to put or
  get **whatever** it needs — raw web pages, images, model artifacts, exports,
  snapshots. One backend, one credential path, many writers. Pluggable via the
  `object_store` crate; default local, selected by [config](../operate/config.md).
- **Parquet + DataFusion** — analytical, dimensional **time-series**.
- **SurrealDB** — **identity, relations, documents, and vectors**: the glue that
  says "these belong to the same asset" and powers news/RAG over text and images.

## The dimensional envelope — the InfluxDB data model

Every record, whatever its payload, carries the **same dimensional envelope**.
We adopt **InfluxDB's line-protocol data model** verbatim as the vocabulary:

| InfluxDB term | Here | Example |
|---|---|---|
| **measurement** | the kind of record | `bar` · `quote` · `news` · `page` · `image` |
| **tags** (indexed dimensions) | who/what/where | `source=coinbase` · `broker=…` · `asset=BTC-USD` · `asset_type=crypto_spot` |
| **fields** (values) | the payload, or a reference to it | `open/high/low/close/volume`, or `blob_ref=s3://…` |
| **timestamp** | event time | `ts_event` |

Same asset from three brokers is simply three records with the same `asset` tag
and different `source`/`broker` tags — **no schema change**. Small structured
payloads live inline (Parquet columns / SurrealDB fields); large or binary
payloads live in the object store and the record keeps only a **reference**
(`s3://…` / `gs://…` key). This is the InfluxDB tags-and-fields idea generalized
to heterogeneous payloads.

### Can we use the same format as InfluxDB?

Yes — the **model and foundation**, though not the legacy file format:

- **Data model** — ✅ measurement / tags / fields / timestamp, exactly as above.
- **On disk** — **Parquet**, which is what **InfluxDB 3.x (IOx) itself uses**.
  Modern InfluxDB is *built on Apache Arrow + DataFusion + Parquet* — the same
  stack this project runs — so we share InfluxDB 3's foundation.
- **Ingest** — we can accept **InfluxDB line protocol** as an ingest format,
  parsing it into Arrow `RecordBatch`es → Parquet (a data-source/ingest plugin).
- **Query** — **SQL** (DataFusion), which is also how InfluxDB 3 exposes data.
- **Not** the InfluxDB 1/2 **TSM** file format, and **not** Flux — those belong
  to the older proprietary engine we are deliberately not adopting.

So "the same format as InfluxDB" is a yes for the **line-protocol data model,
Parquet storage, and SQL** — we are on the InfluxDB-3 stack, not the legacy one.

### Physical layout

Two proven Parquet layouts, both handled by DataFusion:

1. **Wide/sparse** — one column per tag + field, many nullable columns. Parquet
   is columnar: null cells and repeated tag values cost almost nothing (RLE +
   dictionary encoding), so wide multi-source schemas compress well.
2. **Tall/tidy** — `(ts, measurement, tags: Map/Struct, value)`; maximally
   flexible for arbitrary dimensions, with some nested-query limits.

Lay files out **Hive-partitioned** as `measurement=…/source=…/asset=…/date=…/`
so DataFusion prunes partitions and wide datasets stay fast.

## Entity resolution — a canonical symbology layer

"Same asset type and name from multiple sources/brokers" is precisely **entity
resolution**: one canonical `Asset` entity with per-source aliases (Coinbase
`BTC-USD`, Kraken `XBTUSD`). The `DataSource` port already hints at this — each
adapter translates its own symbol vocabulary (see
[concepts/architecture/ports.md](../concepts/architecture/ports.md)). SurrealDB's
graph is the natural home for the canonical map:

```
Asset ──observed_by──▶ Source / Broker      (which venues price it)
Asset ──mentioned_in──▶ NewsHeadline         (news about it)
Page / Image ──about──▶ Asset                (documents/media about it)
```

Time-series queries filter by the `asset` tag; the graph answers "which sources,
which news, which pages/images" and resolves aliases to one canonical asset.

## The picture

![Data platform](../diagrams/07-data-platform.svg)

## Relationship to current code

- **Catalogue** (`src/data/`) — generalize from the fixed OHLCV schema to the
  measurement/tags/fields envelope; keep OHLCV as one measurement.
- **Object store** — swap the local path for an `object_store` backend selected
  by config; credentials via `SecretStore`.
- **SurrealDB** — a new store the process and plugins reach through a port.
- **Ingest** — line-protocol and per-source adapters land records in the same
  envelope regardless of shape.

## Dependencies (backlog)

This design is the umbrella over four backlog items, best built in this order:

1. **Config file + precedence** — 🟡 *built (core):* `config.toml` with `[data]`
   + `[storage]` and the precedence chain now load at startup
   ([config](../operate/config.md)); cluster topology still to come.
2. **Pluggable object-store backend** — 🟡 *built (foundation):* one
   `object_store` backend (local default; S3/GCS behind the `aws`/`gcp`
   features) is selected by config and shared at boot via `AppState.storage`, so
   **plugins can already put/get blobs** and DataFusion can register it.
   *Remaining:* route the Parquet catalogue's own write/read through it (the
   sync→async catalogue conversion) so **bars** land on S3/GCS too.
3. **Generalized dimensional data model** — ⛔ the envelope above; line-protocol
   ingest; wide vs. tall layout + partitioning.
4. **SurrealDB knowledge store** — ⛔ entities, relations, news, pages, image
   metadata, and vectors for RAG.
