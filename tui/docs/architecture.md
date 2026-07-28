# The console's architecture

`quant-tui` is a **client**, not an engine. It reads and writes through the
control plane of a running `quant serve` and cannot open the catalogue, the
event store or the auth database — the crate that knows how to do those things
is deliberately not a dependency. That single constraint is why the crate has
219 dependencies instead of 594, and it is worth defending in review: a `use
quant::…` in this crate is an architectural regression, not a convenience.

Two binaries:

| Binary | What it is |
|---|---|
| `quantui` | the operator console (`src/console/`) |
| `quantui-mock` | a seeded fake server so the console is developable with no engine (`src/mock/`, see [development.md](development.md)) |

---

## 1. The shape

```
             ┌── keys ──┐                    ┌─ persist.rs ─→ layout.json
             │          ▼                    │
  crossterm ─┤      tiling.rs ──── tree ─────┤
             │      (the App)                │
             └── mouse ─┘   │                └─ render.rs ─→ ratatui frame
                            │                        │
                            ├─ fetch.rs ─→ HTTP ─→ quant serve
                            │                        │
                            └─ store: HashMap<leaf id, Box<dyn Widget>>
```

- **`tile.rs`** — the tree. Splits (`Rows`/`Cols`/`Tabbed`/`Stacked`) and leaves.
  Pure data; every layout operation is a method on it.
- **`tiling.rs`** — the App. Owns the tree, the widget store, all transient UI
  state, and the event loop. It is large; §5 says what that costs.
- **`render.rs`** — the draw walk. A pure function of the tree plus a `Ctx`.
- **`widget/`** — the widget trait and the built-ins. `data` is the
  source-backed grid — point it at a data source and it shows whatever that
  source returns; it is what the SOURCE tab configures. It shipped as `source`,
  which is still accepted so saved layouts load, but that name was one letter
  from `sources` (the supervisor's status board) and shared its word with the
  config editor's SOURCE tab. A widget declares
  what data it needs, renders semantic rows, and answers keys; it never draws.
- **`grid.rs`** — the table engine seven widgets share (cursor, filters,
  highlights, alerts, column order, windowing).
- **`config_modal.rs`** — the per-widget editor (SOURCE / FILTERS / ALERTS /
  ACTIONS / KEYMAP). SOURCE is two stacked sections: the query, and the RESPONSE
  the source sent back — a status line over the payload itself. Pick a source,
  write a query, read the answer.
- **`source/surreal.rs`** — the `surrealdb` driver. Posts SurrealQL to the
  server's HTTP `/sql` endpoint; a CLIENT, not an embedded engine, because an
  embedded handle cannot be pointed at the database a running server already has
  open and the `surrealdb` crate would undo this crate's whole dependency
  argument. Sends the response back verbatim for the SOURCE tab to draw.
  The console's OWN database is one switch — `[database] enabled` in
  `settings.toml` — and is synthesised into the source list rather than written
  out in `sources.toml`: its address is not a question the operator should have
  to answer about the application's own store. An entry they write under the
  same name wins. `sources.toml` remains the way to reach some OTHER SurrealDB,
  and is the only one of the two that takes credentials.
- **`activity.rs`** — a small per-source ring of timestamped lines. The
  supervisor's `State` is ONE value that overwrites (retry 3 replaces retry 2, a
  recovery erases the failure), so without this the transitions are kept
  nowhere. Timestamps are formatted by the caller, as `chrome::Status` takes its
  clock, so nothing here calls `now()` and tests hand it literals.
- **`chrome.rs`** — status bar, `:` line, completion popup, which-key drawer.

## 2. The rules that hold it together

**Widgets declare, the renderer draws.** A widget returns `Vec<Row>` of semantic
cells with *tones* (`Focus`, `Danger`, `Muted`), never styles. One theme decides
what a tone looks like. This is why a theme change needs no widget edits — and
why `Tone::Focus` can mean "the cursor row, in a pane that has the keyboard"
without a single widget knowing whether its pane does. `render::tone_style`
takes that flag and is the only place that resolves it (`Theme::cursor_on`).
Meaning tones — ok, warn, danger — deliberately do NOT dim: a breach is a breach
in a pane you are not looking at.

**The cursor is a row, not a position.** The grid stores the row's key and
resolves it to an index against the rows in hand — in `render`, in every key
handler, and at both ends of a visual selection. A positional cursor drifted
under a streaming source (which prepends), so the bar crawled off the operator's
row and `y` submitted rows they had never highlighted. When the row genuinely
disappears, the clamped index is the fallback.

**Rules compare values, not renderings.** A `GridCell` carries the number it
displays, and `filters`/`highlights`/`alerts` order by that number. Comparing
the formatted text is wrong in a way that looks right: a return rendered
`+2.10%` does not parse as a float, so `return lt 0` fell through to bytewise
ordering — where `+` sorts below `0` — and matched every profitable run.
Formatting is presentation; comparison is data. A cell whose host declared no
value falls back to parsing its text (`$1,200.00`, `+2.10%`), and only genuine
words are ordered lexicographically.

**A rule is validated where it is written, and never deleted behind the
operator's back.** The three rule kinds resolve columns at apply time and fail
differently when a column is missing — a filter matches everything, an alert
never fires, a highlight tones nothing — so `commit_rule` checks the typed rule
against the LIVE columns and refuses it on the prompt line, keeping the text and
saying why. A rule the console cannot parse at all is kept verbatim and written
back out (`Grid::unparsed`) with a notice: dropping it on load and re-emitting
the array on the next unrelated edit silently garbage-collected operator rules
off disk.

**State is derived wherever it can be.** The config editor is shown exactly when
a widget reports `edit` mode — there is no `modal_open` flag that could disagree
with the widget about whether it is being edited. Same for the which-key drawer
(open when a key sequence is pending) and the danger banner.

**One definition per idea.** Where the same concept appeared twice it has been
collapsed to one function, and the comment on it says what went wrong before:

| One thing | Used by |
|---|---|
| `render::leaf_label` | the pane border and `:rename` |
| `render::danger` | the border tint and the declared-mode rule |
| `config_modal::render_scrolled` | every tab body |
| `config_modal::Picker` | every list the editor drops down |
| `WidgetMeta::grid()` | all seven grid-backed widgets |
| `command::ALL` | `:` dispatch, `:commands`, and key bindings |
| `Widget`'s grid defaults | every grid-backed widget's keys/mouse/config/mode |

**A grid widget inherits the grid contract; it does not copy it.** A widget says
what it is (`grid()`, `grid_mut()`, `grid_data()`, `grid_source()`) and the trait
defaults supply keys, polling, clicks, the wheel, the area, the mode chrome, the
config and raw-key capture. These were copied per widget, and each omission
broke that feature silently for that widget alone: the mouse was dead over
`mock`/`source`/`sources`, their search buffers were eaten by the app's key
leaders, and `source`/`sources` reported `edit` mode with no config to draw — so
the widget that tells the operator to "open the config and pick one" could not be
configured at all. `notices` is the one deliberate opt-out (its rows are the
alerts, so evaluating rules there is a feedback loop), and it says so.

**Money-path signals only ever get louder.** A widget's stored config can declare
`TRAIN`/`TEST`/`PAPER`/`LIVE` via its `mode` key, and that declaration can
*raise* the border's alarm but never lower it (`render::danger`). The editor for
it is gone — `data_mode`, which a widget derives from its own data, was always
the authoritative half — but the signal a layout file carries still reads. A
config file must not be able to paint over what the broker state actually says.

**Input ownership is a VALUE, not an ordering.** `Owner::ALL` is the precedence
list — `Help`, `Rename`, `Palette`, `CommandLine`, `Form`, `Relations`, `Picker`,
`ActionMenu`, `Dropdown`, `TextField`, `WidgetRaw` — `overlay_active` is the
per-owner predicate, and `App::input_owner()` is the first active entry (or
`Owner::None`). `handle_key` dispatches on it. **Every shortcut lives under
`Owner::None`**, so it is structurally unable to fire while anything is typing.

**And the PAINTER reads the same list.** `overlay_layers()` is `Owner::ALL`
reversed, so whoever holds the keyboard is painted last and nothing covers them.
Drawing used to be a separate hand-ordered sequence of `if …is_some()` calls
whose order *was* the z-order, with nothing tying it to the precedence list — and
the two disagreed in three places. An owner active but not drawn is a frozen
console, and an owner drawn under something else is a keystroke going somewhere
the operator cannot see; both have shipped. `Owner::layer` maps owners to what
draws them, which is not one-to-one: the config editor draws its own dropdown and
its query box, and a rename and a raw-capturing widget draw in place rather
than as overlays.

This used to be a chain of twenty `if … { return }` blocks whose correctness was
the order they happened to sit in, with nothing anywhere stating what the order
meant. Two bugs came out of exactly that: `E` (detach) sat above the rename
buffer, so renaming a pane "Exchange" detached the editor and ate the letter;
the rail's mnemonics sat above the key-sequence trie, so `Ctrl-w h` meant "go to
HELP" instead of "focus left". In both, a thief ran first and returned, the real
owner never saw the key, the compiler was happy and every test passed.

Two things it does not cover, on purpose:

- A **pending key sequence** is not ownership — it is a leader mid-flight, so
  `Dropdown` and `WidgetRaw` stand aside while one is building and the trie gets
  its second key.
- Anything the editor binds also checks `editing_keys` for the same reason.

`no_shortcut_fires_while_anything_owns_the_keyboard` asserts the rule itself
across every owner, rather than one bug at a time.

**The pointer asks the same question.** `modal_open()` — which gates clicks and
the wheel — is *derived* from `input_owner()` rather than listing the owners
again. It used to be its own list of `is_some()` checks, and the two drifted the
moment a buffer was added: the rename and query fields owned every key but no
clicks, so a click moved focus out from under a half-typed query and the
text committed to whichever widget was clicked. One question, three devices.

## 3. Configuration

Seven optional files under `<config>/console/`, `--config DIR` overriding where
that is. All follow one contract — read if present, defaults if not, a malformed
one warns rather than refusing to start — and all are **seeded on first run** by
`config::ensure`, from the one table in `config::all` that every consumer reads.

| File | Holds |
|---|---|
| `settings.toml` | console behaviour (`slide_ms`, `keys_height_pct`) |
| `theme.toml` | colours, border type, which edges are drawn |
| `sources.toml` | the data sources a grid can be pointed at |
| `keybindings.toml` | an overlay on the built-in bindings |
| `commands.toml` | the operator's own words for what a command does |
| `actions.toml` | what `Enter` offers on a grid's selection |
| `middleware.toml` | layers in the path of every action event |

**TOML, because these are HAND-EDITED and JSON cannot carry a comment.** Nobody
ever chose JSON — `serde_json` was already a dependency for the wire format, so
config cost nothing — and the tell was `theme::default_file` carrying a comment
in the *source* apologising that it could not put one in the file. No flag day:
`.toml` wins if present, `.json` is read if not, nothing rewrites either, and
only `.toml` is ever seeded.

Seeding never changes behaviour: what is written is what would have been used,
held by a test that loads each seeded file back and compares it to the built-in
defaults. `theme.toml`, `commands.toml`, `actions.toml` and `middleware.toml` are
seeded **entirely commented out** on purpose, and `keybindings.toml` binds
nothing — they are overlays, and an active line PINS the value: a later change to
a built-in default would never reach an operator who had started the console
once, and they would have no way to know why. `theme.toml` shipped
`border_type = "plain"` uncommented and did exactly that. A class test walks
`config::all` and refuses an active setting in any file marked as a template.

## 4. Persistence

The layout file is the console's only durable state: the tree, each leaf's name,
and each widget's config (source, SQL, filters, highlights, alerts, mode,
refresh, description). Written atomically (temp file + rename) under a
single-instance lock; a second console runs read-only rather than fighting over
it. Grid edits reach the tile as they are made via `SetConfig`, so SAVE is a
commit point, not a transaction boundary.

## 5. Known architectural problems

Written down because they are real, not because they are urgent.

### 5a. `tiling.rs` is ~6,700 lines and holds every piece of UI state

The App struct carries the tree, the store, and around thirty transient fields
(`cmdline`, `find`, `form`, `picker`, `confirm`, `rename`, `query_edit`,
`config_scroll`, …).

**Half fixed.** Which of them *answers a key* is now decided in one place
(`input_owner`, §2), so the ordering of `handle_key` is no longer load-bearing
and shortcuts cannot fire out of a text buffer. What remains is that two of those
fields can still be `Some` at once — ownership is *derived* from the state rather
than *being* the state. Folding them into the enum itself
(`Focus::Renaming(Rename)`, `Focus::CommandLine(String)`, …) would make the
illegal states unrepresentable rather than merely unreachable. That is a bigger
job: ~30 fields move and the borrow checker objects to match arms holding
`&mut self.focus` while calling `&mut self` methods.

### 5b. ~~Editor state is global, but several editors can be open~~ — fixed

All of it — tab, which PANE has the keyboard, scroll, dropdown, query buffer —
is now one `EditorState` per leaf. The FOCUSED editor's copy lives in the App's own
fields (it is the one taking keys, and a map lookup on every keystroke would be
noise); every other editor's is parked in `editors: HashMap<u64, EditorState>`
and swapped on focus by `sync_editor_focus`.

That swap is called at the start AND end of both `handle_key` and `handle_mouse`
— the end matters because the key just handled may be *what moved focus*
(`Ctrl-w l`), and the next reader must not see the state of the pane that was
left. Parked entries are dropped when a leaf stops editing, so a leaf id reused
by a later pane cannot inherit an editor.

### 5c. The layout tree has one `name` per node, and a leaf can be a tab

When a pane sits directly under the root tab strip, that leaf *is* the tab, so
`tab_label` falls back to its name — renaming the widget renames the tab. It is
consistent (there is one name because there is one node) but it makes
`:rename tab` and `:rename widget` the same operation in that one shape.

### 5d. The refresh interval is per-widget but the poll is global

Each widget declares a refresh interval; fetches are coalesced across widgets by
route, so the console polls at the *fastest* interval any visible widget asks
for. A widget can speed the poll up but never slow it below the 3s default, so
one forgotten `1h` cannot stall the others. A genuine per-widget cadence needs
per-route timers in `fetch.rs`.

### 5e. Hit maps are rebuilt every frame and read on the next event

`leaf_hits`, `config_tab_hits`, `config_btn_hits` describe the frame just drawn.
A click arriving after a resize but before a redraw is tested against stale
rectangles. In practice the redraw wins the race; the correct fix is to
invalidate the maps on resize.

### 5f. ~~The float is centred on the whole frame~~ — fixed

A detached editor now centres on the layout BODY, not `f.area()`, so it can no
longer land on the status bar or the danger banner riding in it. Held by
`a_floating_editor_never_covers_the_status_bar` down to a 40×10 terminal.

## 6. Testing

293 tests in the console crate, 32 in the mock. Three habits worth keeping:

- **Layout arithmetic is unit-tested separately from drawing**, because a bad
  `Rect` is a panic that leaves the terminal in raw mode.
- **Rendering is asserted against a `TestBackend` string**, so a test says what
  the operator would see rather than what a function returned.
- **The mock's payloads are asserted against what the widgets parse.** The two
  binaries cannot check each other at compile time, so
  `payloads_carry_exactly_the_keys_the_widgets_read` does it instead — it has
  already caught two real contract bugs.
