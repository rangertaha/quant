# Rust notes

> A guided tour of the Rust this project uses, and *why* each pattern was
> chosen here. Not a general tutorial — every example is load-bearing in the
> design.

## Traits as ports

The plugin architecture is traits. A trait defines behavior a type can provide;
implementing it for `Coinbase` means the engine can use Coinbase without
knowing it exists.

```rust
pub trait Broker: Send + Sync {
    fn venue(&self) -> Venue;
}
```

**`dyn Trait` vs generics.** Two ways to be generic, and the choice matters:

```rust
fn run<B: Broker>(broker: B) { }        // static dispatch: one copy per type,
                                        // faster, decided at compile time
fn run(broker: Box<dyn Broker>) { }     // dynamic dispatch: one copy, vtable
                                        // lookup, decided at runtime
```

We use `Box<dyn Broker>` / `Arc<dyn DataSource>` because the venue is chosen
from **config at runtime** — a generic would require knowing it at compile
time, which defeats the point. The vtable cost is a few nanoseconds against a
network call measured in milliseconds.

**Object safety** is the constraint: a trait usable as `dyn Trait` cannot have
generic methods or return `Self`. That shapes the port definitions — it's why
they take concrete types rather than `impl Into<Order>`.

## `Send + Sync`, and why they're on every port

```rust
pub trait Broker: Send + Sync { }
```

- **`Send`** — the value can be *moved* to another thread.
- **`Sync`** — `&T` can be *shared* across threads.

The engine holds brokers behind `Arc` and touches them from the async I/O side,
so both are required. These are auto-traits: the compiler derives them
structurally, and a type containing an `Rc` silently loses `Send`. Stating the
bound on the trait turns that into a clear error at the impl rather than a
confusing one at the call site.

## `async_trait`

Traits with `async fn` used as `dyn Trait` still need the macro:

```rust
#[async_trait]
pub trait DataSource: Send + Sync {
    async fn candles(&self, s: &Symbol, tf: Timeframe, r: TimeRange) -> Result<Vec<Bar>>;
}
```

An `async fn` returns an anonymous `Future` type, and anonymous types can't go
in a vtable. `#[async_trait]` rewrites the method to return
`Pin<Box<dyn Future + Send>>` — a boxed allocation per call, irrelevant next to
network I/O. Native `async fn` in traits works for static dispatch but not yet
for the `dyn` use we need.

## Newtypes: making units a compile error

```rust
pub struct ClientOrderId(String);
pub struct VenueOrderId(String);
```

Both wrap a `String`, and **passing one where the other is expected will not
compile.** That single distinction is what makes order retries idempotent — v1
caught a whole bug class the same way with `OrderSize::{Base, Quote}`, where
confusing "0.5 BTC" with "$500 of BTC" is otherwise a runtime disaster.

The `Secret` newtype uses the same mechanic for a different goal:

```rust
pub struct Secret(String);

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "Secret(***)")           // redacted, always
    }
}
```

`#[derive(Debug)]` on any struct containing a `Secret` now prints `***`
automatically. Most credential leaks are a stray `tracing::debug!`, and this
makes that impossible by construction rather than by review.

## Enums for state machines

```rust
pub enum OrderStatus {
    New, PendingNew, Accepted,
    PartiallyFilled { filled: Quantity },
    Filled, Canceled, Rejected { reason: StatusCode }, Expired,
}
```

Variants carry data, so a `Rejected` order *always* has a reason — there is no
way to construct one without it. Compare with a `status: String` plus an
`Option<String>` reason, where "rejected with no reason" is representable and
will eventually happen.

`match` is exhaustive: adding `Suspended` later produces a compile error at
every site that must handle it. The compiler becomes the checklist.

## `Result`, `?`, and error types

```rust
async fn submit(&self, o: &Order) -> Result<VenueOrderId> {
    let signed = self.sign(o)?;              // `?` propagates the error
    let resp = self.http.post(url).send().await?;
    Ok(resp.json().await?)
}
```

Rust has no exceptions; fallibility is in the type. Convention here:

- **`thiserror`** for library errors — typed enums callers can match on
- **`anyhow`** for the binary — where you just want context and a message

Matching matters for us: `VENUE.RATE_LIMITED` should retry and
`VENUE.INSUFFICIENT_FUNDS` should not, and that decision needs a *type*, not a
string.

## Ownership and `Arc`

```rust
let store = Arc::new(Store::open(path)?);
let for_api = Arc::clone(&store);     // cheap: a refcount bump, not a copy
```

One owner is the default. `Arc<T>` (Atomically Reference Counted) gives shared
ownership across threads — the value drops when the last handle does. Used for
things many components read: the store, the catalog, plugin registries.

For shared *mutable* state, `Arc<Mutex<T>>`. We use it sparingly and never in
the event loop — the loop is single-threaded precisely so that state needs no
locks, which is a correctness property as much as a performance one.

## Channels: picking the right one

```rust
tokio::sync::mpsc      // many producers, one consumer — orders, commands
tokio::sync::broadcast // many consumers, each gets every message — market data
tokio::sync::watch     // latest value only — config, current price
tokio::sync::oneshot   // exactly one message — request/response
```

The trading-specific rule: **`broadcast` drops messages for slow receivers**,
and drop-on-lag is scheduler-dependent — i.e. nondeterministic.

That rules it out anywhere upstream of the event loop. If market data reached
bots over a `broadcast`, a slow bot would silently observe a *different* bar
sequence than a fast one, and the stream feeding the "deterministic core" would
itself be nondeterministic. "Stale ticks are worthless" is a latency argument;
determinism is a correctness argument, and correctness wins.

```
  venue I/O ──mpsc──> [ single-threaded loop ] ──fan-out inside the loop──> bots
                                │
                                └──broadcast──> /events SSE   (observers only)
```

- **`mpsc` into the loop** for everything that affects a decision — market data,
  fills, commands. Fan-out to bots happens *inside* the loop, where ordering is
  already defined.
- **`broadcast` only for observers** — the SSE stream feeding dashboards. A drop
  there costs a UI frame, not a trade, and must surface as `DATA.STALE_FEED`
  rather than silence.

## Compile-time plugin registration

```rust
inventory::submit! {
    IndicatorPlugin { name: "ema", build: |p| Box::new(Ema::new(p.period)) }
}
```

`inventory` collects submissions at **link time**, so a plugin registers itself
where it is defined and `inventory::iter` enumerates them at startup — no
central `match` listing every plugin, no merge conflicts when two are added at
once.

This is how you get plugin ergonomics without dynamic loading. Rust has no
stable ABI, so `.so` plugins are impractical; link-time collection gives most of
the benefit with full type safety and zero runtime cost.

## Fixed-point money

```rust
use rust_decimal::Decimal;
pub struct Price(Decimal);
pub struct Quantity(Decimal);
```

**Never `f64` for money.** `0.1 + 0.2 != 0.3` in binary floating point, and
accumulated error produces order quantities that violate a venue's tick size
and get rejected — or worse, silently rounded to something you didn't intend.
`Decimal` is base-10 fixed point: exact for the arithmetic money actually does.

`f64` remains fine for indicator math, where you want speed and a few ULPs
don't matter.

## Reading the codebase

Every module opens with a `//!` doc comment stating what it does and which Rust
concept it demonstrates — v1's convention, worth keeping:

```rust
//! Risk gate: the single choke point every order passes through.
//!
//! TEACHES (Rust): trait objects in a `Vec<Box<dyn RiskCheck>>` let the check
//! list be extended at runtime while the gate itself stays non-pluggable.
//! Extensibility and invariants are separable.
```

`cargo doc --open` renders all of it as a browsable book.
