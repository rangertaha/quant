# Architecture

> **Status: mixed.** The principles here hold and the module boundaries are
> real, but many signatures below are still the *designed* shape rather than
> the built one. Divergences are flagged inline with a blockquote; the largest
> are collected under [Where the code differs](divergences.md#where-the-code-differs).
> See [index.md](../../index.md).

## Contents

- [The event loop](event-loop.md) — total event order, replay as a fold
- [The pipeline: target → order](pipeline.md) — how a bar becomes an order
- [Backtest / paper / live parity](parity.md) — one core, three modes
- [Plugin ports](ports.md) — the edges: brokers, data sources, registration
- [Ingress — the components](ingress.md) — the DataSource/SignalSource ports, venue adapters, live feeds, the Kalshi book (block zoom, level 2)
- [Process — the components](process.md) — bots · allocator · sizer · risk gate · portfolio · supervisor (block zoom, level 2)
- [Egress — the components](egress.md) — the Broker/Notifier ports, router, brokers, notifiers, alerts (block zoom, level 2)
- [Stores — the components](stores.md) — Market Data · Analysis (planned) · Orders event store (block zoom, level 2)
- [UI — the architecture](ui.md) — the registry-driven desktop client: registries, data layer, theming (level 2)
- [UI — the component catalog](ui-components.md) — every panel and TradingView-style component (level 2)
- [Core types & crash-only recovery](recovery.md) — data and recovery
- [Layout](layout.md) — where code lives, and what may import what
- [DDD naming & layering conventions](ddd-conventions.md) — the current→DDD vocabulary mapping (convention only)
- [Where the code differs](divergences.md) — the standing gap between this document and `src/`
- [Diagrams](../../diagrams/index.md) — data-flow-centric SVG diagrams (system → layers → folders)

## Data flow at a glance

The whole system as one data flow — venue feeds enter left, become orders, and
return as fills, with one API fronting every stage. The full set (decision flow,
layers, state, plugins, source tree) is in [diagrams/](../../diagrams/index.md).

![System data flow](../../diagrams/01-system-dataflow.svg)

## The system (API · Input · Process · Output)

The top-level topology: an **API façade** over a three-stage pipeline —
**Input → Process → Output** — backed by a shared **Database** and **Secrets**
store. Input and Output each speak multiple transports (REST, sockets, NATS);
the API fronts all three stages so a client (the desktop app, the CLI) sees one
surface. The [core/plugin view below](#the-shape) zooms into *Process*.

```mermaid
%%{init: {'flowchart': {'htmlLabels': true, 'curve': 'linear', 'nodeSpacing': 50, 'rankSpacing': 55}}}%%
flowchart TB
    feeds(["▶ feeds / commands"])
    sinks(["market · subscribers ▶"])

    API["<b>API</b> — one façade<br/>REST · Sockets · NATS"]

    subgraph pipe["pipeline"]
        direction LR
        IN["<b>Input</b><br/>Sockets · REST · NATS"]
        PROC["<b>Process</b><br/>Trading · engine · bots · runner"]
        OUT["<b>Output</b><br/>NATS · Alerts · Brokers"]
        IN --> PROC
        PROC <--> OUT
    end

    DB[("<b>Database</b><br/>catalog / store")]
    SEC[["<b>Secrets</b>"]]

    feeds --> IN
    OUT --> sinks

    API <--> IN
    API <--> PROC
    API <--> OUT

    IN --> DB
    PROC <--> DB
    PROC <--> SEC
```

> **Status: partly built.** The API (`src/server/http.rs`, REST), Process
> (`src/engine/`, bots, runner), Database (`src/store/` catalog) and Secrets
> (`src/server/secrets.rs`) exist. **NATS** on Input/Output and a first-class
> **Alerts** output are backlog — see the parity roadmap's backend phases.

## The shape

```mermaid
%%{init: {'flowchart': {'curve': 'linear'}}}%%
flowchart TB
    subgraph edges["PLUGINS — touch the outside world"]
        DS["DataSource<br/>coinbase · kraken · binance"]
        SS["SignalSource<br/>funding_rate · fear_greed"]
        IND["Indicator<br/>ema · rsi"]
        BOT["Bot · *.rhai<br/><i>emits targets, never orders</i>"]
        BR["Broker<br/>simulated · coinbase"]
        JOB["Job<br/>backfill · backtest"]
        NOT["Notifier<br/>telegram"]
        SEC["SecretStore<br/>env · file · keyring"]
    end

    subgraph core["FIXED CORE — single thread, enforces invariants"]
        EL["event loop · clock"]
        LOG["event log<br/><i>append first · fsync before dispatch</i>"]
        ALLOC["allocator<br/><i>× sleeve</i>"]
        SIZE["sizer<br/><i>target → order</i>"]
        RISK["risk gate<br/><i>may reject</i>"]
        OSM["order state machine"]
        PORT["portfolio accounting"]
    end

    DS -->|bars| EL
    SS -->|signals| EL
    BR -.->|fills| EL
    IND -.->|via ctx| BOT

    EL --> LOG
    EL --> BOT
    BOT -->|targets| ALLOC --> SIZE --> RISK -->|orders| OSM
    OSM -->|logged before dispatch| LOG
    OSM -->|dispatch| BR
    OSM --> PORT

    JOB -.-> core
    NOT -.-> core
    SEC -.-> core
```

Everything that touches the outside world is a plugin. Everything that enforces
an invariant is not. The core flow reads top-to-bottom in the same order the
[event loop](event-loop.md) runs it: an event is **logged before anything acts on
it**, a bot turns it into a *target*, the allocator and **sizer** convert that
intent into an order, the risk gate may reject it, and only an order that is
**logged again before dispatch** reaches the broker — whose fills re-enter the
loop as new events.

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
