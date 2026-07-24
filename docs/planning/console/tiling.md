# Tiling core — i3's internal architecture, copied

Spec only (build on hold). This transliterates i3's internals onto the
console: same tree, same focus model, same command discipline, same
normalization invariants. Where i3 keeps state in memory, we keep it in
entity records — that is the only deliberate divergence.

## 1. The tree (i3: containers; ours: `Tile`)

```rust
enum Tile {
    Split {
        layout: SplitLayout,        // Rows | Cols | Stacked | Tabbed
        children: Vec<Tile>,
        weights: Vec<u16>,          // ppt, always sums 1000 (i3 percents)
        focused: usize,             // per-container focus memory (i3's key idea)
    },
    Leaf(Widget),                   // content ONLY at leaves
}

struct Widget {
    kind: WidgetKind,               // Bots | Brokers | Flow | Activity | Alerts
                                    // | Records{type_name} | Detail{record_id} | …
    config: BTreeMap<String, Value>,// per-widget config (type, filter, sort, seed)
    state: WidgetState,             // cursor/scroll — runtime, NOT persisted
}
```

**Named tab containers, not workspaces (decided 2026-07-29, supersedes
workspaces-as-records):** i3's Tabbed layout already gives us
"workspaces" — any `Split` may carry `name: Option<String>` (+ optional
`required_permission`), and the ROOT of the one tree is a `Tabbed` split
whose named children are the former sections. The tab row is not chrome:
it is the root container rendering its tabs. Tabs nest anywhere (tabs
inside tiles inside tabs, exactly i3). **Numbered tab-jumps are OPTIONAL (decided 2026-07-30), off by default.**
This frees bare digits to be vim COUNTS (resolves the count-vs-jump
ambiguity — digits are never standalone commands, exactly like vim).
Tab navigation instead: `g t` / `g T` next/prev (vim tab motion) and
`:tab <name>` fuzzy. An operator who wants i3-style number jumps opts in
via the keybinding config, choosing a leader so digits stay counts —
e.g. `{ "keys": "g 1", "action": "tab 1" }` or `{ "keys": "<leader>2" }`.
The console never seeds bare-digit tab bindings.

**Number sequences address the tree by PATH.** When number-jumps are on,
a run of digits after the leader descends nested Tabbed containers level
by level: `<leader> 3 1 2` = root tab 3 → its tab 1 → its tab 2 (like a
menu code). Each digit picks a child of the currently-addressed Tabbed
container and, if that child is itself Tabbed, the next digit descends
again; a non-Tabbed child ends the path (extra digits ignored, which-key
shows the dead end). Enter/timeout commits; the leader keeps digits
disjoint from counts. Out-of-range digit at any level = no-op, path held.

**Without number-jumps, tabs are reached three ways:**
1. **Keyboard motion** — `g t` / `g T` cycle next/prev among the focused
   Tabbed container's children (vim tab motion); `Ctrl-w` focus into a
   Tabbed leaf then `g t` descends. This is the always-available default.
2. **Fuzzy** — `:tab <name>` jumps to any named tab anywhere in the tree
   (the search substrate is tab names, unique-per-container).
3. **Mouse** — clicking a tab in a Tabbed container's tab strip activates
   it and moves focus there; clicking a widget focuses it. Mouse is
   captured via crossterm's mouse events, additive to the keyboard — the
   console never REQUIRES the mouse (SSH/tmux-safe), but supports it.
   (Click = focus/activate only; drag-to-rearrange is out of scope — the
   `Ctrl-w` grammar owns structural edits.) Persistence collapses to ONE
`view` record holding the whole tree.

**Blank start (decided 2026-07-29): no seeds.** A fresh store boots to a
BLANK SCREEN — an empty root container, nothing else, like bare vim/i3.
A transient splash line ("Ctrl-w n add widget · : search · F1 help")
shows until the first keypress; after that, everything on screen is
something the operator placed. The former 8 defaults survive only as an
optional template (`:tabs default`), never auto-applied. The danger
banner (kill-trip / live-armed) still overrides blankness.
Invariants: the root stays Tabbed with ≥1 child; every widget kind stays
reachable via picker/search. Each container restores its own focus path
(per-container markers already give this for free).

**No footer (decided 2026-07-29):** chrome is ONE row — the workspace
tabs. No persistent bottom bars: `:` summons a transient command line
(vim-exact), status messages appear bottom-left and fade, pending-key +
which-key popups carry discoverability, and the truth strip
(mode/kill/equity) is a WIDGET placed in workspace trees (seeded into the
defaults). Hard exception: KILL TRIPPED or a live-armed broker forces a
persistent one-line danger banner — safety outranks minimalism.

## 2. Focus = a path of markers (i3's per-container focus memory)

No global focused-widget pointer. Every `Split` remembers `focused`
(index of the last-focused child). The globally focused leaf is the walk
root→leaf following markers. Consequences we must reproduce exactly:

- Switching tabs lands on that container's remembered leaf.
- `focus <dir>`: ascend until an ancestor's orientation matches the
  direction and a sibling exists that way; step to the sibling; descend
  ITS markers to a leaf. (Never "next in vec order".)
- Focusing a leaf updates the marker at every ancestor on its path.

## 3. Normalization invariants (run after EVERY mutation)

i3's tree can't be corrupted because it re-normalizes; ours must too:

1. A `Split` with one child is replaced by that child (flatten).
2. A `Split` with zero children is removed from its parent.
3. `weights` renormalize to sum 1000 whenever children change.
4. `focused` clamps to a valid index.
5. Nested same-orientation splits merge (Rows in Rows → one Rows).

`fn normalize(tile) -> Tile` is pure and property-tested: any sequence of
random commands leaves a valid tree.

## 4. The command language (i3: one dispatcher; ours: the Intent funnel)

Every mutation is a `TileCmd`, whether from a key, a `keybinding` record,
or (later) the HTTP API — the i3 IPC equivalence:

```rust
enum TileCmd {
    Focus(Dir),          // mod+h/j/k/l
    Move(Dir),           // mod+H/J/K/L — swap with neighbor or push across split
    Resize(Dir, i16),    // ± ppt against siblings (i3 "resize grow width 5 ppt")
    Split(SplitLayout),  // wrap focused leaf in a new Split (i3 split h/v)
    Layout(SplitLayout), // change the PARENT's layout (i3 layout toggle)
    Close,               // remove focused leaf → normalize
    Add(WidgetKind),     // widget picker → insert as sibling of focused
    TabNext, TabPrev,    // g t / g T within the focused Tabbed container
    TabGoto(TabRef),     // :tab <name> | a committed number-path
    NewTab, CloseTab, RenameTab(String),  // tab lifecycle (: commands)
}
```

**Keys: neovim window grammar, not an i3 mod key** (decided 2026-07-27 —
terminals eat Alt combos; `Ctrl-w` passes cleanly and is trader-adjacent
muscle memory). `Ctrl-w` enters a pending state (shown in the status row,
vim-style); the next key completes the command:

```
Ctrl-w h/j/k/l    Focus(dir)            Ctrl-w s / v     Split(Rows/Cols)
Ctrl-w H/J/K/L    Move(dir)             Ctrl-w q         Close
Ctrl-w + / -      Resize(±50 ppt)       Ctrl-w n         Add → widget picker
Ctrl-w < / >      Resize width          Ctrl-w =         equalize weights
Ctrl-w t / T      Layout(Tabbed/Stacked)  [count]Ctrl-w+  vim counts scale resize
Esc               cancels pending      Ctrl-w ?  /  F1   help overlay
```

**The keymap is a sequence TRIE (vim-nested, decided 2026-07-28):**
bindings are key SEQUENCES, not single keys — resolved through a prefix
trie per mode with a pending state. `Ctrl-w` is just one branch (not a
special case), `dd` becomes a real sequence, counts prefix any sequence,
and `keybinding` records express sequences ("keys": "ctrl-w h", "g g").
Any prefix that lingers shows its which-key completions.

The trie parses the FULL vim grammar: `[count] [operator] [count] motion`.
Motions (widget-internal): `j k` lines · `gg G` first/last · `H M L`
viewport · `Ctrl-d/u` half-page · `{count}motion` multiplies · `/` search
then `n N` next/prev. Operators compose over motions where sane:
`d2j` marks the selection then asks ONE confirm (the friction ladder
survives composition — a bigger range is never cheaper), `y` yanks record
ids to a register for `p` paste-into-picker (link/relate flows). No
operator ever composes onto money-path commands.

**Help is a binding, generated, and which-key'd:** `Ctrl-w ?` (and F1 from
anywhere, as today) opens the help overlay with a TILE section rendered
from this same binding table — it cannot drift. And if the `Ctrl-w`
pending state lingers past ~600ms, a which-key popup lists the available
completions with one-line meanings (vim/which-key style), so the window
grammar teaches itself. Both the binding and the delay are
`keybinding`/`theme`-record configurable.

Inside the focused widget, plain vim keys keep their meaning (j/k cursor,
/ filter, Enter open) — exactly vim's buffer-vs-window split. Everything
above is `keybinding`-record overridable (mode: "tile").

Dispatch: key → pending `Ctrl-w` state → `TileCmd` →
`apply(tree, cmd) -> tree` (pure) → normalize → persist.
`Move` semantics copied from i3: same-orientation parent ⇒ swap with the
directional sibling; orientation boundary ⇒ pop out of / push into the
neighboring container at the split point.

## 5. Render = pure function of the tree (identical to i3)

Walk the tree each frame: `Split` divides its Rect by `weights`
(ratatui `Layout` with `Constraint::Ratio(w, 1000)`), `Stacked`/`Tabbed`
give the full Rect to the focused child plus a one-line title/tab strip,
leaves render their widget. Focused leaf = accent marking. Min-size rule:
a Rect below a widget's minimum renders a one-line "too small" cell
rather than corrupting tables.

## 6. Persistence — LOCAL FILE, not the DB (revised 2026-07-30)

The entire tree (containers, names, weights, widget kinds+configs) is
saved to the LOCAL USER CONFIG FOLDER, not the entity store: platform-
aware via the existing paths layer (`directories`), e.g.
`~/.config/quant/console/tree.json` (+ `state.json` for focus path /
active tab). Written atomically on every mutation — crash loses nothing.
Layout is per-user, per-machine by definition; it does NOT travel through
the DB. Theme + keybinding records stay in the store (shared/remote);
only the spatial arrangement is local. Layout edits therefore bypass the
GraphOp funnel — they are local file writes; widget CONTENT mutations
still funnel through GraphOps as ever. `:tabs default` seeds the file.

The JSON shape (settles the open question) — versioned, splits and
leaves mutually exclusive, weights ppt:

```json
{ "version": 1,
  "tree": {
    "split": "tabbed", "name": null,
    "children": [
      { "split": "cols", "name": "monitor", "weights": [700, 300],
        "focused": 0,
        "children": [
          { "widget": "bots", "config": {} },
          { "widget": "records", "config": { "type": "asset",
                                             "filter": "", "sort": "name" } }
        ] },
      { "widget": "script", "name": "funding",
        "config": { "script": "funding-monitor" } }
    ],
    "focused": 0 }
}
```

Unknown fields are ignored (forward-compatible); a malformed file renames
to `tree.json.bad` and boots blank — never a crash.

## 6b. (superseded) the earlier record-based notes

- Tree shape + widget kinds/configs serialize into the Section's `view`
  record (JSON in props) — written through the GraphOp funnel after every
  mutation; crash loses nothing.
- `WidgetState` (cursors, scroll) is runtime-only, except the focus path
  and active Section, which land in `console-state` (startup restore §
  in design.md).
- i3's `append_layout` analog: seeding a `view` record over HTTP places
  widgets programmatically.
- The i3 IPC tree-dump analog is free: the record IS the tree.

## 7. Deliberately NOT copied

- Floating windows (a modal overlay already covers pickers/help).
- Multi-output logic (one terminal = one output).
- Marks/scratchpad (later, if ever; `:` search covers jump-to).

## 8. Build stages (unchanged, on hold)

1. `Tile` tree + focus markers + directional focus + normalize (pure, tested).
2. `TileCmd` verbs + mod layer keys.
3. `view`-record persistence + startup restore.
4. MONITOR's fixed grid becomes the default `view` record; Records panes
   become widgets, completing "any panel tiles anywhere".

## 9a. Keybindings live in the LOCAL CONFIG, i3-style (revised 2026-07-30)

Bindings are defined in configuration settings like i3: a declarative
file in the user config folder (next to tree.json), e.g.
`~/.config/quant/console/keybindings.json` —
`{ "mode": "records", "keys": "g d", "action": "detail" }` entries feeding
the sequence trie. This SUPERSEDES keybinding-as-DB-records (theme stays
in the store). Precedence, strict: **user config file > script-published
bindings > built-in defaults** — a script may extend, never silently
steal the operator's keys.

## 9b. Scripted plugins — .rhai loaded from a directory

Scripts provide FOUR things, all as registrations over the TEA core
(neovim-style API surface, decided 2026-07-30):

1. **Components** — custom widgets to place in container leaves
   (`meta`/`view`/`on_key` contract below).
2. **Actions** — `ctx.command("flows", …)` entries in the `:` registry.
3. **Keybindings** — `ctx.keymap(mode, keys, action)`, subordinate to the
   user's config file (precedence above).
4. **DAG updates** — `ctx.submit(entity_op)`: entity/relation writes to
   the server's entity API, which the engine watcher reconciles into the
   live trading DAG. Same funnel, same auth as the operator's token, and
   the server's safety walls hold unchanged: reserved output types stay
   compiled-trusted-only, real-money arming remains operator-CLI-only —
   a script can reshape the no-money graph, never execute or arm.
5. **Tree control** — `ctx.tile(cmd)` / `ctx.focus(target)`: scripts may
   mutate the layout tree and move the operator's focus (e.g. a "triage"
   action that assembles a debugging workspace, or jump-to-widget on an
   event). Guardrails: these are `TileCmd` REQUESTS through the same
   update loop (never direct tree access); focus moves are REFUSED while
   a form/text input owns the keyboard (no focus stealing mid-keystroke);
   every script tree/focus mutation lands in the ops log; the user config
   can deny tree control per script (`"tree_control": false`); the danger
   banner is untouchable.


Same pattern as the dataflow engine's directory-loaded .rhai nodes: a
widgets directory (`[console].widgets_dir`, default `data_dir/widgets/`)
is scanned at startup and on F5; each `*.rhai` file defines one widget
kind that appears in the `Ctrl-w n` picker alongside built-ins, per-type
records widgets, and custom views.

A widget script implements up to three functions:

```rhai
fn meta()            // #{ name: "funding-monitor", min_w: 24, min_h: 4,
                     //    refresh_secs: 5 }
fn view(ctx, cfg)    // returns DATA, not drawing: an array of rows —
                     //   #{ cells: [#{ text, align, tone }] }
                     // tone ∈ text|muted|accent|ok|warn|danger —
                     // interpreted by the SAME table/theme engine as
                     // built-ins (Components/Elements levels)
fn on_key(key, ctx, cfg)  // optional: widget-internal keys; may return
                          //   a nav action or a GraphOp request
```

Sandbox and safety:
- Scripts describe views; they never draw, never touch the terminal.
- `ctx.get(path)` is the ONLY data access — routed through the console's
  authenticated client, so a script can read exactly what the operator's
  token can read; no filesystem, no raw network, Rhai op-limits apply.
- Mutations from `on_key` return GraphOp *requests* that flow through the
  standard funnel (status line shows them like any other op) — a script
  cannot bypass the friction ladder, and money-path routes stay excluded.

Persistence: `WidgetKind::Script{name}` + its `cfg` map serialize into
`view` records like any widget; a missing script at restore renders a
"script not found" cell, never a failure.

## 9. Entity traversal WITHOUT push/pop (deck retired)

The former yazi-style push/pop deck is retired — superseded by the tree.
Traversal is plain master–detail with tiles: Enter on a record in a
Records widget targets a `Detail{record_id}` widget (created as a
sibling if none exists, else the nearest Detail tile updates in place);
Enter on a relation edge in a Detail widget retargets a Records widget
to the related set. Walking the graph REUSES tiles instead of growing a
column stack — history comes from Esc (each widget remembers its previous
target), not from layout shape. The `Pane::Deck` code is removed when the
tiling build lands (stage 4).
