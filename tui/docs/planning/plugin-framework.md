# A plugin framework for the console

The console already has a plugin system — for **widgets**. `script.rs` loads
`.rhai` files from `~/.config/quant/console/widgets/`, gates them behind a trust
ledger, and builds them into `Box<dyn Widget>` on the same trait as the
built-ins. It works, it is sandboxed, and it has an operation limit.

What it is not is a *framework*: widgets are the only thing an operator can add.
Data sources are a JSON list the console cannot extend, commands are a static
table, and there is no way to package any of it as one installable thing.

This plan generalises what already works rather than replacing it.

## The invariants any design must keep

1. **Zero dependency on `quant`.** Not a `use`, not a Cargo entry. HTTP to
   `quant serve` is a wire contract, not a code dependency — that distinction is
   what lets the mock stand in for the whole engine.
2. **No plugin reaches the money path.** Today's ceiling: a script may notify,
   may request an entity write (operator confirm + server RBAC), and may reshape
   its own view. It may not place an order, arm a broker, or mint a reserved
   type. A new extension point inherits that ceiling or does not ship.
3. **Trust is content-addressed.** A script runs only after `:widgets trust`,
   keyed by hash, so editing a trusted file un-trusts it.
4. **Failure is loud.** A plugin that cannot load says so on the status line and
   is listed by `:plugins`. Silence is how a dead data source looks healthy.

## The shape

One manifest, one directory, many extension points:

```
~/.config/quant/console/plugins/<name>/
  plugin.toml        # what this provides
  widget.rhai        # optional — scripted capabilities only
```

```toml
name = "orderbook"
provides = ["widget", "listener"]
```

Data sources and commands are Rust, compiled in, and register themselves — they
need no manifest. The manifest exists for what an operator DROPS IN, which is
scripts.

`plugin.toml` is the framework's whole surface: the console reads it to know
what to register, without executing anything. Discovery is a directory walk;
loading is per-capability and independently fallible — a broken command must not
cost the operator its widget.

The existing `widgets/*.rhai` layout keeps working: a bare `.rhai` file is a
one-capability plugin with an implied manifest. Nothing an operator already has
stops loading.

## Extension points

| Point | Status | Hook |
|---|---|---|
| Widget | ✅ shipped | `meta` / `data_needs` / `view` / `on_key` |
| Listener | ✅ shipped | `on_cursor` / `on_submit` / `on_alert` / `on_key` |
| **Data source** | to build | Rust `DataSource` — `describe()` / `run(sink, cancel)`, supervised |
| **Command** | to build | `commands()` → registers into `command::ALL` |

### Data sources — Rust plugins run as consumer services

Data sources are **Rust**, not scripts: a type implementing `DataSource`,
registered by kind at build time. Scripting is right for a widget (pure, called
per frame, sandboxed); it is wrong for a consumer that holds a socket, retries,
and runs for days.

Each configured source is a **service**: a long-running task the console starts,
supervises, and can stop. That is a second ingress path — today the console has
exactly one, `fetch.rs` polling routes on a timer — so the concurrency rule has
to be stated before any of it is built.

```rust
/// A source the console runs. One instance per entry in `sources.json`.
pub trait DataSource: Send {
    /// Columns and a human name, for the SOURCE tab and the grid header.
    fn describe(&self) -> SourceInfo;

    /// Pump rows into `sink` until cancelled. Returning `Ok` means the stream
    /// ended on purpose; `Err` means it broke and the supervisor should retry.
    async fn run(&mut self, sink: Sink, cancel: Cancel) -> Result<(), SourceError>;
}
```

**The snapshot keeps ONE writer.** A service never touches `Snapshot`. It owns a
bounded channel; the run loop drains it on tick, exactly as `fetcher.drain` does
today. So the render path stays single-threaded and lock-free, a slow consumer
applies backpressure to itself instead of to the UI, and a wedged source cannot
stall a frame. A bounded channel that fills is a *reportable state*, not a
silent drop — it shows as `lagging` with a dropped count.

**The supervisor** owns each service's lifecycle and its truth:

| State | Means |
|---|---|
| `starting` | connecting |
| `running` | rows arriving; carries last-row-at and rows/sec |
| `lagging` | the sink is full and rows are being dropped |
| `retrying` | failed, backing off; carries the error and the next attempt |
| `failed` | retries exhausted — needs the operator |
| `stopped` | the operator stopped it |

Backoff is exponential with a cap and jitter. A source that fails at 3am must not
hammer a venue until morning, and ten sources must not retry in lockstep.

**Surfaced, not hidden.** A `sources` widget lists every service with its state,
last error and rate; `:sources start|stop|restart <name>` drives them. This is
the whole reason to build a supervisor rather than spawn tasks and hope: a data
source that died at 3am and a data source with nothing to say look identical
from the UI unless something makes the difference visible.

**The kinds, and how each is driven.** Sources are Rust drivers IN the console,
polling on the widget's own refresh interval (the `⟳1s` field already on the
SOURCE header) and emitting **`Row`s** — the type widgets already return. So a
source works with the existing cursor, filters, highlight rules and alerts with
no adapter at all.

A DataFrame layer was considered and dropped. It would sit between a driver and
a renderer that does not want columns: the grid draws rows of semantic cells,
and every capability a frame would have bought — filtering, search, highlight
rules — the grid already has. What it would have cost is real: a large
dependency, a fixed schema a JSON stream cannot promise, and chunk
fragmentation on any source left running for an hour. Column TYPES still matter
for alignment, and those come from `describe()`, which has to be authoritative
anyway.

| Kind | Driver | Shape |
|---|---|---|
| `sqlite` | `rusqlite` | poll: run SQL every interval |
| `surrealdb` | `surrealdb` | poll: run SurrealQL every interval |
| `influxdb` | `reqwest` (already a dependency) | poll: Flux over HTTP |
| `nats` | `async-nats` | **subscribe**, not poll — see below |
| `sse`, `ws` | `reqwest` / `tokio-tungstenite` | subscribe |

A streaming source emits records as they arrive; the supervisor drains them on
tick and the widget keeps a rolling window. Batching happens at the drain
boundary that already exists, so a chatty stream costs one redraw, not one per
message.

**NATS is not a database.** It is a bus: you subscribe and messages arrive, there
is nothing to query on a timer. Modelling it as "periodically query" would mean
either polling a JetStream consumer (possible, but a queue-drain dressed as a
query) or quietly buffering between polls and calling it a result set. It
belongs with `sse`/`ws` as a *streaming* source — and the `DataSource` trait's
`run(sink, cancel)` covers both: a polling driver is a `run` loop with a sleep,
a streaming driver is a `run` loop with a socket. One trait, two rhythms, no
special case.

**Keep the dependency cost visible.** `rusqlite` is small and `influxdb` is just
`reqwest`, which is already here; `surrealdb` and `async-nats` are not. Put each
behind a cargo feature so an operator who wants SQLite does not compile
SurrealDB:

```toml
[features]
default = ["sqlite", "influxdb"]     # rusqlite is small; influx is just reqwest
sqlite  = ["dep:rusqlite"]
surreal = ["dep:surrealdb"]
nats    = ["dep:async-nats"]
```

So an operator who wants SQLite does not compile SurrealDB, and the zero-
dependency-on-`quant` invariant is untouched either way: none of these is quant
code, and the console still cannot open the catalogue or the auth database.

### Commands

`command::ALL` is already the single source of truth for `:` dispatch,
`:commands`, and what a key binding may name. A `commands()` hook registering
there gets all three at once, and a binding's action string already carries
arguments, so a plugin command is bindable the day it exists.

Open question to settle before building: may a scripted command do what a
*listener* can (notify / write-with-confirm), or strictly less? Recommendation:
the same ceiling, since the confirm already exists and a second ceiling is a
second thing to get wrong.

## Plugin configuration

Each plugin reads its own file from the console's config directory, under the
same contract as `settings.json`, `theme.json`, `sources.json` and
`keybindings.json`: **read if present, defaults if not, malformed warns rather
than refusing to start, and seeded on first run.**

```
~/.config/quant/console/
  settings.json  theme.json  sources.json  keybindings.json   # the console's
  plugins/
    influx.json        # one per plugin, named for it
    orderbook.json
```

Seeding goes through `config::ensure`, which already exists and already holds
the rule that there is ONE seeding routine rather than one per module. A plugin
supplies its path and its default text; `config::all()` becomes the built-in
four PLUS whatever the registry contributes, instead of a fixed list. So a
plugin gets a file the operator can open on first run, and cannot invent its own
half of the contract.

**Secrets do not go in it.** A SurrealDB password, an InfluxDB token and NATS
credentials are exactly what these files would otherwise hold, sitting in a
user config directory at whatever mode the umask gave them. The rule:

- a config value may NAME an environment variable — `token = "$QUANT_INFLUX_TOKEN"` —
  and the loader resolves it,
- an unresolved `$VAR` is a *visible* error on that source (`failed`, with the
  variable named), never an empty string quietly used as a password,
- a plugin that wants a literal secret in the file gets it written `0600` on
  Unix, and the status line says the file is holding a credential.

The engine already reads `QUANT_INFLUXDB_TOKEN` from the environment; a console
plugin pointing at the same variable means one credential, configured once.

## Build order

1. `DataSource` trait + registry keyed on `sources.json`'s `kind`, and the
   supervisor: spawn, bounded sink, drain-on-tick, backoff, cancel.
2. The `sources` widget and `:sources` — states, last error, rates. Built with
   the supervisor, not after it: an unobservable service is the thing to avoid.
3. `sse` and `ws` sources (the mock already serves SSE with deliberately
   malformed frames — the consumer tests are half-written).
4. `sqlite` and `influxdb` (cheap deps), then `surrealdb` and `nats` behind
   features.
5. `plugin.toml` discovery, wrapping today's `widgets/*.rhai` as the degenerate
   case.
6. Per-plugin config through `config::ensure`, with `$VAR` resolution.
7. `commands()`, then `:plugins` — list, trust, reload, and *why a plugin did
   not load*.

## What this does not do

No dynamic linking, no WASM, no plugin ABI. Rust plugins are **compiled in** —
a type implementing `DataSource`, registered by kind. A `.so` in a config
directory is arbitrary code with none of invariant 2's ceiling, and versioning a
Rust ABI across releases is a job in itself. "Easy to write a plugin" is served
by the trait being small and the supervisor doing the hard part: an author
writes `describe` and `run`, and gets retries, backoff, cancellation,
backpressure and a status row for free.

Scripts keep the jobs they are good at — widgets and listeners, pure and
per-frame. They are not asked to hold a socket for a week.
