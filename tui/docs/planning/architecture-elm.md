# The console, as an Elm architecture

> ## Status: partly superseded, and kept on purpose
>
> **Still live.** The loop itself — `update` is pure, `view` does not mutate, all
> state is one Model, effects are data — and the `Focus`/`FocusStack` work under
> §Model, which `tiling.rs` cites by name at the two places it has migrated an
> owner. `middleware.rs` cites §Middleware as the trait it implements at the
> event seam. Migration steps 1–4 and 6 are the parts being built, and the reason
> is unchanged: each removes a class of bug this codebase has actually shipped.
> Do not delete this document while those citations exist.
>
> **Dead vocabulary.** Everything this document names from the data layer has
> been deleted rather than migrated (`docs/architecture.md` §3): `Snapshot`,
> `Request`, the `Widget` trait, `fetch.rs` and its `Route`s, the `DataSource`
> drivers, `widget/mod.rs` and the doc comment quoted at the top of §Why this
> shape. Read those names as *the shape that used to fill this slot*, not as
> types to write against.
>
> **Superseded by `console-plugins.md`.** That document, not this one, is the
> source of truth for anything that produces rows:
>
> | Here | There |
> |---|---|
> | `Model.data: Snapshot` | one bus with retained series, one materialised `Table` per topic |
> | `Msg::Fetched(Route, …)` / `Msg::Source(SourceId, …)` | points arriving on a topic subscription |
> | `Component` as the data-source extension point | a node: a file and a process, declaring its own schema |
> | `Feature`'s `config(&self) -> ConfigFile` | a manifest, and a config form generated from it |
> | widgets as `Component`s in a build-time registry | `View` (4 methods) + one concrete `Pane` |
>
> The one substantive disagreement, worth naming rather than smoothing over:
> **`console-plugins.md` §9 says the bus must never trigger a redraw**, and it
> owns that decision. §Performance below reaches the same conclusion by a
> different route ("render only on change", "single-writer data"), so they agree
> in effect — but the cadence rule lives there.
>
> **Already corrected in place.** §Model's flat one-slot `Focus` is wrong and the
> inline correction below says so; overlays stack. That correction is the
> document's most load-bearing paragraph and it came out of building the thing.

A target architecture for `quant-tui`: one unidirectional data flow, effects as
data, and extension points that are types rather than edits. Written to be built
toward incrementally — every step below leaves the crate green.

## Why this shape, for this program

The console was already half an Elm architecture and said so: `widget/mod.rs`
opened with *"TEA at the leaf: pure `view` over a `Snapshot`, `on_key`/`on_click`
returning effect `Request`s, no I/O, no drawing."* That instinct is why widgets
were cheap to add and cheap to test — a `view()` was a pure function of the
snapshot, so a test handed it data and read back rows. That module has since been
deleted; the instinct is what this document is finishing.

The App around them is the opposite: ~6,700 lines holding ~30 mutable fields,
where input ownership was until recently implied by the ORDER of twenty `if`
statements. Two shipped bugs came directly from that (`E` firing mid-rename;
`Ctrl-w h` jumping to the HELP tab). The fix — making ownership a value — was a
step toward Elm without naming it.

So this is not a rewrite proposal. It is finishing a thing the codebase already
started, at the level where it was skipped.

## The core loop

```
   ┌──────────── Msg ◀── input ── crossterm
   │                 ◀── tick   ── timer
   │                 ◀── data   ── subscriptions (services)
   ▼
 update(&mut Model, Msg) -> Cmd        pure: no I/O, no clock, no sockets
   │
   ├──▶ Model ──▶ view(&Model) -> Frame     pure: no mutation
   │
   └──▶ Cmd ──▶ runtime ──▶ (I/O) ──▶ Msg
```

Four rules, and every performance and extensibility property below follows from
them:

1. **`update` is pure.** It may not read the clock, open a socket, or touch the
   filesystem. It returns a `Cmd` describing what should happen.
2. **`view` is pure and does not mutate.** Today `render()` writes
   `config_tab_hits`, `leaf_hits`, `config_rect` and calls `sync_editor_focus`
   — a view with side effects is why hit maps can go stale against the frame
   they describe.
3. **All state is one `Model`.** Not thirty fields whose legal combinations live
   in a maintainer's head.
4. **Effects are data.** A `Cmd` is inspectable, so a test asserts *what would
   have happened* without performing it.

## Model

The state that exists today, given shape:

```rust
pub struct Model {
    pub layout:  Layout,        // the tile tree + focus
    pub data:    Snapshot,      // server + source data, single-writer
    pub session: Session,       // connection, staleness, kill-switch truth
    pub ui:      Ui,            // chrome: status, drawer, completion
    pub focus:   Focus,         // WHO OWNS INPUT — one value, not an ordering
    pub editors: EditorMap,     // per-leaf editor state (already per-leaf today)
    pub plugins: PluginState,   // registry + per-plugin state, opaque here
}

/// The mutually exclusive input owners. Illegal states are UNREPRESENTABLE:
/// you cannot be renaming and typing a command at once, because it is one value.
pub enum Focus {
    Normal,
    Rename(Rename),
    Command(Line),
    Palette(Find),
    Form(Form),
    Confirm(Confirm),
    Detail(Field, String),
    Menu(Picker),
    WidgetRaw,
}
```

`Focus` is the finished form of the refactor already half-done: today
`input_owner()` *derives* ownership from thirty fields, so illegal states are
unreachable but still representable. Holding the payload inside the variant
makes them impossible, and deletes the `Option` soup.

> **Correction, from building it.** A single mutually exclusive value is the
> WRONG shape for this console, and the sketch above is wrong. Overlays *stack*:
> opening help over a half-filled form keeps the form, and closing help returns
> to it — pinned by `an_overlay_over_another_does_not_destroy_it`. Migrating
> `help` into a flat `Focus` would destroy the form the moment the operator
> pressed a key to dismiss the help they opened to check one.
>
> Two different questions were being conflated:
>
> * **Who has the keyboard?** `Owner::ALL` — a static precedence, already built,
>   and read by the keyboard, the painter and the pointer alike.
> * **What is open, and what is underneath it?** A STACK. Closing the top
>   returns to what was beneath rather than to whatever else happens to still be
>   `Some`, which is what the tracked "input-ownership stack" item always meant.
>
> So `Focus` is the payload of ONE open overlay, and `App` holds a stack of
> them. The owners migrated so far (`Rename`, `Relations`) are genuinely
> exclusive and sit in a one-deep stack, which is why they were a safe pair to
> start with; the ones that nest need the stack before they can move.

## Msg

```rust
pub enum Msg {
    Key(KeyEvent),
    Mouse(MouseEvent),
    Resize(u16, u16),
    Tick(Instant),
    Fetched(Route, Result<Value, FetchError>),
    Source(SourceId, SourceEvent),      // rows, state change, error
    Plugin(PluginId, PluginMsg),        // opaque to the core
    Command(Action),                    // from `:`, a binding, or a plugin
}
```

> **Two of these variants no longer name anything.** `Fetched(Route, …)` and
> `Source(SourceId, …)` were the two ingress paths, and having two was one of the
> three reasons the data layer was deleted. Their replacement is a single arm
> carrying a point on a topic — see `console-plugins.md` §2. The rest of the
> enum, and the argument below it, are unaffected.

The one Rust-specific friction: **Elm's `Msg` is an open union, Rust enums are
closed.** A plugin cannot add a variant. Three options, and the third is right:

| Option | Cost |
|---|---|
| `Msg::Plugin(Box<dyn Any>)` | downcast at every handler; type errors at runtime |
| Generic `Msg<P>` | infects every signature in the crate |
| **`Msg::Plugin(PluginId, PluginMsg)`** where `PluginMsg` is the plugin's own enum behind a trait | one dispatch by id, then the plugin's own exhaustive match |

The core never inspects a `PluginMsg`. It routes by `PluginId` to the component
that owns it — which is exactly Elm's child-component pattern, with the id doing
the work `Cmd.map` does there.

## Cmd — effects as data

```rust
pub enum Cmd {
    None,
    Batch(Vec<Cmd>),
    Fetch(Route),
    Save(PathBuf, Vec<u8>),
    Spawn(SourceId),            // start a data-source service
    Stop(SourceId),
    Suspend(EditorRequest),     // hand the terminal to $EDITOR
    Quit,
}
```

Today these are booleans and flags on the App (`editor_request: bool`,
`quit: bool`, `dirty: bool`) that the run loop notices afterwards. As data they
become testable: `update(&mut m, Msg::Key(ctrl_c))` *returns* `Cmd::Quit`, with
no process to kill and no terminal to restore.

## Subscriptions — where the services live

Elm's subscriptions are "what this Model wants to be told about, given its
current state". That was exactly the data-source supervisor, and it is exactly
the node manager that replaces it — the mechanism survives the vocabulary
change, which is the reason this section is still here:

```rust
fn subscriptions(m: &Model) -> Vec<Sub> {
    m.layout.visible_sources()          // only what is on screen
        .map(|s| Sub::Source(s.id, s.every))
        .collect()
}
```

The runtime diffs `subscriptions(&model)` against what is running: new ones
spawn, absent ones cancel, unchanged ones are left alone. So a source stops when
its widget is closed, and starts when a tab becomes visible — without a single
`start`/`stop` call written by hand anywhere. That diff is the entire lifecycle,
and it is the reason to model subscriptions rather than spawn tasks ad hoc.

## Performance

The Elm shape is often assumed to cost performance. Here it buys it, because
purity is what makes the caching sound.

**1. Render only on change.** `view` is pure, so its output is a function of the
Model. Keep a `revision: u64` bumped by `update` when it mutates; skip the whole
draw when nothing changed. Today `dirty = true` is set at the top of
`handle_key` unconditionally — every keystroke redraws, including ones that do
nothing.

**2. Damage tracking, not full frames.** Component-level revisions let `view`
skip subtrees whose model is unchanged and reuse the previous buffer. Ratatui
diffs cell buffers before writing to the terminal, so the win is in *building*
the frame, not in the write.

**3. Zero allocation on the hot path.** `view` currently builds
`Vec<Row>` of `String`s every frame, per widget. Two fixes, both enabled by
purity: return `Cow<'_, str>` cells borrowed from the Snapshot, and keep a
reusable arena the frame is built into and cleared, rather than allocated per
draw.

**4. Single-writer data.** Services never touch the Snapshot; they own bounded
channels drained on tick. The render path stays lock-free, a slow consumer
back-pressures itself rather than the UI, and a wedged source cannot stall a
frame. A full channel is a reportable `lagging` state, never a silent drop.

**5. Windowed work.** The grid already windows rows and columns to the visible
area. The rule generalises: `view` costs the size of the VIEWPORT, never the
size of the data. A 10,000-row source and a 10-row source draw the same.

**6. Input coalescing.** Held keys and mouse motion arrive faster than frames.
Drain the event queue per iteration, fold the messages, render once. A resize
storm should cost one layout, not forty.

## Modularity: the Component trait

Elm composes by nesting Model/Msg/update/view. In Rust that is one trait:

```rust
pub trait Component {
    type Model;
    type Msg;

    fn update(&self, m: &mut Self::Model, msg: Self::Msg) -> Cmd;
    fn view(&self, m: &Self::Model, area: Rect, buf: &mut Buffer);
    fn subscriptions(&self, _m: &Self::Model) -> Vec<Sub> { Vec::new() }
}
```

Widgets, the config editor, the palette, the drawer and every plugin are the
same shape. A parent owns children's models and routes messages by id — the
composition Elm gets from `Cmd.map`, done with a lookup.

This is what makes the crate extensible without edits: today, adding a data
source means touching a `match`, a config struct and a widget. As a Component it
means writing one type and registering it.

## Extension points, all one mechanism

| Point | Registers | Status |
|---|---|---|
| Widget | `Component` + kind | deleted; becomes `View` + `Pane` |
| Data source | `Component` with `subscriptions` | superseded — a node, not a Rust type |
| Command | entry in `command::ALL` | built |
| Theme / keys | data, not code | built |

One registry, keyed by kind, populated at build time. Every entry is a
`Component`; nothing else in the core knows the difference.

> **The two middle rows did not survive contact.** A build-time registry keyed by
> kind is exactly what made every new feed a recompile — the argument
> `console-plugins.md` §1 opens with. Registration there happens at *runtime*,
> from a manifest a process declares about itself, and the registry's key is a
> name rather than a Rust type. The `Component` shape is still the right one for
> the console's own parts (chrome, the palette, the drawer); it is the wrong one
> for a data feed.

## Middleware — extending the loop itself

Components extend what the console *shows*. Middleware extends what the console
*does*, by wrapping the one place every message passes through.

```rust
/// Sits between the runtime and `update`. Every message crosses it.
pub trait Middleware {
    /// Before `update`. Return `None` to SWALLOW the message.
    fn before(&mut self, _m: &Model, msg: Msg) -> Option<Msg> { Some(msg) }

    /// After `update`, with the Cmd it produced. May add to it.
    fn after(&mut self, _m: &Model, _msg: &Msg, cmd: Cmd) -> Cmd { cmd }
}
```

The runtime folds a stack of them around `update`:

```rust
fn step(stack: &mut [Box<dyn Middleware>], m: &mut Model, msg: Msg) -> Cmd {
    let Some(msg) = stack.iter_mut().try_fold(msg, |msg, w| w.before(m, msg)) else {
        return Cmd::None;                 // swallowed
    };
    let cmd = update(m, msg.clone());
    stack.iter_mut().rev().fold(cmd, |cmd, w| w.after(m, &msg, cmd))
}
```

Outermost sees a message first and its `Cmd` last — the ordering every HTTP
middleware stack uses, so it needs no explaining.

**Why this is worth having** is that four features already in this codebase are
middleware wearing other clothes:

| Today | As middleware |
|---|---|
| `dirty = true` at the top of `handle_key` | a `Damage` layer marking the model dirty only when `update` changed it |
| the access log the mock server kept (removed with it) | a `Trace` layer recording every `(Msg, Cmd)` |
| `pending` key-sequence state threaded through the trie | a `Chords` layer that swallows prefixes and emits the resolved action |
| the `read_only` check repeated at each write | a `Guard` layer refusing write `Cmd`s in one place |

Each is currently a special case somewhere in the middle of the loop. As layers
they are opt-in, ordered, individually testable, and removable.

**The layers worth building:**

- **`Trace`** — record `(Msg, Cmd)` pairs to a ring or a file. This is the one
  that pays for the whole mechanism: a bug report becomes a *replayable script*,
  because `update` is pure and the messages are the entire input. `:trace save`
  writes a session; a test replays it and asserts the final Model.
- **`Guard`** — the safety layer. Refuses `Cmd`s that write while `read_only`,
  and is the natural home for anything money-path-adjacent that must be checked
  in exactly one place rather than at each call site.
- **`Chords`** — key sequences (`Ctrl-w h`, `g t`) resolved before `update` sees
  them, so `update` never handles a partial state. This is the layer that would
  have made the `Ctrl-w h → HELP tab` bug impossible rather than fixable.
- **`Metrics`** — per-`Msg` update time and frame time, drawn by a widget. Free
  once every message crosses one point, and the first honest answer to "is the
  console slow, or is the server?"
- **`Plugin`** — a plugin may install middleware, under the same ceiling as
  everything else: it can observe messages and add `Cmd`s it is allowed to
  produce. It may NOT forge input or synthesise a `Cmd` the capability rules
  deny.

**The rule that keeps this from becoming a maze:** middleware may observe,
swallow, and add — it may **not** rewrite a message into a different one.
Swallowing is visible (a key did nothing); silent substitution is a debugger's
nightmare, and it would make `Trace` replay a lie.

### What exists today: the event-side half

`console::middleware` is this trait, built early against the surface that was
already there — the **action-event seam**, where `Enter` on a grid publishes what
the operator did with a selection. Same shape, same rule, one method instead of
two:

```rust
pub trait Middleware {
    fn name(&self) -> &str;
    fn event(&mut self, event: Value) -> Option<Value>;   // None SWALLOWS
    fn problems(&mut self) -> Vec<String> { Vec::new() }  // said, not fatal
}
```

`Stack` folds them outermost-first, exactly as `step` does above. The first layer
is `FileSink` — the `Trace` row of the table, narrowed to events: rotating JSON
Lines, off unless `console/middleware.toml` turns it on, and never fatal.

It was worth building before the loop because the seam it wraps already existed
and had no consumer, so the layer is useful now rather than after the migration.
When `update` lands, `before`/`after` wrap it and this trait keeps wrapping the
seam — the two are the same idea at two points in the same path, not a fork.

### A feature, end to end

"Easy to plug in a feature" has to mean something checkable, so: a feature is
**one type implementing one trait**, returning the pieces it wants. Nothing in
the core is edited to add one.

```rust
/// Everything a feature can contribute. Every field has a default, so a plugin
/// that only wants a command writes only `commands`.
pub trait Feature {
    fn name(&self) -> &str;

    /// Config file under `console/plugins/<name>.toml`, seeded on first run.
    /// (For an out-of-process NODE this is not a Rust method at all — it is the
    /// node's declared manifest; see `console-plugins.md` §5. This stays for a
    /// feature written IN the console, which still needs a file on disk.)
    fn config(&self) -> Option<ConfigFile> { None }

    fn components(&self) -> Vec<Registration> { Vec::new() }   // widgets, sources
    fn middleware(&self) -> Vec<Box<dyn Middleware>> { Vec::new() }
    fn commands(&self) -> &[Command] { &[] }
    fn bindings(&self) -> &[Binding] { &[] }
}
```

A worked example — a feature that records every session and adds `:replay`:

```rust
struct Recorder { dir: PathBuf }

impl Feature for Recorder {
    fn name(&self) -> &str { "recorder" }

    fn config(&self) -> Option<ConfigFile> {
        Some(ConfigFile::toml("# how many sessions to keep\nkeep_sessions = 20\n"))
    }

    // The whole feature: a layer that sees every message.
    fn middleware(&self) -> Vec<Box<dyn Middleware>> {
        vec![Box::new(Trace::to_dir(&self.dir))]
    }

    fn commands(&self) -> &[Command] {
        &[Command { name: "replay", args: "<session>", help: "replay a session" }]
    }

    fn bindings(&self) -> &[Binding] {
        &[Binding::normal("g r", "replay last")]
    }
}
```

Registering it is one line, and everything else follows: the command appears in
`:commands` and in completion, the binding shows in the which-key drawer, the
config file is written on first run, and the middleware starts seeing messages.
No `match` arm anywhere in the core grows.

**What a feature cannot do**, enforced by the types rather than by review: it
receives `&Model` and never `&mut`, so it may not reach into state it does not
own; it returns `Cmd`s, which the `Guard` layer still vets; and it cannot forge
a `Msg` that claims to be input. A feature adds capability to the console. It
does not get to *become* the console.

## Layering

```
  core/        Model, Msg, Cmd, update, view — PURE. No tokio, no reqwest, no fs.
  middleware/  layers wrapping update: trace, guard, chords, metrics.
  runtime/     executes Cmd, runs subscriptions, owns the terminal and the clock.
  components/  panes, chrome — Components over core types.
  plugins/     nodes — processes on the wire, not linked code.
```

`core` compiling without `tokio` is the enforceable version of "the update
function is pure" — the same trick as the crate split, where "the console does
not depend on the engine" became a Cargo fact rather than a review promise.
Purity you can `cargo tree` is purity that survives.

## Migration, green at every step

1. **`Focus` enum** — fold the input-owner fields into one value. Ownership is
   already derived (`input_owner`); this makes it stored. Deletes ~10 `Option`s.
2. **`Cmd`** — replace `quit`/`dirty`/`editor_request` flags with a returned
   value. Small, and makes the run loop's contract explicit.
3. **`Msg`** — funnel `handle_key`/`handle_mouse`/tick through one `update`.
   The dispatch already exists; this names it.
4. **Purify `view`** — move hit-map building out of the draw into the Model,
   fixing the stale-hit-map bug on the way.
5. **`Component`** — the chrome first (status bar, drawer, palette), which is
   what is left that is self-contained. This step used to say "the config editor
   first, then widgets"; both of those have since been deleted, and the panes
   that replace them are `View` + `Pane` per `console-plugins.md` §6 rather than
   `Component`s.
6. **Middleware stack** — introduce with `Trace` alone, which is useful the
   day it lands and proves the fold. `Guard` and `Chords` migrate into it after.
7. **`subscriptions`** — land with the node manager, which needs the diff
   anyway. That is `task-manager.md`'s supervisor, not the deleted data-source
   one, but the diff is the same diff.
8. **Split the crate into `core`/`runtime`** — last, when the boundary is real
   rather than aspirational.

Steps 1–4 are worth doing whether or not the rest happens: each removes a class
of bug this codebase has actually shipped. Steps 1 and 6 have started; see
`tiling.rs`'s `FocusStack` and `console::middleware`.

## What this deliberately does not adopt

- **Immutable models.** Elm rebuilds the model per update; Rust would clone a
  tile tree every keystroke. `&mut Model` in a pure function is the same
  guarantee — no *observable* effects — without the copy.
- **A virtual DOM.** Ratatui already diffs cell buffers. A second diff above it
  would cost more than it saves.
- **Global message broadcasting.** Messages route by id. Every component seeing
  every message is how a TUI gets accidentally O(n²).
