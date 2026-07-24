# The dataflow engine — a typed live-DAG microkernel that orchestrates plugins

> **Status: proposal / design.** This describes a major refactor: reshaping the
> system into a small fixed engine that streams one universal `Event` through a
> live, type-checked DAG of plugins. Nothing here is built yet. Every claim is a
> *target*, not current behaviour. The diagrams in this folder illustrate it.

## The thesis — a narrow waist

![A microkernel that orchestrates plugins](01-narrow-waist.svg)

One idea drives the whole design: a **narrow waist** (an hourglass). A tiny,
fixed **kernel** in the middle; all behaviour lives in **plugins** above and
below it. The kernel holds *zero* domain logic. It does exactly six things and
nothing else:

1. **Types** — collect each plugin's published schema; type-check the graph.
2. **Reconcile** — load enabled configs from the store, one instance per config.
3. **Wire** — build the typed DAG from dependency relationships.
4. **Schedule** — stream Events through the DAG in order.
5. **Supervise** — lifecycle of long-lived plugins; safe drain on change.
6. **Instrument** — wrap every node with a metrics collar.

Everything a trader cares about — news, feeds, indicators, strategies, risk,
brokers — is a **plugin** the kernel orchestrates. The trading system becomes a
**set of plugins plus a wiring graph**, both of which are *data*, not engine
code. That is the composable-from-minimal-primitives goal, made concrete:

> **1 struct (`Event`) + 1 interface (`Node`) + schema-as-data + 1 reconciler.**

## The Event — one value, InfluxDB-shaped

![One value flows through every stage](02-event.svg)

The single data structure on the bus is an **`Event`** in **InfluxDB
line-protocol** shape: a `measurement`, a set of string `tags` (dimensions), a
set of `fields` (values), and a nanosecond `ts`. Every stage consumes Events and
emits Events; the `measurement` distinguishes a tick from a bar from a signal
from an order from a fill.

Because an Event *is* an InfluxDB point, the whole system is natively
time-series and natively observable — but two consequences must be designed in:

- **Precision.** InfluxDB fields are `f64`/`i64`/`bool`/`string`, but money must
  stay exact (`Decimal`). Money fields ride as **scaled integers** (fixed base
  units, e.g. ×1e8), never `f64` — otherwise we re-open the lossy-money problem
  the codebase already fights (the Parquet Decimal128 backlog exists for exactly
  this reason).
- **Typing.** A string-keyed bag loses the compile-time guarantees the money
  path leans on. We recover them at the graph layer — see *Typed wiring* below.

## Plugins — two shapes, one contract

![Two plugin shapes, one contract](03-plugin-archetypes.svg)

Every plugin does the same two things: **publishes its schema** and **loads its
config**. They come in two archetypes, differing only in lifecycle:

- **Service plugins** are long-lived — they own a task or a connection and need
  to be *controlled*: `start · stop · pause · health`. These are the **sources
  and sinks**: News crawlers, Ingress feeds, Broker connections, the EventLog
  writer.
- **Function plugins** are invoked per Event — `handle(Event) → Events`, no
  lifecycle (they may still hold state across calls). These are the **operators**
  in the middle: Indicators, Risk rules, routing policies.

Sources are the DAG's roots, sinks its leaves, functions its interior.

![Built-ins and directory plugins, one registry](12-plugin-loading.svg)

Plugins do **not** all have to be compiled in. Compiled built-ins (the money
path stays typed Rust) and **script plugins loaded from a directory at runtime**
(`.rhai` files — sandboxed: no filesystem/network, operation caps, and a script
may only emit the Types it declared) meet in one **Registry** of factories; the
graph cannot tell them apart. WASM is the future third tier if sandboxed
*compiled* plugins are ever wanted.

## The live DAG — typed wiring

![Edges are type-checked at wire time](04-typed-dag.svg)

Plugins declare **dependencies** on other plugins; those edges form a directed
acyclic graph, and Events flow along it in topological order. Each node declares
the **Types** it consumes and emits, so **an edge is legal only if the producer's
output Type matches the consumer's input Type** — checked when the graph is
*wired*, not after money moved. This restores the static guarantee the raw Event
bag would have lost.

The dependency edges *are* entity-DB **relationships** (the `relate` graph built
in the entity store), so the wiring is data in SurrealDB — a graph database —
and building, traversing, and cycle-checking the DAG is native graph query.

![The trading system is a wiring graph](05-pipeline-dag.svg)

At the coarse level the pipeline reads `News → Signals → Ingress → Indicators →
Strategies → Risk → Egress → Brokers → EventLog`. But the real execution order is
the fine-grained **instance DAG** that spans those blocks — a feed feeds two
EMAs, which feed a MACD, which feeds a strategy, and so on. Disjoint sub-graphs
run concurrently; ordering discipline lives at the joins.

## The control plane — desired state, reconciled live

![Desired state in the database, reconciled live](06-control-plane.svg)

The **entity DB (SurrealDB) + Internal API** is the single source of *desired*
configuration. Each block reads its config and instantiates its plugin
instances; **every enabled configuration is loaded as an instance at startup**. A
**config file supplies defaults**, layered *under* the database (file ⊕ store).

This is the **controller / reconciliation pattern**: desired state in the DB,
controllers converge the running state to match. A write through the Internal API
is an edit to desired state that **mutates the live DAG in place** — add, remove,
or rewire nodes; start or stop services — **with no restart**. The trigger is
native: SurrealDB **live queries** notify each block when its config changes.

The money-path blocks (Strategies/Risk/Egress/Brokers) reconcile **safely**:
drain in-flight work, atomic swap, never interrupt an open order — the same
reason the supervisor takes a lock today.

**Status: BUILT — nodes AND services.** `GraphSpec::diff`/`diff_ids` →
changesets; the runtime's `Mutator` validates node changes against a Ports
dry-run and swaps at a round boundary (survivor state intact, invalid changes
refused with the old graph untouched), and mutates the service set with
**drain-before-swap** (per-service stop signals; a removed service processes
what it holds before its task ends; a source added live joins the frontier at
the released watermark — no stall, no time-rewind). `EntityStore::watch_changes`
(SurrealDB live queries, proven on Mem *and* SurrealKv) drives the
level-triggered watcher, which reconciles both halves in three phases (drain
removals → node changeset → spawn additions) with per-phase applied-state
tracking. End-to-end tested both ways: a node pipeline written to the database
mid-run processes the next wave, and a *service* record written mid-run becomes
a running source whose events flow. Purely by editing data; no restart.

## Ingress — fan-in, and replay is just a source

![Fan-in — and replay is just a source](07-ingress-replay.svg)

The **Ingress Controller is a fan-in router**: many inbound producers (feeds,
News, Signals) merge into one **timestamp-ordered** Event stream. Determinism
comes from **frontiers/watermarks** at the merge (bounded lateness), so replaying
the log reproduces the same order.

The payoff: **replay is just another source plugin.** A replay source streams a
recorded EventLog back through Ingress, so **backtest / test / live differ only
by which source is enabled** — same DAG, deterministic, testable by construction.

## Egress — policy fan-out

![Policy router to broker instances](08-egress-fanout.svg)

The **Egress Controller is a policy router**: it routes each approved order to a
**broker instance** by policy (`round-robin · weighted · lowest-cost ·
best-price` — today's `BrokerRouter`, generalized onto the Event bus). Fills fan
back in as Events and re-enter the stream and the log.

## Safety — the one guarantee, kept as a Type

![A strategy still cannot reach a broker](09-safety-typing.svg)

The invariant that makes the system safe — *bots cannot place orders* — survives
the move to a uniform Event, as a **typing rule**: only a **Risk** node can mint
an **`ApprovedOrder`**, and a **Broker** consumes *only* that Type. A strategy
can emit a `Target`, never an `ApprovedOrder`, so a `Strategy → Broker` edge
**won't type-check** — it is rejected at wire time, before any money moves. The
guarantee moves from the language's type system into the graph's types, and is as
strong as before.

## Observability — intrinsic, and traceable

![Every node is instrumented, for free](10-telemetry.svg)

Because an Event *is* a metric and the `Node` interface is uniform, the kernel
**wraps every node with a metrics collar**: throughput, latency, errors, and
backpressure are captured for every plugin, uniformly, and stream straight to
InfluxDB / Prometheus. Observability is not bolted on — it falls out of the
design.

And because every Event is captured in the EventLog with its lineage, any issue
is **traceable end-to-end**: a bad fill reconstructs backward through broker →
egress → risk → strategy → indicator → the exact tick that produced it. Event
lineage is built-in distributed tracing.

## Recursion

The overview shows the top-most blocks, but the model is **self-similar**: any
block can itself contain a whole system of sub-blocks and plugins, wired the same
way. A nested sub-system is one node in its parent's DAG that expands internally.
One uniform contract, at every level.

## Open decisions

These are the calls that shape the kernel; each must be expressible as a
value-type choice, a DAG rule, or a reconciler policy — if one needs a bespoke
subsystem, the kernel is missing a primitive.

1. **Event field value type** — scaled-integer money (recommended) vs f64.
2. **Per-stage / per-Type emission rules** enforced at config-write time.
3. **EventLog scope** — full lineage log (source of truth, replayable) vs
   business-events-only audit tail. *(Full log is what makes replay + tracing
   work.)*
4. **Fan-in ordering** — timestamp frontiers with bounded lateness (recommended)
   vs best-effort, which would break backtest/live parity.
5. **Safe money-path reconcile** — which reconciles may block on in-flight
   orders, which are refused.
6. **Plugin-schema namespace** — plugin config schemas live in their own space,
   distinct from the five profile kinds (group/person/place/thing/asset).
7. **Recursion boundary** — how a nested sub-system enters/leaves as a single
   DAG node, and how deep it is allowed to nest.

## Migration — strangler-fig, money path last

![Strangler-fig: engine beside the working system](11-migration.svg)

This replaces the Event type, the plugin system, the config system, the control
plane, and the money path — so it is done as a **strangler-fig**: stand the new
engine up *beside* the working system and migrate stages inward, money last.

- **A — Kernel.** `Event` + `Node` + reconciler + EventLog. No domain plugins.
  **DONE** (`src/dataflow/`: event/node/graph — typed edges, cycle rejection,
  deterministic run; the Strategy→Broker edge is rejected at build time).
- **B — No-money slice.** `News → Ingress → Indicators → EventLog` through the
  engine, proving the model with zero money at risk. **DONE** (service archetype
  + Supervisor, fan-in Runtime, Registry with compiled + directory-loaded Rhai
  plugins, and `reconcile`: the entity DB's enabled configs + `feeds`
  relationships become the running slice — proven end-to-end from database
  records to an EventLog file, deterministic under replay. The **frontier
  merge** has since landed too: per-service lanes, watermarks, one timestamp
  tier per round — determinism now holds for any number of sources.)
- **C — Strategies + Risk** on paper/replay, with the `ApprovedOrder` typing rule
  enforced. **DONE**: `ThresholdStrategy` (band → `target`) and `RiskGate` (the
  only minter of `approved_order`: delta-from-position sizing, clamp, deadband,
  kill switch; paper-mode position) run as graph nodes, end-to-end tested from
  replayed ticks to exact sized orders. Reserved Types (`approved_order`,
  `target`) cannot be claimed by a script config — refused at build time — so
  the safety rule holds by Ports, by edge type-checks, AND by the registry.
  Real fill feedback (broker → fill → position) arrives with stage D.
- **D — Egress + Brokers**, gated — signs but does not send (the existing
  Polymarket posture), operator-armed. **Paper half DONE**: the `PaperBroker`
  node fills at the order price and the runtime's **fill re-entry** closes the
  loop without graph cycles (fills return as external inputs, cascade-capped
  against echo storms); the `RiskGate`'s position now comes from real fills,
  with in-flight (`outstanding`) tracking so orders never stack; `fill` is a
  reserved Type. Remaining: the real venue broker as a gated *service* node
  (reuses the signed-but-never-sent Polymarket posture) — operator-armed, last.
- **E — Cut over** and retire the old spine.

Each stage lands green; the money path is last and stays gated.

## What we already have to build on

The primitives are partly built: the **entity store** (Types, Entities,
`relate` relationships — the DAG substrate), the **SurrealDB ConfigStore** (file
⊕ overrides), the **BrokerRouter** (policy fan-out), the **InfluxDB egress +
Prometheus metrics**, the **event store** (append-only, replay-on-boot), and the
**supervisor** hot-reload (the reconcile precedent). The refactor generalizes
these one-offs into the uniform kernel above.
