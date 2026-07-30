# The console's architecture

`quantui` is a **client**, not an engine. It reads and writes through the
control plane of a running `quant serve` and cannot open the catalogue, the
event store or the auth database — the crate that knows how to do those things
is deliberately not a dependency. That single constraint is why the crate has
**174 dependencies against the engine's 604** — counted as the unique packages in
`cargo tree -p <crate> --edges normal --prefix none | sed 's/ (\*)$//' | sort -u`,
so dev- and build-dependencies are excluded and a repeated subtree is one entry —
and it is worth defending in review: a `use quant::…` in this crate is an
architectural regression, not a convenience. The count fell again when the data
layer was deleted: `surrealdb` left the tree entirely, and `rusqlite` and the
`sqlite` cargo feature went with the driver that needed them.

One binary, `quantui` — the operator console (`src/console/`). The crate is also
a library, so `#[cfg(test)]` usage is visible to `dead_code` and a blanket
`allow` is never needed; see `src/lib.rs`.

**Read §3 before anything else in here surprises you.** The console's original
data layer was deleted rather than migrated; its replacement — nodes, a bus and
a view — is built, and §3 is the story of why the swap happened that way.

**Three diagrams of the code as it stands** are in `docs/diagrams/`, indexed at
the end of this file: the data path, the input path, and the layout. Start with
them if you would rather see the shape than read it.

---

## 1. The shape

```
             ┌── keys ──┐                    ┌─ persist.rs ─→ tree.json
             │          ▼                    │
  crossterm ─┤      tiling.rs ──── tree ─────┤
             │      (the App)                │
             └── mouse ─┘   │                └─ render.rs ─→ ratatui frame
                            │
                            └─ (the data layer goes here — §3)
```

- **`tile.rs`** — the tree. Splits (`Rows`/`Cols`/`Tabbed`/`Stacked`) and leaves.
  Pure data; every layout operation is a method on it. A leaf holds a
  `WidgetSpec` — a `kind` string plus a config map — which is what a pane's
  binding is *saved* as, whatever ends up reading it.
- **`kind.rs`** — the catalogue of placeable pane kinds, and the *only* place
  that list exists. `config.rs` validates a template's `kind` against it,
  `tiling.rs` builds the picker and the finder from it, and `render.rs` asks it
  what a kind with no producer should say. Three places used to enumerate the
  kinds separately, so a kind could be placeable but unreachable by name, or
  named by a `:` command and absent from the picker.

  **The catalogue is DATA and the renderers are CODE.**
  `<config>/console/widgets.toml` names the widgets, describes them and orders
  the picker; `Impl` is the closed set of things that can actually draw
  (`table`, `health`, `perf`, `empty`). So an operator can rename a widget,
  reword it, hide it, reorder the picker, or back two entries with one renderer
  — `trades` and `orders`, both `table` — and cannot invent a way of drawing.
  Whether a kind takes a feed is a property of the RENDERER, resolved through
  the catalogue, so it cannot be got wrong in a file. When nodes declare their
  own widgets (§3) the same `load` reads them; the seam is one function.
- **`tiling.rs`** — the App. Owns the tree, all transient UI state, and the event
  loop. It is by far the largest module in the crate; §5 says what that costs.
- **`render.rs`** — the draw walk. A function of the tree plus a `Ctx`, which
  carries the theme in force, the hit sinks, and the per-frame timings.
- **`grid.rs`** — the table engine: cursor, filters, highlights, alerts, search,
  column order and windowing. It takes columns and rows each frame and keeps only
  the *interaction* state across refreshes, so nothing that produces rows has to
  own a cursor.
- **`table.rs`** — `Table`, the one shape tabular data takes: one cell per
  column, unique row keys, enforced by the constructors rather than re-derived by
  each producer. `table/json.rs` builds one out of arbitrary JSON.
- **`row.rs`** — the semantic row vocabulary (`Align`, `Tone`, `Cell`, `Row`,
  `DataMode`, `Health`). It outlived the widget layer it was declared in because
  `grid`, `render` and `table` all speak it, and so will whatever replaces the
  widget layer.
- **`chrome.rs`** — status bar, `:` line, completion popup, which-key drawer.
- **`ui.rs`** — the shared drawing primitives everything above composes from:
  modal frames, rails, text inputs, selects, windowing arithmetic, the meter.
- **`trie.rs`** — the sequence-trie keymap (`g t`, `g ,`) and the
  `keybindings.toml` overlay on it. Only the vim-side tab motions are actual
  sequences; the window commands are single `Alt` chords, i3-style (`alt-h`,
  `alt-v`, `alt-1`), because a leader made the most-used motion in a tiling
  console two keystrokes for no benefit.
- **`command.rs` / `complete.rs`** — the `:` command table and its
  context-sensitive completion.
- **`action.rs`** — row actions: what `Enter` offers on a grid's selection,
  merged by id from `actions.toml` and the pane's own config, emitting a named
  event.
- **`middleware.rs`** — the `Stack` wrapped around that event seam. A layer may
  observe and may swallow; it may not rewrite an event into a different one.
- **`activity.rs`** — a small per-producer ring of timestamped lines. A single
  `state` value overwrites its own history (retry 3 replaces retry 2, a recovery
  erases the failure it recovered from), so without this the transitions are kept
  nowhere. Timestamps are formatted by the caller, as `chrome::Status` takes its
  clock, so nothing here calls `now()` and tests hand it literals.
- **`perf.rs`** — frame counters, always collecting. `:perf` is the display, not
  the switch; a report from a session that was not measuring is the failure mode
  a flag would guarantee.
- **`persist.rs`** — the layout file. §4.
- **`config.rs` / `settings.rs` / `theme.rs`** — the config-file registry and the
  two files with real values in them. `config::all` is the authority on the list
  and §4 here is the summary, held in step by a test that reads this document.
- **`src/client/`** — the console's entire contact with the server: the error
  vocabulary, path and session-file discovery, and one place that builds every
  outbound `reqwest` client with a timeout it cannot be constructed without.
  These are deliberate copies of the corresponding `quant` modules, because
  depending on that crate would put DataFusion, Arrow, Parquet and SurrealDB into
  a terminal UI's build for the sake of four leaf modules.

## 2. The rules that hold it together

**Producers declare, the renderer draws.** Whatever fills a pane returns
`Vec<Row>` of semantic cells with *tones* (`Focus`, `Danger`, `Muted`), never
styles. One theme decides what a tone looks like. This is why a theme change
needs no edit at the producing end — and why `Tone::Focus` can mean "the cursor
row, in a pane that has the keyboard" without the producer knowing whether its
pane does. `render::tone_style` takes that flag and is the only place that
resolves it (`Theme::cursor_on`). It did not, for a long time: every pane painted
its cursor at full accent, so a four-pane layout showed four cursor bars with
nothing saying which one the arrows reached. Meaning tones — ok, warn, danger —
deliberately do NOT dim: a breach is a breach in a pane you are not looking at.

**The cursor is a row, not a position.** The grid stores the row's key and
resolves it to an index against the rows in hand — in `render`, in every key
handler, and at both ends of a visual selection. A positional cursor drifted
under a streaming source (which prepends), so the bar crawled off the operator's
row and `y` submitted rows they had never highlighted. When the row genuinely
disappears, the clamped index is the fallback.

And the corollary, which is the largest bug class in this crate's notes: **a row
key that somebody invented is a row key that collides.** A record with no `id`
keyed every such row the same, and two of them were one row as far as the grid
could tell. The replacement design derives the key instead — measurement plus
sorted tags, unique by construction — which is the single reason to prefer it
over another hand-written scheme.

**Rules compare values, not renderings.** A `GridCell` carries the number it
displays, and `filters`/`highlights`/`alerts` order by that number. Comparing the
formatted text is wrong in a way that looks right: a return rendered `+2.10%`
does not parse as a float, so `return lt 0` fell through to bytewise ordering —
where `+` sorts below `0` — and matched every profitable run. Formatting is
presentation; comparison is data. A cell whose producer declared no value falls
back to parsing its text (`$1,200.00`, `+2.10%`), and only genuine words are
ordered lexicographically. That fallback is a safety net for JSON of unknown
shape, not the intended path.

**A rule is validated where it is written, and never deleted behind the
operator's back.** The three rule kinds resolve columns at apply time and fail
differently when a column is missing — a filter matches everything, an alert
never fires, a highlight tones nothing — so `commit_rule` checks the typed rule
against the LIVE columns and refuses it on the prompt line, keeping the text and
saying why. A rule the console cannot parse at all is kept verbatim and written
back out (`Grid::unparsed`) with a notice: dropping it on load and re-emitting
the array on the next unrelated edit silently garbage-collected operator rules
off disk.

Validating against *live* columns has a known hole, and it is one of the
arguments for §3's replacement: a correct rule cannot be written for an empty
pane or a stopped producer, because there are no columns yet to check it against.

**State is derived wherever it can be.** There is no `modal_open` flag that could
disagree with the thing it describes — `modal_open()` is computed from
`input_owner()`, the which-key drawer is open exactly when a key sequence is
pending, and the danger banner is a function of what the console knows rather
than a bit somebody remembered to clear.

**One definition per idea.** Where the same concept appeared twice it has been
collapsed to one function, and the comment on it says what went wrong before:

| One thing | Used by |
|---|---|
| `render::leaf_label` | the pane border and `:rename` |
| `render::danger` | the border tint and the declared-mode rule |
| `text::cols` | every width in the console, because a CJK glyph is two columns |
| `ui::window_start` | every scrolling list |
| `table::Table` | every producer of rows, and the grid that consumes them |
| `command::ALL` | `:` dispatch, `:commands`, and key bindings |
| `Health::rank` | anywhere "the worst component" has to mean one thing |
| `clamped` | every floor-against-computed-ceiling, after three shipped panics |

**Money-path signals only ever get louder.** A pane's stored config can declare
`TRAIN`/`TEST`/`PAPER`/`LIVE` via its `mode` key, and that declaration can
*raise* the border's alarm but never lower it (`render::danger` is the one
ordering, held by `a_declared_mode_can_only_raise_the_alarm`). A config file must
not be able to paint over what the broker state actually says. There is no editor
for it, and there should not be: the authoritative half was always the mode
derived from the data itself, and that half is currently missing along with the
rest of the data layer.

**Input ownership is a VALUE, not an ordering.** `Owner::ALL` is the precedence
list — `Help`, `Rename`, `Palette`, `CommandLine`, `Picker` — `overlay_active` is
the per-owner predicate, and `App::input_owner()` is the first active entry (or
`Owner::None`). `handle_key` dispatches on it. **Every shortcut lives under
`Owner::None`**, so it is structurally unable to fire while anything is typing.
The list was twice this long before the data layer went, and shorter again since:
the owners belonging to the old widget layer (a relations pane, a raw-capturing
pane) went with it, and `Form` and `Dropdown` went with the config pane that
replaced it — the two most awkward entries, the only pair where one owned the
keyboard *above* the other. The rule is unchanged and the list is the thing that
grows back, one entry per owner, as surfaces return.

**And the PAINTER reads the same list.** `overlay_layers()` is `Owner::ALL`
reversed, so whoever holds the keyboard is painted last and nothing covers them.
Drawing used to be a separate hand-ordered sequence of `if …is_some()` calls
whose order *was* the z-order, with nothing tying it to the precedence list — and
the two disagreed in three places. An owner active but not drawn is a frozen
console, and an owner drawn under something else is a keystroke going somewhere
the operator cannot see; both have shipped. `Owner::layer` maps owners to what
draws them, which is not one-to-one: `Rename` and `None` both map to
`Layer::InPlace`, because a rename is drawn *inside* the pane's border rather
than as an overlay over it.

This used to be a chain of twenty `if … { return }` blocks whose correctness was
the order they happened to sit in, with nothing anywhere stating what the order
meant. Two bugs came out of exactly that: `E` (detach) sat above the rename
buffer, so renaming a pane "Exchange" detached the editor and ate the letter; the
rail's mnemonics sat above the key-sequence trie, so `Ctrl-w h` meant "go to
HELP" instead of "focus left". In both, a thief ran first and returned, the real
owner never saw the key, the compiler was happy and every test passed.

Two things it does not cover, on purpose:

- A **pending key sequence** is not ownership — it is a leader mid-flight, so an
  owner that would otherwise swallow the second key stands aside while one is
  building. `Picker` is the only one left that does (`overlay_active`); the
  others that had to were the widget layer's, and went with it.
- Anything an in-pane editor binds checks the same "am I editing" predicate, for
  the same reason.

`no_shortcut_fires_while_anything_owns_the_keyboard` asserts the rule itself
across every owner, rather than one bug at a time, and
`every_owner_that_holds_the_keyboard_is_drawn` asserts the painter's half — so a
new owner is covered by both the day it is added.

**The pointer asks the same question.** `modal_open()` — which gates clicks and
the wheel — is *derived* from `input_owner()` rather than listing the owners
again. It used to be its own list of `is_some()` checks, and the two drifted the
moment a buffer was added: the rename and query fields owned every key but no
clicks, so a click moved focus out from under a half-typed query and the text
committed to whichever pane was clicked. One question, three devices.

**Ownership is a stack, not a slot.** Overlays nest — help opened over a
half-filled form must return to that form when it closes, which
`an_overlay_over_another_does_not_destroy_it` pins. `Owner::ALL` answers "who has
the keyboard"; `FocusStack` answers "what is open, and what is underneath it".
Conflating the two would have destroyed the form the moment the operator pressed
a key to dismiss the help they opened to check one binding. The migration of
payloads into that stack is deliberately one owner at a time (§5a).

## 3. The data layer was replaced, not repaired

**Everything that produced rows was deleted rather than migrated.** Route
polling into a `Snapshot` (`fetch.rs`), the `DataSource` driver layer and its
`http`/`surreal`/`sqlite` drivers (`source/`), the source list (`sources.rs`),
the `Widget` trait with its registry and every built-in widget (`widget/`), and
the ~3,400-line hand-written config editor (`config_modal.rs`) are all gone.
SurrealDB left the dependency tree entirely, and with it the `[database]` switch
in `settings.toml`; `rusqlite` and the `sqlite` cargo feature left with the
driver that used them, came back for a widget store, and have now left again
with it — the console links no database at all.

**The replacement is now built**, along the lines
`docs/planning/console-plugins.md` sets out: a data feed is a file and a process
rather than a Rust type and a recompile, every node declares its own schema on
the wire, and the config UI is generated from that declaration instead of
hand-written per feature.

What runs today: `node::manager` supervises registered nodes and publishes what
they say onto `node::bus`; `widget::feed` projects a topic into a `Grid`'s
inputs, with the columns taken from the node's manifest rather than from
whichever points have arrived; and a node's params are read from its own file,
re-read on every spawn, so a setting is changed by editing
`<config>/console/nodes/<name>.toml` and letting the node restart. `services/`
carries four producers, two of them live venues.

Three things had to be true at once and were not, which is why deletion was
cheaper than migration:

- **A widget `kind` conflated three things** — where rows came from, what shape
  they had, and how they were drawn — so every feed cost a Rust type, and every
  such type had to re-inherit the grid contract by hand. `Widget` had 22 methods
  of which 19 were defaults, and the doc comment on each default was a list of
  what broke when one widget forgot it: the mouse dead over three panes, a search
  buffer eaten by the app's key leaders, a pane reporting `edit` mode with no
  config to draw.
- **There were two ingress paths doing the same job**, `fetch.rs` and
  `source::Supervisor`, with two key spaces that had to never collide.
- **The config editor was written by hand, per feature**, so a new kind of
  configurable thing cost a new tab. Its generated replacement was built and
  then deleted too: see §6.

What that means for anyone reading the code today: a `table` pane bound to a
running node draws its rows. Every OTHER kind — `health`, `perf` — still draws
its frame, its label and the line `<kind> — no data layer`, because those
compute their own rows and have not been moved onto the bus yet. That line is
deliberate wherever it appears: a blank pane is indistinguishable from a
producer that is working and has nothing to say, and avoiding exactly that
confusion is the design's own stated goal.

The pieces kept through the deletion are the ones the new design consumes
unchanged: `row.rs`'s vocabulary, `table::Table`'s uniqueness invariant,
`grid.rs`'s whole interaction surface, `action::merge`, `middleware::Stack`, and
`activity.rs`'s per-producer ring — `grid.rs` in particular is now what every
feed pane draws through, which is what its whole interaction surface was kept
for. `services/` holds four producers, compiled into nothing: `gen.py` and
`news.py` are the synthetic reference shape, and `polymarket.py` and `kalshi.py`
are live venues. `services/README.md` documents the contract they hold to.

The related plans: `docs/planning/task-manager.md` (its build steps 1-3 — the
process half, the framing and fan-in — ARE built as `node::manager`; its DAG
half, groups and `tasks` view are not),
`docs/planning/banner.md` (an app-level interruption surface), and
`docs/planning/architecture-elm.md` (the loop `tiling.rs` is being moved toward,
with a status header saying which of its parts survived).

## 4. Configuration

Seven optional files under `<config>/console/`, `--config DIR` overriding where
that is. All follow one contract — read if present, defaults if not, a malformed
one warns rather than refusing to start — and all are **seeded on first run** by
`config::ensure`, from the one table in `config::all` that every consumer reads.

| File | Holds |
|---|---|
| `settings.toml` | console behaviour (`mod_key`, `slide_ms`) |
| `widgets.toml` | which widgets can be placed, named and described |
| `theme.toml` | colours, border type, which edges are drawn |
| `keybindings.toml` | an overlay on the built-in bindings |
| `commands.toml` | the operator's own words for what a command does |
| `actions.toml` | what `Enter` offers on a grid's selection |
| `middleware.toml` | layers in the path of every action event |

**`widgets.toml` is the catalogue, and it is the one file that is not a
template.** Every other seeded file ships entirely commented out, so it pins
nothing and a later change to a built-in default still reaches an operator who
has started the console once. A commented-out catalogue would offer nothing to
place, and a console where `alt-d` opens an empty picker is not a console — so
this one ships live, seeded from exactly the list that used to be compiled in.
An entry names a `kind`, which is a CLOSED set (`table`, `health`, `perf`,
`empty`): only code draws, so a file can rename, describe, reorder and hide
widgets, and can back two entries with one renderer — `trades` and `orders`,
both `table` — but cannot invent a way of drawing. An entry naming a renderer
this build does not have is reported and skipped, and a file that will not parse
falls back to the built-ins rather than leaving nothing placeable.

**A node's params live in its own file**, `<config>/console/nodes/<name>.toml`,
and `Entry::effective_config` re-reads it on every spawn — so changing a setting
is editing that file and letting the node restart. There was briefly a second
source: a SQLite `widgets.db` written by an in-console config editor and ranked
ABOVE the file, which meant the value an operator could read, diff and put in
version control was the one that lost. The editor and the database are both
gone; see §6.

**`sources.toml` is no longer among them.** It described the driver-per-kind data
layer that §3 deleted, and it is not being seeded as an empty list in the
meantime: a config file describing a subsystem that does not exist is worse than
no file, because an operator will fill it in and wonder why nothing happens. Its
replacement is a **directory** — one file per node, the name being the file stem
— so that adding, copying and deleting a node is a file operation and "which
nodes do I have" is an `ls`. Duplicate names are impossible for the same reason
two files cannot share a path. `services/` in this repository is the reference
shape; see `console-plugins.md` §5 and `task-manager.md`'s configuration section.

**TOML, because these are HAND-EDITED and JSON cannot carry a comment.** Nobody
ever chose JSON — `serde_json` was already a dependency for the wire format, so
config cost nothing — and the tell was `theme::default_file` carrying a comment
in the *source* apologising that it could not put one in the file. No flag day:
`.toml` wins if present, `.json` is read if not, nothing rewrites either, and
only `.toml` is ever seeded — including the check that an existing `.json` is not
shadowed by a `.toml` dropped beside it, because the operator would edit the file
they know and watch nothing happen.

Seeding never changes behaviour: what is written is what would have been used,
held by a test that loads each seeded file back and compares it to the built-in
defaults. `theme.toml`, `commands.toml`, `actions.toml` and `middleware.toml` are
seeded **entirely commented out** on purpose, and `keybindings.toml` binds
nothing — they are overlays, and an active line PINS the value: a later change to
a built-in default would never reach an operator who had started the console
once, and they would have no way to know why. `theme.toml` shipped
`border_type = "plain"` uncommented and did exactly that. A class test walks
`config::all` and refuses an active setting in any file marked as a template, and
a second one asserts that the table above names every file that is seeded —
because that table had already drifted two files and a whole file format behind
the code.

## 5. Persistence

The layout file (`tree.json`) is the console's only durable state: the tree, each
leaf's name, each pane's `WidgetSpec` — kind plus config — and the floating
layer, saved beside the tree rather than inside it because a float is precisely a
pane that left the tiling layer. `--profile NAME` gives an independent,
separately-saved workspace; keybindings and theme stay shared.

Every degradation is chosen so a bad day cannot erase a layout:

- Written **atomically** — temp file, fsync, rename, fsync the directory — so a
  crash cannot leave a zero-length `tree.json` where a layout used to be.
- Under a **single-instance lock** created with `CREATE_NEW`, not read-then-write:
  two consoles started together both found no lock, both wrote their pid, and the
  second to quit saved its older tree over the first's work. A second console now
  runs read-only. A stale lock is taken over only when its recorded pid is both
  dead and, if alive, not this program — liveness alone said the lock was held
  forever after a reboot recycled the pid.
- A file **newer than this build** boots blank and read-only rather than being
  rewritten down to what this build understands.
- A **malformed** file is set aside as `tree.json.bad-<n>` and the default
  workspace boots, so a one-time corruption does not silently erase the layout
  forever. If it cannot be set aside, the console runs read-only.
- Only `NotFound` means "there is nothing here". Every other read error used to
  land in the same arm, so a file that existed but was not UTF-8, or could not be
  read at all, booted blank, *writable*, and with no note — and the next clean
  exit replaced the operator's layout with an empty strip.

## 6. Known architectural problems

Written down because they are real, not because they are urgent.

### 6a. `tiling.rs` holds every piece of UI state

The App struct carries the tree and around thirty transient fields (`cmdline`,
`find`, `form`, `picker`, `confirm`, `rename`, scroll offsets, …). The file is
several times the size of any other module in the crate.

**Half fixed.** Which of them *answers a key* is now decided in one place
(`input_owner`, §2), so the ordering of `handle_key` is no longer load-bearing
and shortcuts cannot fire out of a text buffer. What remains is that two of those
fields can still be `Some` at once — ownership is *derived* from the state rather
than *being* the state. Folding each payload into the `Focus` stack makes the
illegal states unrepresentable rather than merely unreachable, and that migration
is deliberately one owner at a time: the fields have about two hundred references
between them, and a single sweep of that size is how a refactor ships three
regressions. This one already has.

The target shape, and the correction that came out of building it, are in
`docs/planning/architecture-elm.md` §Migration — which `tiling.rs` and
`middleware.rs` both cite by name.

### 6b. ~~Editor state is global, but several editors can be open~~ — retired

Per-leaf editor state, swapped on focus, was the fix. **Both editors it belonged
to are now gone**: the hand-written one with the rest of the data layer, and its
generated replacement — the `config` pane, its `Form` and `Dropdown` input
owners, and the SQLite store behind it — deleted on purpose. Configuration is a
file: `widgets.toml` for the catalogue, `nodes/<name>.toml` for a node's params,
`tree.json` for a pane's own settings.

That is a deliberate trade and worth stating as one. What was lost: setting a
pane's `view`, or a node's params, without leaving the console. What was gained:
one place each of those values can be, and that place is a text file an operator
can read, diff, comment and put in version control — the store ranked ABOVE the
file, so the readable copy was the one that lost. Two of the eight input owners
went with it, and they were the two most awkward: the only pair where one owned
the keyboard *above* the other.

The gestures that are gestures rather than configuration stayed: `Enter` on an
unbound table pane still opens the topic picker, and the column ops still write
the pane's column order.

The lesson from the deleted editors is worth carrying into whatever comes next:
state swapped on focus had to be swapped at the start AND end of both
`handle_key` and `handle_mouse`, because the key just handled may be *what moved
focus* (`alt-l` today), and the next reader must not see the state of the pane
that was left. Parked state had to be dropped when a leaf stopped editing, so a
leaf id reused by a later pane could not inherit an editor.

### 6c. The layout tree has one `name` per node, and a leaf can be a tab

When a pane sits directly under the root tab strip, that leaf *is* the tab, so
`tab_label` falls back to its name — renaming the pane renames the tab. It is
consistent (there is one name because there is one node) but it makes
`:rename tab` and `:rename widget` the same operation in that one shape.

### 6d. Hit maps are rebuilt every frame and read on the next event

`leaf_hits` and the tab hit boxes describe the frame just drawn — they are pushed
by the render walk as each element is drawn, which is what fixed a nested
`Tabbed` container's titles being drawn and not clickable. But a click arriving
after a resize and before a redraw is tested against stale rectangles. In
practice the redraw wins the race; the correct fix is to invalidate the maps on
resize, and the deeper one is `architecture-elm.md`'s rule that `view` must not
write.

### 6e. ~~The float is centred on the whole frame~~ — fixed

A detached float now centres on the layout BODY, not `f.area()`, so it can no
longer land on the status bar or the danger banner riding in it. Held by
`a_floating_editor_never_covers_the_status_bar` down to a 40×10 terminal.

### 6f. Doc references in the source outlived the docs

Three module headers still cite documents that no longer exist:
`widget-interaction.md` (`grid.rs`), `tiling.md` (`trie.rs`, `persist.rs`), and
the repository-level `docs/reference/status-codes.md` that `src/client/` was
copied alongside (`client/error.rs`, `client/status.rs`). The claims those
headers make are still accurate; the pointers are not. This is worth a sweep, not
a rewrite.

The fourth pointer this section used to list, `docs/dia/widget.png`, is gone —
the widget module that cited it was deleted, and no file under `src/` names it
any more.

## 7. Testing

Fully tested (`cargo test`). Three habits worth keeping:

- **Layout arithmetic is unit-tested separately from drawing**, because a bad
  `Rect` is a panic that leaves the terminal in raw mode.
- **Rendering is asserted against a `TestBackend` string**, so a test says what
  the operator would see rather than what a function returned.
- **Class tests assert the rule, not the bug.**
  `no_shortcut_fires_while_anything_owns_the_keyboard` walks every owner;
  `the_empty_on_purpose_templates_have_no_active_setting` and
  `the_architecture_doc_names_every_file_that_is_seeded` walk `config::all`. Each
  exists because the same defect had already appeared in two places, and each
  covers the next instance without anyone remembering to.

**Gone with the data layer:** `payloads_carry_exactly_the_keys_the_widgets_read`
asserted the mock server's payloads against what the widgets parsed, since two
binaries cannot check each other at compile time. It had caught two real contract
bugs. Nothing now checks that the console's idea of a producer's shape matches
what the producer sends — and under §3's design that check has an obvious home,
because a node's schema is declared on the wire rather than inferred. It should
be rebuilt there.

---

## Diagrams

Hand-written SVGs in `docs/diagrams/`, self-contained: each paints its own
opaque canvas, so it is legible on a light or a dark page, and none of them
reference a font, a script or anything else outside the file.

**These three are AS BUILT** — they describe what the code does on this branch,
and each names the caps, the refusals and the traps that go with it.

- **[`as-built-dataflow.svg`](diagrams/as-built-dataflow.svg)** — node to screen
  and back. Look at it for what a node writes and in what order, what the
  supervisor does with it, what the bus keeps and what it refuses (and every cap
  by name), the one lock the render walk takes per frame, and the path a chosen
  row action takes back down the same node's stdin. §1, §3.
- **[`as-built-input.svg`](diagrams/as-built-input.svg)** — where a keystroke
  goes. Look at it for the order the steps happen in, `Owner::ALL` and what each
  owner claims, the guard that stops a bare key leaking past whoever owns the
  keyboard, the four trie levels, and the `before_move`/`after_move` pair every
  grid verb runs between. §2, §7.
- **[`as-built-layout.svg`](diagrams/as-built-layout.svg)** — the tree and what
  hangs off it. Look at it for what a `Split` and a `Leaf` carry, the second
  layer the floats add and the trap that sets, the per-pane maps and why they
  are pruned together, the three surfaces a pane can draw, and what does and does
  not reach `tree.json`. §1, §5, §6.

**These four illustrate the DESIGN**, not the build —
`docs/planning/console-plugins.md`, parts of which are deliberately not
implemented (there is no middleware stack, no materialised `Table` per topic and
no task DAG). Read them for where this is going, and the three above for where
it is. Their index, with what to look at each one for, is in that plan's own
*Diagrams* section: [`console-bus.svg`](diagrams/console-bus.svg),
[`console-node-lifecycle.svg`](diagrams/console-node-lifecycle.svg),
[`console-registry.svg`](diagrams/console-registry.svg),
[`console-pane.svg`](diagrams/console-pane.svg).

All seven share one visual language: amber = a node (an OS process), blue = the
bus or the host, teal = data derived from points, purple = a pane and its view,
grey = the manager or the control channel, rose = manifest-driven UI, dashed
sand = state on disk, red = a refusal, a guard or a trap.
