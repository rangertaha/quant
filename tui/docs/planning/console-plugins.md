# Console plugins: one bus, one point model, self-describing services

**Status: BUILT, through §6.** The point model, the wire, the bus, the registry,
the manager, the generated config UI and the projection of a topic into a view
all exist — `node::{point,wire,bus,schema,registry,manager}` and
`console::widget::{feed,form,config}`. What remains design is the rest: §7's
retry/backoff notes beyond what `manager` implements, and anything below §6 that
is not named here. Three questions at the end are open on purpose and are marked
as such rather than quietly guessed at.

Two decisions this document did not settle, made while building and recorded
where they happen: the config UI reads a node's identity from the registry FILE
and its answers from a SQLite store (`widget::store`'s `node` table), and the
views a pane may choose are DERIVED from the manifest by `Schema::views` rather
than offered as a fixed list.

This supersedes the data-source half of `plugin-framework.md` — the `DataSource`
trait, the driver-per-kind registry and the cargo features that guard each
driver's dependency all go away — and it is the fourth participant
`task-manager.md` does not yet cover. That document's process supervision, its
DAG and its JSONL framing are assumed here, not restated.

---

## 1. What was wrong with what existed

**This section describes the console as it stood *before* the data layer was
deleted** (`fc57b33`, "console: delete the data layer, keep the window manager",
following `a3e6728`). None of the code named below is in the tree any more. It is
kept in the present because it is the motivating argument for everything after
it: the design in §2 onwards is an answer to these three costs, and a reader who
cannot see what was being paid for cannot judge whether the answer is worth it.

The console had three extension points that were designed separately and cost
three times what one would.

**A widget kind conflated three things.** `kind` named where rows came from,
what shape they had, and how they were drawn — so every new data feed cost a
Rust type, and every such type had to re-inherit the grid contract by hand. That
is why `Widget` had 22 methods of which 19 were defaults, and why the doc comment
on each default was a list of what broke when one widget forgot it: the mouse
dead over three panes, a search buffer eaten by the app's key leaders, a widget
reporting `edit` mode with no config to draw. Every widget in the tree was the
same shape, which is why the deletion could take all of them and the trait
together in one commit rather than one at a time.

**There were two ingress paths that did the same job.** `fetch.rs` polled routes
into a `Snapshot`; `source::Supervisor` ran drivers that produced rows. A widget
declared `DataKey::Route` or `DataKey::Source` and the console kept two maps
that had to never share a key space. One of the two was redundant.

**The config editor was written by hand, per feature.** `config_modal.rs` was
~3,400 lines of tabs — SOURCE, FILTERS, ALERTS, ACTIONS, KEYMAP — each knowing
the shape of what it edited. A new kind of configurable thing cost a new tab.

Underneath all three was one missing idea: **nothing declared itself.** The
console knew what a source could do because a Rust author had written it down in
the console.

### The consequence: every new feed was a recompile

That was the practical cost, and it is the argument for the whole design. Adding
a data feed meant editing `build`/`catalog`, writing a widget type, possibly
adding a config tab, adding a cargo feature for its driver's dependency — and
shipping a new binary. Everyone who wanted that feed waited for a release.

Under this design a feed is **a file and a process**. The console does not
change, does not recompile, and does not need to know the feed exists: the node
declares itself, the registry picks it up, the config UI is generated from the
declaration. `services/gen.py` and `services/news.py` already work this way and
neither is compiled into anything.

That is also what makes it scale — not throughput, *reach*. Ten feeds written by
four people in three languages, added and removed while the console is running,
none of them able to break the console's build or its dependency tree.

---

## 2. The model

One bus. Everything on it is a **point**. Everything that produces or consumes
points **declares what it is** before it does either.

```
    ┌──────────────┐   schema + points (stdout)   ┌───────────────┐
    │  service /   │ ───────────────────────────▶ │               │
    │  task        │ ◀─────────────────────────── │      BUS      │
    │  (a process) │   commands + events (stdin)  │  topics with  │
    └──────────────┘                              │  retained     │
                                                  │  series       │
    ┌──────────────┐   subscribe / emit           │               │
    │   widget     │ ◀──────────────────────────▶ │               │
    │  (a view)    │                              └───────┬───────┘
    └──────────────┘                                      │
                                                   middleware::Stack
                                                  (observe / swallow / audit)
```

**Nodes.** One node type with a termination policy, not two shapes with parallel
plumbing. A **task** and a **service** both stream in and out; the only
difference is what exiting *means* — for a task it is the result, for a service
it is a fault to retry. Everything else — spawn, pipes, framing, backoff,
cancellation, the state machine, the widget that shows them — is shared.

That matters for the widget layer specifically: **a pane does not care which
kind it is bound to.** It subscribes to a topic; the node behind it may run for
a week or for four seconds.

It also creates one obligation. A pane fed by a *completed* task holds real data
that has stopped being live, which on screen looks exactly like a wedged
service. `source::Supervisor`'s `State` existed for precisely this reason — that
is the evidence the rule is load-bearing rather than tidiness, and it carries
over unchanged even though the supervisor itself is gone: **`stopped` and
`running but quiet` must never render alike.**

### The console is a node

**Decided.** Not a privileged host with a parallel path beside the registry —
one kind of entry, not two. The console declares a schema, registers under a
name, answers health checks, emits points and accepts actions, exactly as a
plugin does. A pane subscribing to `console.perf` is doing the ordinary thing,
and the config UI that edits console settings is the *same generated form* that
edits a plugin's — there is no hand-written settings screen to keep in step.

What is shared is the **contract**. What necessarily differs is the
**transport**, and the difference has to be written down or it will be
rediscovered as a bug:

- **In-process, not stdio.** The console cannot be a subprocess of itself. Its
  schema and its points go straight onto the bus. This is also the answer to the
  objection that motivated the question: with no pipe, the perf numbers are not
  a frame stale, and the perf pane is not measuring a loop that contains its own
  measurement pipe.
- **Restart policy `none` — a policy value, not an `if name == "console"`.**
  Every node already carries a termination policy; the console's says exiting is
  the application exiting. Supervisor `stop` on it is not a refusal, it is the
  same path as `:q`. Expressing this as policy is what keeps the registry from
  growing a special case that every later reader has to remember.
- **One incarnation per process.** identity/incarnation/manifest still applies;
  the console simply never re-incarnates. Nothing is special-cased to achieve
  that.

Three sharp edges follow, and two of them are cheap:

1. **Name collision.** An operator installs a plugin called `console` and it
   would upsert over the host's entry. This needs no new rule — "registration
   happens once" (§5) already makes a second `console` a duplicate-name error,
   *provided the console registers before any node is spawned*. So it must, and
   that ordering is worth stating: registry, then the console's own entry, then
   spawn. A pane can therefore resolve `console` on the very first frame, which
   retires a class of empty-on-first-draw bugs rather than creating one.
2. **Publishing an action is publishing a control path.** Anything that can
   address a node's actions can invoke the console's. There is no auth model
   here and deliberately so, but that is a reason to choose *what* the console
   publishes rather than to publish everything it can do: idempotent,
   UI-scoped actions (`perf reset`, `theme set`) yes; `quit` no. Quitting stays
   a key and a command — reachable by the operator, not addressable over the
   bus.
3. **Reentrancy — raised here, resolved in §9.** The console publishes from
   inside its render loop, so a publish that can block is a console that can
   freeze while reporting itself healthy. Requiring "non-blocking, always"
   collided with the inherited rule that lifecycle and health notes are **never
   dropped** — losing a "failed" leaves a dead component reading healthy — and
   one queue cannot satisfy both.

   **The answer was to delete the queues.** §9 "There is no fan-out" makes the
   bus shared state on a global refresh rate: there is nothing to block on and
   nothing to drop, so the host's publish is safe by construction rather than by
   a carve-out somebody has to remember.

One consequence worth taking as a benefit: `settings.toml` (`mod_key`,
`slide_ms`) becomes the console node's stored config against its own declared
params, edited by the generated form like anything else. The bespoke settings
path retires with the bespoke config editor.

---

## 3. The wire

Two pipes and a line format. Nothing else. A node's language is its own
business.

### stdout — the node speaks

One JSON object per line, flushed. The **first line is the schema**, and it may
be re-sent at any time.

```json
{"event":"schema","source":"gen","data":{
  "version":  1,
  "measurement":"quote",
  "tags":   [{"id":"symbol"},{"id":"venue"},{"id":"class"}],
  "fields": [{"id":"last","type":"decimal","scale":2,"unit":"USD","visible":true},
             {"id":"bid", "type":"decimal","scale":2},
             {"id":"size","type":"float"}],
  "params": [{"id":"venue","type":"enum","of":["XCME","XNAS"],"default":"XCME"},
             {"id":"query","type":"query","lang":"sql"}],
  "actions":[{"id":"resubscribe","label":"Resubscribe","params":[],"confirm":false}],
  "retain": {"mode":"last","series_max":2000}
}}
```

```json
{"event":"quote","source":"gen","data":{
  "measurement":"quote",
  "tags":{"symbol":"BTC-USD","venue":"XCME","class":"crypto"},
  "fields":{"last":"64101.85","bid":"64100.00","size":0.5},
  "time":1785283200000000000}}
```

```json
{"event":"error","source":"gen","ref":"01J8…",
 "data":{"code":"invalid_params","message":"unknown venue \"kracken\"","path":"params.venue"}}
```

### stdin — the console speaks

Every inbound line carries an **`id`**.

```json
{"id":"01J8…","event":"config.set","data":{"venue":"XNAS"}}
{"id":"01J8…","event":"action.resubscribe","data":{"rows":[{"symbol":"BTC-USD","venue":"XCME"}]}}
{"id":"01J8…","event":"bar.close","data":{…}}
```

The `id` is what makes "otherwise it returns an error" usable. Without it an
error is a floating log line; with it the console attaches the error **to the
pane and the field that caused it**. This is request/response over a stream, and
the shape to take is JSON-RPC's error object — `{code, message, data}` — because
LSP and MCP both use exactly it for exactly this, and it means every node's
errors render uniformly without the console knowing anything about the node.

Rows in an action payload are identified by their **tags**, never by index — see
§4, row identity.

### The reserved names

`schema`, `error` and `log` are reserved. A node may emit them; it may not
redefine what they mean. Nothing may emit into the namespace that guards the
money path — refused at publish, loudly, naming the emitter. `plugin-framework`
invariant 2 has been a promise up to now; on an open bus it has to be an
enforcement point, because otherwise a task declares an action that emits
`order.place` and something honours it.

### Ownership of a topic

A topic is `<node>.<measurement>`. Two nodes emitting the same measurement
cannot collide, and "who produced this row" is answerable from the topic alone
rather than from a field someone remembered to set.

---

## 4. The data: one point model, the engine's

Every `data` payload is an InfluxDB-shaped point — measurement, tags, fields,
time. Not a new idea and deliberately not ours: the kernel already orchestrates
plugins over one InfluxDB Event, and `task-manager.md`'s own open question 4
says the event schema is a guess that *"should match [the engine's] rather than
invent a second one — that is exactly the 'one truth in two places' shape this
codebase keeps paying for."*

Adopting it settles four things that were otherwise per-widget decisions.

**Typing and alignment stop being guesses.** Tags are strings; fields are typed.
The grid aligns tags left and numeric fields right without a widget deciding.
More importantly it makes structural what `architecture.md` currently defends by
convention — *"rules compare values, not renderings"*. A field arrives **as a
number**; nothing has to parse `+2.10%` back into one. `GridCell::valued`
becomes a legacy path rather than the load-bearing one.

**Row identity is derived, not invented.** The series key — measurement plus
sorted tags — *is* the stable row key. This retires the largest bug class in
this codebase's own notes: *"the cursor is a row, not a position"*, and *"a
record with no `id` keyed every such row the same, and two of them were one row
as far as the grid could tell."* Nobody invents a key again, and `Table`'s
uniqueness invariant is satisfied by construction.

**Replace-versus-append becomes a reading, not a config guess.** Last-point-per-
series is the tabular view; a time range is the windowed view. Same stream, two
readings — which is what `Batch::Replace`/`Append` was reaching for without a
principled name. It is declared per topic in `retain` and overridable per pane.

**Which views are on offer is derivable.** Not declared by the node:

| The schema has | The console can offer |
|---|---|
| anything | `grid`, `json` |
| a numeric field + `time` | `sparkline`, `bars` |
| exactly one numeric field | `gauge` |
| two tags + one numeric field | `heatmap` |
| a `json` field | `text`, detail |

So a pane cannot be set to a chart for data that has no numbers in it, and a
node does not have to know what a view is.

### The two type vocabularies, both closed

Kept separate because a **field** is a value the grid renders and compares,
while a **param** is an input the form collects. They overlap and are not the
same list.

```
field:  text · integer · float · decimal · bool · timestamp · duration · enum · json
param:  text · integer · float · decimal · bool · duration · enum · multi-enum
        · list · secret · query · ref
```

Closed on purpose. Write it as a small **profile of JSON Schema** — familiar
vocabulary, fixed subset — because an open schema language guarantees a node
will eventually hand the form renderer something it cannot draw.

### Money is not an f64

The InfluxDB field model has f64/i64/bool/string and **no decimal**. Adopting it
naively re-imports the exact defect the engine already carries as backlog task
#36 (`Parquet Decimal128 migration`), where the f64 guard shipped as a stopgap
and the real fix is a breaking schema migration.

So: `decimal` is a declared field type, carried on the wire **as a string with a
declared scale**. The grid compares and sorts it exactly and never rounds for
display. Cheap to decide now; a breaking migration later if it is not.

### Not everything is a time series

Entity records, config blobs and errors are documents. Rather than a second
envelope, a field may be declared `json` and carry the document — the `text`,
`json` and detail views read it, and flat props render as ordinary fields. One
envelope, one registry, one set of renderers.

---

## 5. The registry and the generated config UI

A node's schema, retained on the bus, is its **manifest**. The set of them is
the **registry**. Creating a widget is: pick a node from the registry → the
config module reads its manifest → **it builds the form.** Nothing about that
pane's configuration is written in Rust.

The pane stores only *choices against the manifest*: which fields are visible
and in what order, this pane's params, which actions are enabled, its filters
and alerts.

This is a known shape, and naming it means inheriting its lessons rather than
rediscovering them: **LSP** (server announces capabilities, client builds its UI
from them), **MCP** (`tools/list` with a schema per tool, host renders the
form), **Grafana datasource plugins** (`plugin.json` plus a query editor driven
by it). All three landed on the same three parts — a manifest, a registry, a
generated form.

### Registration happens once

**A node registers exactly once, under a name that is unique.** The name is the
file stem — `services/gen.toml` is `gen` — so duplicates are impossible for the
same reason two files cannot share a path, and a node cannot be renamed in a way
that leaves its file disagreeing with its identity. A second node claiming a
live name is refused at load, by name, and said so on the status line.

Registration is therefore an **upsert keyed by name**, not an append. This is the
distinction that matters:

| | Stable across restarts | Changes |
|---|---|---|
| **Identity** — the name | always | never |
| **Incarnation** — pid, start time, a counter | no | every start |
| **Manifest** — schema, version | usually | when the node reshapes |

A service that dies and restarts is the **same registry entry** with a new
incarnation, not a second entry. Without that split, a service on its fourth
retry appears four times, panes bound to it have to guess which one they meant,
and the health board counts one broken thing as four.

The incarnation is what makes staleness detectable: a reply whose `ref` belongs
to a previous incarnation is discarded rather than shown, because the process
that would have answered it is gone.

### Health is three signals and one verdict

The registry is not just a manifest store — it carries **whether the thing is
alive**, and there is more than one way to not be.

| Signal | Source | Catches |
|---|---|---|
| **Observed** | the manager: process alive, exit status, points/sec, `quiet_for`, dropped | crashed, wedged, silent, lagging |
| **Declared** | the node emits `health` | "my upstream is down" — things only it knows |
| **Probed** | console writes `{"event":"ping","id":…}`, expects a reply within a deadline | alive, not crashed, not talking — deadlocked |

All three fold into the **one** `Health` that already exists — `Ok`,
`Degraded(why)`, `Down(why)`, with `rank()` as the single ordering so "the worst
component" means the same thing everywhere.

Two rules on how they combine:

**Observed beats declared.** A node may say it is fine; if it has exited, it is
not. The existing principle is `source/mod.rs`'s *"saying is not being"* — a
node's own words go to the activity log and to `Degraded` at most. **A node
cannot talk its way into `Ok`.**

**The probe is the only one that catches a wedge.** Process liveness says
nothing about a deadlocked event loop, and data flow says nothing about a topic
that is legitimately quiet at 3am. This is Kubernetes' `livenessProbe` and it
earns its keep for the same reason.

And the trap it brings: **a failed probe must not restart on its own schedule.**
It goes through the existing backoff with its cap and jitter, or a slow node
under load fails a probe, gets restarted, is slower on restart, and the console
has built a restart storm out of a health check.

Health is per **incarnation**, and it resets on restart. Carrying a previous
incarnation's degradation forward would mean a restart could never look better
than what it replaced.

### What each tab becomes

| Tab today | After |
|---|---|
| SOURCE | `params[]`, rendered by the form renderer — including a multi-line box for a `query` param, the one part of the old SOURCE tab worth rebuilding (it was an `edtui` editor; that dependency went with the tab) |
| FIELDS | checkbox list from `tags[] + fields[]`; order and visibility are the pane's |
| ACTIONS | enable/disable from `actions[]`, ids namespaced by node |
| FILTERS / ALERTS | built from the known field list with a **picker**, not typed as text |
| KEYMAP | unchanged; not manifest-driven |

FILTERS and ALERTS are the quiet win. Today a rule is typed and `commit_rule`
validates it against the **live** columns, so a correct rule cannot be written
for an empty pane or a stopped source. With a field list known ahead of any
data, rules are built from a picker and validated at write time, always.

### One schema, three jobs

The same declaration generates the form, validates what the console sends, and
explains what comes back. An error's `path` maps straight to the field that
produced it: `"path":"params.venue"` marks that field red, in place, with the
message. That is LSP's diagnostic model applied to a config form, and it is only
possible because the author wrote the schema once.

### Who validates

Both, and they catch different things.

- **The console validates before writing.** It generated the form from the
  manifest, so most invalid input is *unrepresentable* — an enum is a picker, a
  number is a number field. Fail fast, in the UI, before a byte goes down the
  pipe.
- **The node validates and errors.** It is the authority on its own input, and a
  console built against `version: 1` will eventually write to a node running
  `version: 2`. Its error is authoritative and is always surfaced.

### Configuring a node that is not running

The manifest comes from a live process, but the editor must work when that
process is stopped — otherwise the config of the thing that will not start is
the one config you cannot fix, which is exactly when you need it.

So the manifest is **cached to disk on receipt** (`<config>/registry/<node>.json`)
and the editor reads the cache when the node is down, saying so. Discovery
cache, the same as kubectl's and every MCP host's. Without it the first run is a
chicken and egg.

### Manifest drift

A node restarts at `version: 2` with a field renamed and a param gone. The rule
is the one this codebase already learned with `Grid::unparsed`: **never delete
operator config behind their back.** Unknown keys are kept verbatim, written
back out, and shown in the editor struck through as *"no longer offered by
gen@2"*. A pane whose enabled field vanished reads **degraded**, not blank.

### The manifest is untrusted input

It is a third-party process telling the console what UI to build and what
actions exist. That needs caps on counts and label lengths, control characters
stripped from every label, action ids namespaced by node, and the reserved
namespace of §3 enforced at registration rather than at emit. Cheap to state
now, expensive to retrofit.

---

## 6. What a widget becomes

A subscription and a view. Four methods, and the two that matter are consume and
produce:

```rust
pub trait View {
    fn meta(&self) -> ViewMeta;                      // min size
    fn render(&self, t: &Table) -> Vec<Row>;         // pure
    fn on_key(&mut self, k: Chord) -> Vec<Event>;    // PRODUCE
    fn on_event(&mut self, ev: &Event) {}            // CONSUME, if it keeps state
}
```

And **one** concrete `Pane` — not a trait — owning the binding, the `Grid` and a
`Box<dyn View>`. Everything that is a defaulted trait method today (keys,
clicks, the wheel, the area, mode chrome, `health`, `config_json`, `poll`,
raw-key capture) becomes an inherent method with exactly one implementor. That
retires the whole bug class those defaults document, because a view never gets
the chance to forget one.

A late subscriber is served from the bus's retained series, so a pane opened at
3pm draws immediately instead of waiting for the next event. That is the one
thing the `Snapshot` model got right and it is worth keeping.

A widget emitting an event that another widget consumes is a feature and also a
loop. An event carries a hop count, dropped past a limit, logged once.

### The pane owns its state; the registry is only a lookup

A widget **pulls** from the registry and **keeps its own state, saved with the
app** — in the layout file, where each pane's config already lives.

What the pane owns and persists: the node it is bound to (by **name**), the
topic, which fields are visible and in what order, its params, which actions are
enabled, its filters, alerts, sort and view kind.

What it does *not* own: the manifest. That belongs to the node, and the pane
holds only choices against it.

The consequence is the important part: **a pane's state is independent of its
node's lifecycle.** The node can restart, reshape, fail or vanish; the pane's
saved state survives all four, because the binding is a *name* and not a handle,
a pid or an index. This is what makes §5's drift rule work — the pane already
holds the operator's decisions, so an unrecognised key is something to mark, not
something to lose.

### A missing node is an error on the pane, never a blank one

The console starts, reads its layout, and some of the nodes those panes name are
not there. **Nothing is deleted and nothing is silent.** The pane keeps its
config, stays configurable from the cached manifest, and renders one row saying
what is wrong — and *which* wrong it is, because the fix differs:

| What the registry says | The pane says |
|---|---|
| no such node | `data source "gen" is not configured` |
| configured, not started | `gen: not running` |
| starting, nothing yet | `gen: starting` |
| ran and completed (a task) | `gen: finished — data is not live` |
| registered, running, quiet | the data, with `quiet for 4m` in the title |

The same fact reaches the health board, so a wall of panes reading "not running"
has one line above it saying why. A blank pane is the failure this whole design
exists to avoid: it is indistinguishable from a node that is working and has
nothing to say.

The rows a completed task left behind are **kept**, not cleared — they are real
data — but the pane must say they have stopped being live. That is §2's
obligation, and this is where it is discharged.

### Many panes, one node

Several panes subscribe to the same topic and read it differently: the same
`quote` feed as a grid, as bars, as a gauge on one instrument, as a filtered
grid of one venue. **The node is not duplicated and neither is its work** — one
process, one subscription, one materialised table, N views over it.

That is a feature, and it is also the performance argument in §9: because fan-out
is the normal case rather than the exception, the projection from points to rows
has to happen **once at the bus**, not once per pane per frame. A design that
projects per pane makes the second view of a feed cost as much as the first.

What stays per pane is only what is genuinely the operator's: visible fields and
their order, filters, sort, cursor, alerts, and the view itself.

---

## 7. What this retires

The left column is the pre-deletion tree (see §1); the deletion removed it
without building the right column, so this is still the list of what has to come
back in a different shape, not a list of work already done.

| Before (`fc57b33`) | After |
|---|---|
| `fetch.rs` `Fetcher` + `Snapshot` (two maps) | one bus with retained series |
| `DataKey::Route` \| `DataKey::Source` | a topic subscription |
| `Request` — 16 variants the app interprets | named events with payloads |
| `Widget` — 22 methods, 19 defaulted | `View` (4) + one `Pane` struct |
| `source::DataSource` + `http`/`surreal`/`sqlite` drivers | nodes, supervised by the task manager |
| `rusqlite` and the `sqlite` cargo feature | a stdlib Python node; the dependency leaves the tree |
| `config_modal.rs` hand-written tabs (~3,400 lines) | one form renderer over a manifest |
| `widget::build` / `widget::catalog` | a view registry: grid, bars, text, gauge, json |

The line count does not necessarily fall — a generic form renderer is not
obviously smaller than the tabs it replaces. **The win is that a new node costs
zero UI code**, which is the thing that was never true before.

Kept unchanged, because they are already right: `middleware::Stack` (the audit
and fan-out seam), `action::merge` (merge by id, the widget's own winning),
`table::Table` (one cell per column, unique keys), `command::ALL`, and the
supervisor's state machine and backoff.

---

## 8. Rules for node authors

Three, and each is here because the silent version is worse.

**Tags are low cardinality. Always.** This is InfluxDB's classic failure mode
and a TUI inherits it harder: an order id or a timestamp in a tag is unbounded
series → unbounded rows → unbounded memory in a process that runs for weeks. Ids
go in **fields**, never tags. This deserves the same billing `task-manager.md`
gives to "stdout is events, stderr is diagnostics".

**A field's type is stable.** A field that is an integer in one point and a
string in the next is InfluxDB's other long-standing pain, and it is exactly the
bug the deleted mock's contract test caught: `position` was a `Decimal`,
serialised as a *string*, the widget read it as a number, and every row rendered
`—`. The declared type is authoritative; a conflicting point is rejected and
reported, never silently mixed into a column.

**stdout is points, stderr is diagnostics.** A node that logs to stdout corrupts
the stream. A line that is not JSON is *not fatal* — counted, first few
reported, node keeps running — because a script printing a banner on start
should not take down a pipeline. The count is visible, because a silently
discarded majority is how "working" and "doing nothing" look identical.

`services/gen.py` and `services/news.py` are the reference implementations of
the producing side: standard library only, seeded, and they print their seed.

---

## 9. Performance: where this goes wrong

Two bottlenecks are real and one mechanism fixes both. The rest are named so
nobody spends time on them.

### The two that matter

**Redraw amplification.** If a published point can trigger a redraw, a 5,000
points/second feed is 5,000 tile-tree walks per second, each calling every
pane's `render`. This is the failure mode that makes a TUI unusable, and it is
not hypothetical — it is why `fetch.rs` drained on a tick rather than on arrival,
and why `perf.rs` counts "redrawn unchanged" at all. That counter survived the
deletion, so the evidence will still be there the first time a node publishes.

**The rule: the bus never triggers a redraw.** It accepts points and updates
state; the run loop drains on its own cadence and draws at most one frame,
only if something changed. A node's rate then affects CPU spent parsing and
nothing else — the draw cost is bounded by the frame rate, not by the feed.

**Per-frame re-projection.** This is the bigger one, and it is the trap the old
data layer fell into rather than a hypothetical: every grid-backed widget rebuilt
its columns and rows from the snapshot on *every frame*, in `grid_data`. That was
fine for a route returning 40 rows and would be ruinous for 2,000 retained series
across six panes at 60fps — roughly 720,000 row constructions per second before
anything is drawn. A replacement that reprojects per frame reintroduces it at a
scale the old one never reached.

**The fix is §6's fan-out.** The bus materialises **one `Table` per topic**,
updated incrementally as points arrive, and carries a **version counter**. A
pane re-projects only when the topic's version changed or its own config did;
otherwise it renders what it already has. So the second, third and fourth view
of a feed are nearly free, which is exactly the case the design says is normal.

### There is no fan-out. There is shared state and a global refresh rate

**Decided.** The word "fan-out" above is a leftover from a queue-per-subscriber
design that is not what this should be. A console does not need every point
delivered to every reader; it needs to draw what is currently true, on a clock.
So:

- **The bus is state, not a set of channels.** Publishing is: take the lock,
  update the series, bump the sequence. `O(1)` in the number of readers. A
  queue-per-subscriber design pays `O(readers)` per point *and* keeps N copies
  of the data — and pays it hardest in the case §6 calls normal, many panes on
  one node.
- **The clock is the only thing that triggers a redraw.** One `refresh_ms` for
  the whole console. Redraw amplification stops being a rule to be careful
  about and becomes unrepresentable: a 5,000/s feed cannot cause 5,000 redraws
  when nothing but the tick can cause one. It also gives the operator a real
  number — the console's CPU cost is bounded by the refresh rate regardless of
  what any node does, which is a promise that can actually be kept.
- **The publish/drop collision (§2) dissolves rather than being solved.** There
  are no subscriber queues, so there is nothing to drop and nothing to block on.
  The host publishing from inside its own render loop is safe by construction,
  and health notes are not "never dropped" by a carve-out but because they are
  state that gets overwritten, not messages that get queued.

**What this costs, stated plainly:** intermediate values. Between two ticks a
series that changed forty times shows the last. For a price grid that is not a
loss, it is the correct reading. For two cases it *is* a loss — an **alert** on
a threshold crossed and reverted inside one tick, and an **append-only feed**
(news, logs, trades) where every row is the point and "the latest" means
nothing.

So the state is not last-value-only. It is **one bounded ring per series, with a
sequence, and readers hold a cursor**:

| `retain` | the ring | the reading |
|---|---|---|
| `last` | 1 per series | the tabular view — last value wins |
| `window` | N per series | the windowed view — charts, logs, alerts |

A reader ticks, walks from its cursor to the head, and sees **every point still
in the ring** — no per-reader queue, no copies. A reader that falls further
behind than the ring loses the oldest, and *knows it did*, because its cursor is
behind the ring's start. That is strictly better than a queue silently dropping:
it can say "480 points were lost" instead of quietly showing less than happened.

This is the log-with-offsets shape (journald, Kafka), not the queue-fanout
shape. Latency to display is up to one tick, which at 100ms is not a cost worth
avoiding for a console an operator is reading.

The "draw only if something changed" rule survives and still earns
`perf.rs`'s wasted-redraw counter: the tick checks sequences, and a tick where
no topic moved draws nothing.

### Smaller, with the mitigation

| Cost | At what scale | Mitigation |
|---|---|---|
| `serde_json` parse per point | ~1–2µs each; irrelevant below ~50k/s | line protocol as an optional encoding for hot topics — same model, no JSON |
| Series-key hashing per point | a string map hashed per point | **intern** the key on first sight → `u64`; tag sets repeat almost always |
| Sorting a grid | 2,000 rows re-sorted per change | keep a sorted index, rebuild on version or sort-key change, not per frame |
| Filters and alerts | evaluated per row | on data change, not per frame; over changed series where tracked |
| Writing a node's stdin | must never block the render thread | bounded channel, the manager's existing "never awaits" rule |
| Subprocess count | 10–20 processes, 2–3 pipes each | not a bottleneck; pueue runs far more |
| Terminal diff | bounded by terminal size | not a bottleneck, ever |

### Memory

Last-value at 2,000 series is a few hundred kilobytes per topic; a 5,000-point
window is comparable. Neither is a problem. **The problem is cardinality** — §8's
rule — because an unbounded tag turns a bounded number into an unbounded one, and
no amount of per-point efficiency saves a console holding a million series.

### What has to be measured, not argued

The console already has the instrument: `console.perf` collects frame p50/p99,
wasted redraws and per-widget view cost unconditionally, and `:perf` displays
it. Step 4 of the build order should be benchmarked against `gen.py` at a
deliberately hostile rate *before* steps 5–10 are built on top of it. Every
number above is an estimate until that runs.

---

## 10. Build order

Each step leaves the crate green and ships something usable.

1. **`Point` and `Schema`.** The types, the closed vocabularies, JSONL
   encode/decode, the not-JSON counting rule. No bus, no UI.
2. **The bus.** Topics, retained series as **bounded rings with a sequence**,
   reader cursors, the reserved namespace enforced at publish, the hop count.

   **No subscriber queues** — see §9 "There is no fan-out". Publishing is
   `O(1)` in readers: take the lock, update the series, bump the sequence. This
   is what makes the host's publish safe from inside its own render loop, and it
   is why the never-drop rule for health notes needs no carve-out: health is
   state that is overwritten, not a message that is queued.

   Two rules from the deleted `Sink` still apply to what a READER observes:
   a reader that has fallen behind the ring must be able to tell that it has
   (cursor behind the ring's start) and say how much it lost — silently showing
   less than happened is the failure being avoided. And a closed reader counts
   nothing: that is shutdown, not loss, and conflating them makes every clean
   exit report as a fault.

   Two rules from the deleted `Sink` that the sentence above does not cover, and
   that a reimplementation gets wrong by default:
   **lifecycle and health notes are never dropped** — losing a "failed" leaves a
   dead component reading healthy, which is the one thing the health board
   exists to prevent — so they need a reserved slot or their own lane, not the
   row queue's drop policy. And **a full sink counts data loss where a closed
   one counts nothing**: a closed sink is shutdown, not loss, and conflating
   them makes every clean exit report as a fault.
   The publish path must be **non-blocking for the host** (§2): the console
   publishes from inside its render loop, so a blocking publish is a frozen
   console that still reports itself healthy.
3. **A node under the manager.** Spawn, pipes, schema-on-start with a deadline,
   points onto the bus. Prove it with `gen.py` — it already exists.
4. **`grid` over a topic.** One view, one `Pane`, series key as the row key.
   This is the first screen and the debugging surface for everything after.
5. **The registry.** Manifests retained, cached to disk, `:nodes` lists them
   with what each declared. **The console registers itself here first** — before
   any node is spawned (§2), so `console` cannot be shadowed by a plugin of that
   name and a pane can resolve it on the first frame. Its restart policy is
   `none`, expressed as a policy value rather than a name check.
6. **The generated form** — read only first: render `params`/`fields`/`actions`
   from a manifest without editing anything. Cheap, and it exposes every gap in
   the vocabulary before edits can corrupt a layout file. The console's own
   manifest is the first thing to point it at: its params are `settings.toml`,
   so this step is testable against config that already exists and has a
   defined meaning, with no node running.
7. **Editing**, `config.set` to stdin, `id`/`ref` correlation, `path` → the
   field marked red. Drift handling and struck-through unknown keys land here.
8. **Actions.** Enable/disable, namespaced ids, params modal, delivered to the
   node's stdin, withdrawn when it stops.
9. **Filters and alerts from the picker**, built on the declared field list.
10. **The remaining views** — bars, text, gauge, json — offered per §4's table.

Steps 1–4 are the useful minimum: a Python process in any language whose output
is a live grid.

---

## 11. Open questions

One answered, two open. Marked rather than guessed at because each is upstream
of work that would have to be redone.

**1. What is the host? — ANSWERED: the console is a node like any other.**
One kind of registry entry, not two. Same contract, in-process transport; see
§2 "The console is a node" for what that settles and the three consequences it
carries — notably that the host's publish must be non-blocking, which collides
with the never-drop rule for health notes and means they need their own lane.

**2. The retention bounds, as numbers.** `gen.py` emits 1000 instruments; a
windowed pane multiplies that by points-per-window. Nothing above states a cap.
Invariant 6 is "bounded everywhere" and this codebase's notes say it has found
that class four times. Starting points, to be argued with: `series_max` 2,000
per topic (declared in `retain`, capped by the console regardless of what a node
asks for), window 5,000 points — the figure the deleted `source::WINDOW` had
settled on, so it is a number with a season of use behind it rather than a guess —
and a global byte budget above both, since the per-topic caps multiply.

**3. `decimal` as a wire type.** §4 recommends a string with a declared scale.
It needs to be settled before the first node emits a price, because changing it
afterwards is the breaking migration task #36 already describes.

Two smaller ones worth recording: `time` as epoch nanoseconds (line-protocol
native, no parse cost) versus RFC3339 — recommendation is nanos with RFC3339
accepted on input; and whether **widgets publish manifests too**, which would let
a node subscribe to a pane's selection. Cheap if the registry has one shape, a
second concept if it does not.

---

## 12. What this does not do

- **No dynamic linking, no WASM, no ABI.** A node is a process. The boundary
  `plugin-framework.md` drew, for the reason it drew it.
- **No remote nodes.** They run on this host, as this user.
- **No shell.** `cmd` is an argv array. Nothing builds a command line out of
  operator input.
- **No money path.** A node may notify, compute and reshape its own view. It may
  not place an order, arm a broker or mint a reserved type — and under §3 that
  is enforced at the bus rather than promised in a document.
- **No dependency on `quant`.** Unchanged and non-negotiable: the wire is a
  contract, not a code dependency. This design *reduces* the dependency tree,
  since `rusqlite` and every future driver's crate leave it.

---

## Diagrams

Four hand-written SVGs in `docs/diagrams/`. They share one visual language:
amber = a node (an OS process), blue = the bus or the host, teal = data derived
from points, purple = a pane and its view, grey = middleware or the manager,
rose = the registry, manifest and generated form, dashed sand = state on disk,
red = the error path.

- **[`console-bus.svg`](../diagrams/console-bus.svg)** — the overall shape. Look
  at it for what flows on each pipe (schema + points out, commands + events in),
  what a topic holds (retained series plus one materialised `Table`), where the
  publish guard and `middleware::Stack` sit, and how panes subscribe. §2, §3, §6, §9.
- **[`console-node-lifecycle.svg`](../diagrams/console-node-lifecycle.svg)** — one
  node's life. Look at it for the schema-on-start deadline, the
  `Starting / Running / Lagging / Retrying / Failed / Stopped` machine, where the
  three health signals attach and how they fold into one verdict, and why a task
  terminating is a RESULT while a service terminating is a FAULT. §2, §5.
- **[`console-registry.svg`](../diagrams/console-registry.svg)** — registration
  and the generated config UI. Look at it for identity vs incarnation vs
  manifest, the on-disk manifest cache that keeps the editor usable when the node
  is down, what the pane saves in the layout file, and the red loop where an
  invalid param comes back as an error whose `path` marks the field. §5, §6, §3.
- **[`console-pane.svg`](../diagrams/console-pane.svg)** — the point → row path.
  Look at it for how a point becomes a series key becomes a row, what is shared
  (the projection, once, at the bus) versus what is per pane (visible fields,
  filters, sort, cursor, the view), and the arithmetic behind §9. §4, §6, §8, §9.
