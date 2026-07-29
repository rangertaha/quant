# A task and service manager for the console

**Status: steps 1–3 BUILT (`src/node/manager.rs`); the rest is design, and still
live.** Spawning, the state machine, backoff, cancellation, JSONL framing and
fan-in onto the bus all exist and are tested — `cargo run -- --dev` runs
`services/gen.py` and draws its points in a pane. Everything below about the DAG
(`After`/`Pipe`), groups and parallelism, stash/enqueue, custom command and
action registration, and the `tasks`/`task-log` views is unbuilt.

Two deliberate departures from this document, both recorded where they happen:
the manager reads the built `node::registry` (one file per node under
`<config>/console/nodes/`) rather than the richer `services/<name>.toml` shape
described below, which stays the target for the DAG steps; and open question 3
is answered — the console KILLS its nodes on exit, having said so.
`docs/planning/console-plugins.md` assumes this document's process supervision,
its DAG and its JSONL framing rather than restating them, and adds the fourth
participant it does not cover — the data model on the wire, the registry, and
the config UI generated from a node's own manifest. Read them together; where
they overlap, the split is:

| This document owns | `console-plugins.md` owns |
|---|---|
| spawning, pipes, backoff, cancellation, the state machine | what travels through those pipes |
| the DAG: `After` ordering and `Pipe` streaming | topics, retained series, the projection to rows |
| groups, parallelism, stash/enqueue, log capture | the manifest, the registry, the generated form |
| `services/<name>.toml` — how a node is declared to the console | the node's own schema — what it declares about itself |

A subsystem that runs **scripts and long-lived services**, in any language,
wired to each other and to the console by events. Tasks read events on stdin and
write events on stdout; the manager fans them out, fans them in, and chains them
into a DAG. It has its own view, and a task can register commands and row
actions of its own.

Written to be built incrementally — every step below leaves the crate green.

## Why this is not "port pueue"

[pueue](https://github.com/nukesor/pueue) is the right thing to read first. Its
task state machine, its group/parallelism model, and its log handling are all
solved problems we should not re-solve badly. But it is worth being precise
about what it is, because copying its *shape* would import a boundary we do not
need:

| pueue | this |
|---|---|
| A **daemon** plus a **client**, talking over a unix socket | An in-process subsystem of a TUI that is already running |
| Tasks are shell commands, queued and run to completion | Tasks are that AND long-lived services that stream |
| Dependencies are ordering (`--after`) | Ordering **and** streaming — stdout of one is stdin of the next |
| Output is captured to a log file and read back | Output is **events**, framed and put on the bus as they arrive |
| Its own CLI is the interface | A pane in the console, plus commands the tasks themselves register |

So: take the **design**, not the process architecture. Specifically worth
lifting, in descending order of value:

1. **The task state machine.** `Queued / Stashed / Running / Paused / Done{ok,
   failed, killed}` with explicit transitions. Ours needs `Restarting` too, for
   services — see below.
2. **Groups with a parallelism limit.** A group is a named lane with "at most N
   running". This is the right primitive for "don't run six backfills at once"
   and we would otherwise invent something worse.
3. **Stash / enqueue as distinct from pause / resume.** pueue separates "not
   eligible to start" from "started and suspended", and conflating them is a
   known trap.
4. **Log capture to disk, streamed to the client.** Even with events on a bus,
   a task's raw stdout/stderr has to land somewhere an operator can `less`.

> **Licence check before any code is copied.** Taking source rather than design
> has licensing consequences for this repository, and I have not verified
> pueue's licence — do that first, and record the finding here. The plan below
> assumes we take the design and write the code, which needs no such check; if
> we do vendor code, it needs an entry in a `THIRD-PARTY` file and the licence
> text carried with it.

## What the console has, and what it had

Most of the hard parts either exist or have been designed once already. This is
the strongest argument for building here rather than importing a daemon.

**Still in the tree:**

- **`console::middleware`** — a `Stack` folded over every published action
  event, where a layer may observe or swallow. This is the fan-out seam,
  already built and already carrying one layer (the JSONL `FileSink`).
- **`console::action`** — row actions merged from `actions.toml` and a pane's
  own config, each emitting a named event. This is where a task's custom actions
  plug in with no new mechanism.
- **`console::table::Table`** — one cell per column, unique row keys, enforced by
  constructors. A task's event stream becomes rows through the same type every
  producer uses.
- **`console::grid::Grid`** — cursor, filters, highlights, alerts, search,
  column order, windowing. The `tasks` view below inherits all of it by handing
  the grid a `Table`.
- **`console::command`** — a static table with descriptions in `commands.toml`.
  A task's custom commands register here.
- **`console::activity`** — a per-producer ring of timestamped lines. It exists
  because a single `state` value overwrites its own history, which is precisely
  the problem a restarting service creates.

**Deleted, and worth reading in the history rather than rewriting from
scratch** (`docs/architecture.md` §3): `console::source::Supervisor` owned the
state machine this plan adapts — `Starting / Running / Lagging / Retrying /
Failed / Stopped`, consecutive-failure counting that resets on success,
exponential backoff with a cap, cancellation via a `watch` channel, and a bounded
sink that counts drops rather than blocking. Its header stated the rule this
manager needs verbatim: *"the supervisor stays a mirror — it drains events and
updates rows and state, it never awaits."* The code went with the data layer it
belonged to; the design is still the right one, and `console-plugins.md` §7 lists
that state machine and its backoff among the things to keep unchanged.

**The task manager is a generalisation of that supervisor**: from "a driver that
produces rows" to "a process that produces events". That framing is the plan's
spine, and it is why this is weeks of work rather than months.

## The invariants any design must keep

1. **Zero dependency on `quant`.** The console's whole point, and a Cargo fact
   rather than a review promise: 185 dependencies against the engine's 604, and
   none of DataFusion, Arrow, Parquet or SurrealDB. A task manager that reached
   into the engine would put all of it back, and would let a screen-drawing
   routine open the catalogue.
2. **No task reaches the money path.** The ceiling is unchanged and is now stated
   in `console-plugins.md` §12: a task may notify, compute, and reshape its own
   view. It may not place an order, arm a broker, or mint a reserved type. A task
   that wants to is refused at the gate, loudly, not silently ignored — and under
   that document the refusal is an enforcement point on the bus rather than a
   promise in a document.
3. **The manager never awaits on the render thread.** Same rule as the
   supervisor. It drains and mirrors; the work happens in spawned tasks.
4. **Failure is loud.** A task that will not start, a DAG that will not resolve,
   a script whose output is unparseable — all say so on the status line and on
   the health board. Silence is how a dead service looks healthy.
5. **A task's language is its own business.** The contract is a process, a pipe,
   and a line format. Nothing else.
6. **Bounded everywhere.** Queues, logs, retained events, and the per-task row
   window all have limits, and the limits are stated. An unbounded log in a
   process that runs for weeks is a disk-full waiting for a slow week — this
   codebase has found that class four times.

## The model

Two kinds of node, one supervisor, because the difference is real:

```rust
enum Kind {
    /// Runs to completion. Has an exit status. Can be depended on.
    Task,
    /// Runs until stopped. Restarted on failure with backoff. Never "done".
    Service,
}
```

A **Task** is pueue's unit: queued, run, finished, with an exit code that means
something. A **Service** is what the deleted `source::Supervisor` ran (see below, and
`docs/architecture.md` §3): no natural end, and "it exited" is a fault to retry
rather than a result. Conflating them
is why a service manager that only understands tasks reports every restart as a
failure, and why a task runner that only understands services never tells you a
backfill finished.

### The DAG

Nodes are tasks or services. Edges are one of two kinds, and the distinction is
the feature:

```rust
enum Edge {
    /// A runs to completion, THEN B may start. pueue's `--after`.
    After,
    /// A's stdout is B's stdin, both running at once. A pipeline.
    Pipe,
}
```

`After` is ordering. `Pipe` is streaming — both processes live at the same time
and events flow through. A chain like

```
   ingest.py ──Pipe──▶ enrich.rs ──Pipe──▶ score.jl ──After──▶ report.sh
```

runs the first three concurrently as a pipeline and the fourth once scoring has
finished. Different languages throughout; the manager neither knows nor cares.

**Cycles are refused at load**, by name, with the cycle printed. A DAG that is
checked only when it runs is one that fails at 3am.

**Fan-out and fan-in are the same edge kind.** Two `Pipe` edges out of one node
means its stdout is copied to both; two into one means both streams are
interleaved into that stdin, each line whole. Line-atomicity is what makes
interleaving safe, and is the reason for the framing below.

## The wire: JSON Lines on stdin and stdout

One event per line, UTF-8, `\n`-terminated:

```json
{"event":"bar.close","at":"2026-07-28T12:00:00Z","source":"ingest","data":{...}}
```

Chosen because it is already this codebase's answer: the middleware `FileSink`
writes JSONL, and a partial line at the tail of a killed process costs one
record rather than the file. It is also the format every language can emit in
three lines and parse in one.

**`console-plugins.md` §3 refines this envelope and is the authority on it.**
Three additions, all of which this document's rules survive unchanged: the first
line a node writes is its **schema** and may be re-sent at any time; every
**inbound** line carries an `id`, so an error can be attached to the pane and the
field that caused it rather than floating in a log; and `schema`, `error` and
`log` are reserved names a node may emit but may not redefine. `at` folds into
the point's `time`.

Rules, each with a reason:

- **stdout is events. stderr is diagnostics.** A task that logs to stdout
  corrupts the stream; one that logs to stderr gets its lines onto the health
  board attributed to it. This is the single most important thing to document
  for task authors.
- **A line that is not JSON is not fatal.** It is counted, the first few are
  reported, and the task keeps running. A script that prints a banner on start
  should not take down a pipeline. The count is visible in the `tasks` view,
  because a silently-discarded majority is how "it works" and "it does nothing"
  look the same.
- **Unknown fields are preserved.** A task in the middle of a pipe must be able
  to pass through what it does not understand.
- **Backpressure is real.** The manager writes to a task's stdin through a
  bounded channel. When it fills, the *producer* is slowed, not dropped —
  unlike the bus's subscriber queues, which drop and count, because there the
  newest rows matter most and here every event may be work.

## How it joins the bus

The console's event seam already exists and this attaches at both ends:

```
  panes / views ──▶ action event ──▶ middleware::Stack
                                          │
                                ┌─────────┴──────────┐
                                ▼                    ▼
                          FileSink (today)     TaskManager  ── fan-OUT
                                                     │
                                               [ stdin ] tasks
                                                     │
                                               [ stdout ]
                                                     │
                            the bus ◀── fan-IN ──────┘
```

- **Fan-out** is a `Middleware` layer. It observes every published action event
  and routes it to the tasks that subscribed to that event name. It does not
  swallow: a task consuming an event must not stop a pane seeing it.
- **Fan-in** publishes what arrives on a task's stdout onto the bus, under the
  topic `<node>.<measurement>` — so a pane reads a task's output exactly the way
  it reads anything else's, through `Table`.

The fan-in half used to say "a `DataSource`-shaped service publishing into the
`Snapshot` under `/tasks/<name>`". Both of those types have been deleted, and
having two ingress paths at all was one of the three reasons for the deletion.
`console-plugins.md` §2–§4 owns the replacement; **this document should not
describe a second one.**

The pleasing part is still true in the direction that matters: the fan-OUT half
needs **no new mechanism.** `middleware::Stack` and `action::merge` both shipped.

## Registration: commands and actions

A task declares what it offers in **its own file** — see the configuration
section, which is where the shape lives. On load, the manager registers:

- **Commands** into the command registry, namespaced by the task name, so
  `:backfill run 2026-01-01` reaches the task's own handler. Namespacing is not
  optional — an unqualified name from a third-party task could shadow `:quit`.
- **Row actions** into the same list `actions.toml` feeds, so a task's action
  appears on the `Enter` menu of the grids it declares an interest in.

Both are refused with a message if the name collides or the task is not running,
and both disappear when the task is unloaded. A command that outlives its task
is a key that does nothing.

## The view

`tasks` — a grid, so it inherits the whole contract for free: search, filters,
highlights, alerts, row actions, and whatever config surface the panes have.
(It used to say "the config editor"; that editor was hand-written per feature and
has been deleted. Its replacement is generated from a manifest —
`console-plugins.md` §5 — which this view gets for free on the same terms as
everything else.)

| Column | |
|---|---|
| NAME | the task or service |
| KIND | task / service |
| STATE | queued, running, done, failed, restarting… |
| GROUP | the parallelism lane |
| UP / RAN | uptime for a service, duration for a task |
| IN / OUT | events consumed and produced |
| BAD | unparseable lines — the number that tells "working" from "silent" |

Row actions: start, stop, restart, pause, stash, enqueue, kill, follow-log. All
of them go through the action seam, so they are the same mechanism a task's own
custom actions use — the view gets no privileged path.

A second view, `task-log`, follows one task's stdout/stderr as rows.

## Configuration — a directory, one file per service

`<config>/services/`, **one TOML file per service**, rather than a list inside a
single file. A service is a unit an operator adds, edits, copies between
machines and deletes; a directory makes each of those one file operation, and it
makes "which services do I have" an `ls`. It also removes the merge conflict a
shared list creates the moment two things write it.

The name is the FILE STEM, not a field. `services/ingest.toml` is `ingest`.
Duplicate names are impossible because filenames are, and a service cannot be
renamed in a way that leaves its file disagreeing with its identity. That stem is
also the node's **identity** in the registry — see `console-plugins.md` §5, where
the split between identity, incarnation and manifest is what stops a service on
its fourth retry appearing four times.

`services/` in this repository is the reference shape: `gen.toml` and `news.toml`
sit beside the scripts they declare, with `services/README.md` documenting the
stdio contract those scripts hold to.

```toml
# <config>/services/ingest.toml

kind    = "service"                 # or "task"
cmd     = ["python3", "ingest.py"]
cwd     = "~/strategies"
group   = "ingest"                  # parallelism lane
on      = ["bar.close"]             # action events routed to its stdin
pipe_to = ["enrich"]                # Pipe edges, by file stem
after   = []                        # After edges
env     = { LOG_LEVEL = "info" }
env_from = ["QUANT_API_KEY"]        # read from the environment, never stored

# Custom ACTIONS this service offers. Each becomes a row action on the grids it
# names and a `:` command, and choosing one writes a line to the service's STDIN.
[[action]]
id     = "backfill"
label  = "Backfill from here"
grids  = ["bars"]                   # where the row action appears
command = "backfill"                # `:ingest backfill <args>`
```

This directory follows the same contract as `config::all`'s files — read if
present, defaults if not, a malformed one warns rather than refusing to start —
with one addition it needs and they do not: **a bad file names itself**. With a
single list, a parse error is "tasks.toml line 40"; with a directory it is
"services/ingest.toml", which is the thing to open.

An empty or absent directory means no services, which is the default and needs
no template. `config::ensure` seeds nothing here today and should not until the
manager exists: a config file describing a subsystem that is not there is worse
than no file, because an operator will fill it in and wonder why nothing happens.
That is the same reasoning that stopped `sources.toml` being seeded as an empty
list when its data layer was deleted. When the manager lands, one commented-out
`services/example.toml` is worth seeding so there is a file to copy rather than a
shape to infer from documentation.

### Custom actions go in on stdin

An action declared in a service's file is the **same mechanism** as
`actions.toml` and a pane's own `actions` key — merged by id, offered on the
`Enter` menu, emitting a named event. What is new is where the event goes: for a
service-declared action, the console writes it to **that service's stdin** as a
JSONL line, rather than only publishing it.

```json
{"event":"backfill","action":"backfill","source":"bars","rows":["2026-01-04"],"at":"..."}
```

So a script declares what it can do, the console offers it on the rows it names,
and choosing it arrives on the script's stdin in the format it already reads.
Nothing else in the chain is new: `action::merge` does the merging,
`middleware::Stack` does the routing, and the pane shows it because every grid
already shows the merged action list.

Two rules this needs:

- **A service's actions exist only while it is running.** An action whose
  process is gone is a menu entry that does nothing, which is the failure the
  action seam's own doc calls out. They are withdrawn on stop and restored on
  start.
- **The id is namespaced by the service.** Two services offering `run` must not
  collide, and an unqualified id from a third-party service must not shadow a
  built-in.

## Build order

Each step ships something usable and leaves the suite green.

1. **`Proc`: one supervised process.** Spawn, capture stdout/stderr, feed stdin,
   cancel, exit status. No DAG, no events — just the process half, tested with
   `sh -c`. This is where pueue's state machine gets adapted.
2. **JSONL framing.** stdout → `Event`, with the not-JSON counting rule and its
   test. Now a task can *produce*.
3. **Fan-in.** Publish onto the bus under the task's own topic; add the `tasks`
   view as a plain grid. Visible progress, and that view is the debugging surface
   for everything after. This step depends on `console-plugins.md` steps 1–2 (the
   point model and the bus) existing first — it used to publish into a `Snapshot`
   that has since been deleted.
4. **Fan-out.** The `Middleware` layer routing action events to stdin. Now a
   task can *consume*, and round-trip is testable end to end.
5. **Groups and parallelism.** The lane limit, queue, stash/enqueue.
6. **`After` edges.** Ordering, cycle refusal at load.
7. **`Pipe` edges.** Streaming, fan-out/fan-in of pipes, backpressure.
8. **Registration.** Custom commands, then custom row actions — the actions
   declared in each service's own file, delivered to that service's stdin.
9. **`task-log` view** and log-to-disk with rotation.

Steps 1–4 are the useful minimum: a script in any language that reacts to console
events and whose output is a grid.

## Where the code lives

**Recommendation: a new crate, `quant-tasks`, with the view in `tui/`.**

The core — process supervision, framing, the DAG — has no business knowing about
ratatui, and the engine may want it later. The console depends on it; the view
and its config live in `tui/` where the drawing does. This keeps `tui`'s
dependency count honest (185 against the engine's 604 is a stated property worth
protecting) since the new crate needs only `tokio` and `serde`, both already
present.

The alternative — a module inside `tui/console/` — is less work now and harder
to reuse later. Worth taking only if we are confident the engine will never want
it.

## What this does not do

- **No remote execution.** Tasks run on this host, as this user. A scheduler
  that reaches other machines is a different product with a different threat
  model.
- **No shell.** `cmd` is an argv array, not a string. Nothing here builds a
  command line out of operator input.
- **No money path**, per invariant 2. A task can compute a signal; it cannot
  place an order.
- **Not a cron.** Time-triggered runs are an obvious follow-on, deliberately out
  of scope until the event-triggered path is solid.
- **No dynamic loading.** Tasks are processes, not `dlopen`. This is the same
  boundary `console-plugins.md` §12 draws — no dynamic linking, no WASM, no ABI —
  for the same reason.

## Open questions

1. **Licence for any vendored pueue code** — must be settled before step 1 if we
   copy rather than write.
2. **Does the engine want this too?** It decides crate-vs-module above, and it is
   the one question worth asking before writing code rather than after.
3. **What happens to a running DAG when the console exits?** Options: kill
   everything (simple, surprising), detach services (needs re-attach on start),
   or refuse to exit with tasks running (annoying). pueue's answer is a daemon,
   which we have ruled out. I would start with "kill, after saying so" and
   revisit.
4. ~~**Event schema.**~~ **Answered.** `{event, at, source, data}` was a guess,
   and the guess said it should match the engine's rather than invent a second
   one. `console-plugins.md` §4 does exactly that: every `data` payload is an
   InfluxDB-shaped point — measurement, tags, fields, time — because the kernel
   already orchestrates plugins over one InfluxDB Event. The `at` field folds
   into the point's `time`. Two consequences land back here: a task's rows get
   their identity from the series key rather than from something invented, and
   `decimal` is carried as a string with a declared scale so a price is never an
   f64. The open half is now `console-plugins.md`'s own question 3.
