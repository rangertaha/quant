# Architecture — DDD Naming & Layering Conventions

> Part of the [architecture](index.md) section. See the [docs index](../../index.md).

> **Status: convention only — one exception applied.** This document is the agreed
> *target* vocabulary. It records how the existing modules and types map onto
> **Domain-Driven Design** (the industry-standard tactical patterns, layered over
> Hexagonal / Ports & Adapters). The **Infrastructure `DataSource` adapters have
> been renamed to `<Vendor>DataSource`** (`CoinbaseDataSource`, `KrakenDataSource`,
> `BinanceDataSource`, `MassiveDataSource`) — the adapter-naming rule is now real in
> code for that port. Every other layer still uses today's names; the rest of the
> rename is a later, staged effort (see [Migration](#migration)). Until then, read
> the unmigrated parts as "when we say *Repository*, we mean `store/log.rs`."

## Why DDD, and why "lite"

The codebase is already **DDD-adjacent**: it has value-object newtypes, an event
stream that is literally a stream of domain events, and a Hexagonal boundary
between the core and its adapters. Adopting DDD is therefore a *rename + regroup*
onto the standard vocabulary, not a redesign.

We adopt **DDD-lite**: the four layers and the tactical building blocks that pull
their weight, and we deliberately skip ceremony that fights Rust or re-imports
the complexity the project set out to avoid ("v1's 24 crates were the disease,
not the cure" — [layout.md](layout.md)).

Three rules govern every naming decision:

1. **Ubiquitous language wins.** The domain's real words — `sizer`, `sleeve`,
   `target`, `fill`, `venue` — are kept as-is. This is not a compromise against
   DDD; it *is* DDD's first rule. A generic "Domain Service" name that erases
   `sizer` would be *less* DDD-correct, not more.
2. **DDD-lite over orthodoxy.** Use Value Object, Entity, Aggregate, Domain
   Event, Domain Service, Application Service, Repository, and Port/Adapter.
   Avoid ceremony with no payoff in Rust (heavyweight Factories, anemic
   `...Impl`/`I...` suffix noise, one-aggregate-per-file dogma).
3. **Dependencies point inward.** DDD's Dependency Rule is the same rule the
   codebase already enforces ([layout.md](layout.md#the-dependency-rule)); the
   layer names below just relabel the rings.

## The four layers

DDD/Hexagonal layering, mapped onto today's modules. The dependency direction is
unchanged — **inner layers know nothing of outer ones.**

| DDD layer | Role | Today | May import |
|---|---|---|---|
| **Domain** | the model + the rules; no I/O, no framework | `core/` (model) · `engine/` (services) · `script/` (policy edge) | nothing outward (std + serde) |
| **Application** | use cases; orchestrates the domain; owns the driven **ports** | `backtest/` · parts of `server/` (`supervisor`, `runner`, `commands`, `jobs/`) | Domain |
| **Infrastructure** | adapters implementing the ports; persistence, feeds, vendors | `store/` · `data/` · `plugins/` | Domain (+ the port it implements) |
| **Interface** | driving adapters — how the outside drives the app | `server/http` (REST) · `cli/` · `tui.rs` · `src-tauri/` + `ui/` | anything |

```mermaid
flowchart RL
    IF["Interface<br/>REST · CLI · TUI · desktop"] --> APP["Application<br/>use cases · ports"]
    APP --> DOM["Domain<br/>model · services"]
    INFRA["Infrastructure<br/>store · data · plugins"] --> DOM
    INFRA -. implements ports .-> APP
```

## Tactical building blocks (type-level mapping)

| DDD building block | Definition | In this codebase |
|---|---|---|
| **Value Object** | immutable, identity-less, compared by value | `Price`, `Quantity`, `Symbol`, `Bar`, `Venue`, `Timeframe` (the newtypes in `core/types.rs`) |
| **Entity** | has identity + a lifecycle | `Order` (identity = `ClientOrderId`), `Bot` (identity = `BotId`) |
| **Aggregate** (+ root) | consistency boundary; outsiders touch only the root | `Portfolio` is the root over its `Position`s — mutate positions *through* the portfolio |
| **Domain Event** | a fact that happened in the domain | the `Event` stream (`Bar`, `Tick`, `Signal`, `Fill`, `Timer`, `Command`) in `core/event.rs` |
| **Domain Service** | stateless domain operation that isn't a natural method on one entity | `Allocator` (sleeves), `Sizer` (target → order), `RiskGate` |
| **Application Service** | orchestrates a use case; no business rules of its own | `Supervisor`, `Runner`, `Commands`, the `Job`s |
| **Repository** | collection-like access to persisted aggregates; hides storage | `store/log.rs` (event store), `SecretStore` |
| **Port** | an interface the app defines for the outside (driven) | `Broker`, `DataSource`, `SignalSource`, `Notifier` traits |
| **Adapter** | a concrete implementation of a port | `plugins/broker/coinbase`, `plugins/data_source/kraken`, `plugins/notifier/telegram` |
| **Factory** | encapsulates non-trivial construction | used sparingly — only where building an aggregate is non-obvious (not a blanket pattern) |

## Ports & Adapters naming

Ports come in two directions; name them for the direction and the role.

- **Driven (secondary/outbound) ports** — what the app *needs* from the world.
  Named for the role as a **role noun** (`Broker`, `DataSource`, `SignalSource`,
  `Notifier`) or, where the boundary is persistence, a domain-flavored synonym:
  - **Repository** — collection-shaped persistence of aggregates (`OrderRepository`).
  - **Store** — durable state that isn't collection-shaped (`SecretStore`, `EventStore`).
  - **Gateway / Client** — access to an external system/API (`CoinbaseClient`).
- **Driving (primary/inbound) ports** — how the outside drives the app: the
  application services the Interface layer calls (REST handlers → `Supervisor`,
  `Runner`, `Commands`).

**Adapters** are named `<Vendor/Tech><Role>` — `CoinbaseBroker`,
`KrakenDataSource`, `TelegramNotifier`. One port, many adapters.

## Naming cheat-sheet

| Thing | Convention | Example |
|---|---|---|
| Port (interface) | undecorated **role noun**, Rust `trait` | `Broker`, not `IBroker` or `BrokerImpl` |
| Adapter (impl) | `<Vendor><Role>` struct | `CoinbaseBroker` |
| Value Object | domain noun, newtype | `Price`, `Quantity` |
| Domain Event | domain fact; prefer **past tense** for *new* events | `OrderFilled` (the `Event` enum keeps its stream-message names) |
| Domain Service | the trading verb/role, kept verbatim | `Sizer`, `Allocator`, `RiskGate` |
| Application Service | orchestration role | `Supervisor`, `Runner` |
| Repository | `<Aggregate>Repository` / `...Store` | `EventStore`, `SecretStore` |

## What we deliberately do **not** do

Kept out on purpose, so DDD adds clarity rather than ceremony:

- **No `I`-prefix or `...Impl` suffixes.** `I`-prefix is a legacy .NET artifact;
  Rust traits are already interfaces. Role noun for the trait, `<Vendor><Role>`
  for the impl.
- **No blanket Factories / no forced rich behavior on every entity.** DDD's
  OO-centric tactical patterns map awkwardly onto Rust's data + trait style;
  Value Objects and Repositories fit, Factories and behavior-heavy aggregates
  are used only where they earn it.
- **No renaming of good ubiquitous language.** `engine` ("the fixed core that
  enforces invariants"), `sizer`, `sleeve`, `target` stay. They are the
  strongest names in the system.
- **No new crates.** Layers are modules, per [layout.md](layout.md).

## Migration

This document changes **no code**. When we execute the rename:

1. Land it **layer by layer** (Domain first, outward last), so the dependency
   rule stays checkable at each step.
2. Cascade every rename into the architecture docs — [index.md](index.md),
   [layout.md](layout.md), and the diagrams — in the same change.
3. Keep the [divergences](divergences.md) log honest: until a layer is renamed,
   its DDD name here is *aspirational*, and this doc's status banner says so.
