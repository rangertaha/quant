# Architecture

> **Status: mixed.** The principles here hold and the module boundaries are
> real, but many signatures below are still the *designed* shape rather than
> the built one. Divergences are flagged inline with a blockquote; the largest
> are collected under [Where the code differs](divergences.md#where-the-code-differs).
> See [index.md](../index.md).

## Contents

- [The event loop](event-loop.md) — total event order, replay as a fold
- [The pipeline: target → order](pipeline.md) — how a bar becomes an order
- [Backtest / paper / live parity](parity.md) — one core, three modes
- [Plugin ports](ports.md) — the edges: brokers, data sources, registration
- [Core types & crash-only recovery](recovery.md) — data and recovery
- [Layout](layout.md) — where code lives, and what may import what
- [Where the code differs](divergences.md) — the standing gap between this document and `src/`

## The shape

```mermaid
flowchart TB
    subgraph edges["PLUGINS — touch the outside world"]
        DS["DataSource<br/>coinbase · kraken · binance"]
        BR["Broker<br/>simulated · coinbase"]
        SS["SignalSource<br/>funding_rate · fear_greed"]
        IND["Indicator<br/>ema · rsi"]
        BOT["Bot<br/>*.rhai"]
        JOB["Job<br/>backfill · backtest"]
        NOT["Notifier<br/>telegram"]
        SEC["SecretStore<br/>env · file · keyring"]
    end

    subgraph core["FIXED CORE — enforces invariants"]
        EL["event loop · clock"]
        OSM["order state machine"]
        ALLOC["allocator"]
        RISK["risk gate"]
        PORT["portfolio accounting"]
        LOG["event log"]
    end

    DS --> EL
    SS --> EL
    IND --> EL
    BOT --> EL
    EL --> ALLOC --> RISK --> OSM --> BR
    OSM --> PORT --> LOG
    JOB -.-> core
    NOT -.-> core
    SEC -.-> core
```

Everything that touches the outside world is a plugin. Everything that enforces
an invariant is not.

## Threading

A **single-threaded core**. The event loop, all bot logic, the allocator, risk,
and execution dispatch run on one thread in a defined order. Network I/O,
Parquet writes, and venue adapters run on async runtimes and feed the loop over
channels.

```mermaid
flowchart TB
    subgraph async["ASYNC / THREADED — I/O only"]
        WS[websockets]
        REST[REST]
        DB[SQLite]
        PQ[Parquet I/O]
    end
    subgraph single["SINGLE THREAD — deterministic"]
        LOOP["event loop → bots → allocator → risk → exec"]
    end
    WS -->|mpsc| LOOP
    REST -->|mpsc| LOOP
    LOOP -->|mpsc| DB
    LOOP -->|mpsc| PQ
```

This is not a performance compromise, it is the point. A given sequence of
events always produces an identical sequence of orders, so a session can be
replayed bit-for-bit. Independently scheduled components on a work-stealing
runtime would make interleaving nondeterministic, and live bugs would become
unfalsifiable — you could never prove you fixed one.
