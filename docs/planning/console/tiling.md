# Tiling core — i3's internal architecture, copied

Spec only (build on hold). i3's internals transliterated onto the console:
one tree, per-container focus, one command language, normalize-after-every-
mutation. This doc is the single source of truth for layout; where it once
disagreed with earlier notes or `design.md`, this doc wins (the review of
2026-07-30 found and this rewrite removed those contradictions).

## 1. The tree

```rust
enum Tile {
    Split {
        layout: SplitLayout,        // Rows | Cols | Stacked | Tabbed
        name: Option<String>,       // any container may be named (tabs use it)
        required_permission: Option<Permission>, // DISPLAY hint only — see §7
        children: Vec<Tile>,
        weights: Vec<u16>,          // ppt, sums 1000 (Tabbed/Stacked ignore)
        focused: usize,             // index of last-focused child
    },
    Leaf {
        name: Option<String>,       // a leaf can be a named tab too (§2.3 fix)
        widget: Widget,
    },
}

struct Widget {
    kind: WidgetKind,               // Truth | Bots | Brokers | Flow | Runs
                                    // | Alerts | Records{type} | Detail{id}
                                    // | Script{name} | Form{…} (transient, §8)
    config: BTreeMap<String, Value>,
    // runtime-only, never serialized:
    state: WidgetState,             // cursor/scroll/filter, per-instance
}
```

The whole UI is ONE tree. The root is `Tabbed`; its named children are the
tabs (the "sections" concept is gone — a tab is just a named child of the
root Tabbed container). Tabs nest anywhere. Both `Split` and `Leaf` may
carry a `name`, so a single widget can be a root tab without being wrapped
(fixes the review's Leaf-naming contradiction).

### Root exemption (fixes review 2.1)

Normalization invariants 1–2 (§3) do **not** apply to the root. The root is
always a `Tabbed` `Split`; it may legally hold **zero** children — that is
the blank-start state, an empty tab bar and nothing else. `Close` on the
last child leaves an empty root, never flattens it away. Everything else in
the tree obeys the invariants.

## 2. Focus — a pointer path, not an index

Every `Split` remembers which child was last focused. Critically this is a
**stable child reference, not a bare `usize` index** (fixes review 2.2): on
the in-memory tree it is a pointer/handle to the child node; on disk it
serializes as the child's position, but after any structural mutation the
focus is re-derived from the surviving node, never from the stale integer.
Normalization (flatten, merge, close) therefore moves focus to the node the
operator was actually on, not to whatever now sits at the old index.

- Switching tabs lands on that container's remembered leaf.
- `focus <dir>`: ascend until an ancestor's orientation matches the
  direction and a sibling exists that way; step to the sibling; descend
  ITS markers to a leaf. Never "next in vec order".
- Focusing a leaf re-marks every ancestor on its path.
- **One source of focus truth** (fixes 6.3): the focus path lives in the
  tree's `focused` markers only. There is no separate `state.json` focus
  copy; `state.json` holds only the active-tab hint and is advisory.

## 3. Normalization invariants (run after EVERY non-root mutation)

1. A non-root `Split` with one child is replaced by that child (flatten),
   composing the removed split's focus onto the survivor.
2. A non-root `Split` with zero children is removed from its parent.
3. `weights` renormalize to sum 1000 whenever children change **and after
   every `Resize`/equalize** (fixes 2.4): a weight clamps to `[MIN_PPT,
   1000-MIN_PPT*(n-1)]` before renormalizing, so no sibling underflows;
   `=` equalize distributes 1000 with the remainder on the first children
   (`1000/3 → 334,333,333`) so the sum invariant always holds.
4. `focused` re-derives to the surviving focused node (see §2), never a raw
   clamp.
5. Nested same-orientation splits merge (Rows in Rows → one Rows), splicing
   grandchildren and re-deriving the parent focus to the same node.

`fn normalize(&Tile) -> Tile` is pure and **property-tested**: for any
sequence of random `TileCmd`s from any start tree, the result satisfies all
invariants AND keeps the focused node reachable and unchanged-in-identity
where it still exists. Root exemption (§1) is part of the stated invariant.

## 4. The command language

Every mutation is a `TileCmd`, from a key, the keybinding file, a `:`
command, or a script request (§9) — one dispatcher, the i3-IPC equivalence.

```rust
enum TileCmd {
    Focus(Dir), Move(Dir), Resize(Dir, i16), Equalize,
    Split(SplitLayout), Layout(SplitLayout),
    Close, Add(WidgetKind),
    TabNext, TabPrev, TabGoto(TabRef),
    NewTab, CloseTab, RenameTab(String),
}
```

`Move` (i3 semantics): same-orientation parent ⇒ swap with the directional
sibling; orientation boundary ⇒ pop out of / push into the neighbouring
container. At the root with no neighbour, `Move` **wraps the leaf in a
named Split** rather than producing a nameless root child (fixes 2.3). The
first `Add` on the empty root inserts the widget as the root's first child
(no "sibling of focused" needed — there is no focused leaf yet; fixes 2.4).

### Keys — neovim window grammar over a sequence trie

`Ctrl-w` is one branch of a per-mode prefix trie (not a special case);
`dd`, `gg`, `gt` are ordinary sequences. The trie parses vim grammar
`[count][operator][count]motion`. Defaults:

```
Ctrl-w h/j/k/l  focus dir     Ctrl-w s/v   split rows/cols   Ctrl-w q  close
Ctrl-w H/J/K/L  move dir      Ctrl-w n     add (picker)      Ctrl-w =  equalize
Ctrl-w +/-/</>  resize        Ctrl-w b/B   tabbed/stacked    Ctrl-w ?  help
gt / gT         tab next/prev  :tab <name> fuzzy tab
```

Resolved ambiguities (review §1):

- **Digits** are vim counts only; bare-digit tab jumps are never seeded
  (§1). Number-path tab addressing is opt-in behind a leader.
- **`n`** = "next search match" inside a widget (vim). "New record" is
  `Ctrl-w n`-style creation via the picker, or the `:new` / `o` binding —
  `n` never means new (fixes 1.2). The old single-key `d` delete is
  **removed**; delete is `dd` (operator+motion), so `d` is only ever the
  operator prefix (fixes 1.2).
- **Esc precedence, in order** (fixes 1.3): (1) cancel a pending trie
  sequence/count if one is building; else (2) cancel active text entry
  (filter/form field) without leaving the widget; else (3) close a modal
  overlay (picker/help); else (4) pop widget history (Detail/Records
  back-target). Esc is **forbidden inside user-defined sequences** (a lone
  ESC byte is timing-ambiguous in terminals) — the keybinding loader
  rejects any sequence containing Esc.
- **Tabbed/Stacked layout** verbs use `Ctrl-w b` / `Ctrl-w B` (not `t/T`,
  which are tab-motion in vim).

### Insert vs. normal — the text-entry boundary (fixes 8.2)

A widget is in **insert state** while a text field owns the keyboard (a
filter box being typed, a form field). In insert state the trie is
**bypassed**: printable keys, Backspace, and Esc(→leave insert) go to the
text; `Ctrl-w` deletes the previous word (terminal convention), it does
**not** open the window layer; which-key never pops. `/`, `i`, entering a
form, or focusing an empty required field enters insert; Esc or Enter
leaves it. This is vim's explicit mode boundary, made structural.

### Pending indicator (fixes 1.4)

The `Ctrl-w`/count pending state and which-key popup render as a **transient
overlay anchored bottom-left** (not a persistent status band — there is no
footer). It appears only while a sequence is building and vanishes on
commit/cancel, so it never violates the one-row-chrome rule.

## 5. Render = pure function of the tree

Walk the tree per frame: `Rows`/`Cols` divide the Rect by `weights`
(`Constraint::Ratio(w,1000)`); `Tabbed`/`Stacked` give the full Rect to the
focused child plus a one-line tab/title strip; leaves render their widget.
Focused leaf = accent border. A Rect below a widget's `min_w`/`min_h`
renders a one-line "too small" cell rather than corrupting a table.

## 6. The console is self-contained — local config + scripts

The console loads everything about *itself* from its own local config
folder (platform-aware via `directories`); it reaches the server only for
DATA (entities, trading state), never for its own configuration. No
server round-trip to start, no store write-permission to be reconfigured,
no migration when the store schema changes.

```
~/.config/quant/console/
  keybindings.json   sequence-trie bindings (i3-style); user > script > default
  theme.json         palette tokens
  tree.json          the DEFAULT profile's layout tree (below)
  tree.lock          the default profile's single-instance lock (below)
  trusted.json       trusted-script approvals (§9)
  widgets/*.rhai     console widget scripts (§9)
  profiles/<name>/   a NAMED profile — its own tree.json + tree.lock
```

**Profiles.** `quant console --profile <name>` (`-p`) opens an independent
workspace: only the *layout* (and its lock) is per-profile; keybindings, theme,
`trusted.json`, and widget scripts stay shared at the console root. So several
consoles can run side by side — `-p trading`, `-p research` — each saving its
own layout. The unnamed default writes the root `tree.json` (backward
compatible). A name is reduced to one safe path segment.

This SUPERSEDES the earlier "theme/keybindings as DB records" notes — all
console config is local now, because config is how the UI looks and behaves
on THIS screen: inherently per-user, per-machine (a 4K desktop and an 80×24
SSH session want different bindings, themes, layouts). The current code's DB
`theme_overrides`/`keybinding_overrides` become a one-time import-to-file on
first run; thereafter the files govern.

The tree saves to `tree.json`, written atomically (temp + rename, **unique
temp name per process** so two instances can't tear each other's writes) on
every layout mutation. Widget CONTENT edits still go through the GraphOp
funnel to the server — only the console's own config is local.

### Single-instance discipline (fixes 3.1)

Layout is guarded by an advisory lock file (`tree.lock`, pid + flock). A
second console on the same profile starts in **read-only layout mode**: it
loads the tree, tiles normally, but does not persist layout mutations
(status note: "layout read-only — another console owns it"). This prevents
the whole-file last-writer clobber; content edits still work in both.

### Format & failure (fixes 6.1, 6.2, 6.3)

- Node is `{split,…,children}` XOR `{widget,config,name?}`; `version` int;
  ppt weights.
- **Unknown fields are PRESERVED across rewrite** (serde flatten into an
  `extra: Map`), so an older build reading a newer file does not strip the
  newer fields on its next write.
- **Version policy**: reader accepts `version <= KNOWN`; a higher version
  is **not** overwritten — the console boots blank read-only with a
  persistent notice, preserving the newer file intact.
- A malformed file is set aside as **`tree.json.bad-<counter>`** (never
  clobbering a prior `.bad`) and a **persistent** (non-fading) notice line
  states where it went and how to restore. Only then does a fresh tree.json
  get written.
- `Detail{id}` / `Records{type}` whose target was deleted server-side
  render a "target gone — Esc to close" cell, matching the script rule —
  never a failure (fixes 6.3).

## 7. `required_permission` is a display hint, NOT access control (fixes 4.4)

The field only decides whether a tab is shown to reduce clutter for a token
that lacks the permission. **All real authorization is server-side RBAC**
on the routes the widget calls. The field is documented and (if kept) named
`hide_unless_permission` to stop it reading like a security control. A
widget whose data the token can't fetch shows "no permission" from the
server's own 403, regardless of this hint.

## 8. Forms in the tile model (fixes 8.1)

A form is a **transient tile**, not a persisted one: opening a form (edit /
new) splits a temporary Leaf `Widget{kind: Form}` beside the focused widget
(or a centered modal on a narrow tree). It is marked `transient: true` and
is **excluded from tree.json serialization** — a half-filled form is never
written into the saved layout, and it never survives a restart.

- While a form is dirty it is in insert state (§4); `Ctrl-w q` / close on a
  dirty form triggers the existing pending-cancel guard (Esc-again to
  discard), so window commands cannot silently drop unsaved edits.
- Refresh discipline: the "don't refresh during entry" rule is **per-widget**
  now — a dirty form suspends only its own tile's refresh, not the whole
  console (fixes the global-freeze ambiguity in the review).
- Save routes selection→GraphOp as today; on success the transient form
  tile closes and normalizes away.

## 9. Scripted plugins — `.rhai` from a directory

**Two distinct Rhai subsystems — do not conflate (clarified 2026-07-30):**

| | Console WIDGET scripts | Engine NODE scripts (`rhai_node`) |
|---|---|---|
| Runs in | the console process | the server/engine process |
| Shape | `meta`/`view`/`on_key` → UI rows | a DAG node consuming/emitting `Event`s |
| API | `ctx.get`/`submit`/`tile`/`focus`/`keymap` | Event in → Event out (dataflow) |
| Directory | console `widgets_dir` | engine plugins dir (`registry.rs`) |
| Trust | `:widgets trust` (console-local) | `ConfigGlobal` + path allowlist (server) |

This section is the CONSOLE widget-script contract only. A widget script
never becomes a node; the only link is that its `ctx.submit` may write an
entity that the *engine* later loads as a `rhai_node` — and that record is
validated entirely server-side (path allowlist, reserved-type check), no
different from any operator-submitted record. The engine subsystem is
specified with the dataflow engine, not here.


A widgets dir (`[console].widgets_dir`, default `data_dir/widgets/`) is
scanned at startup and on reload. **Trust gate (fixes 4.1):** a script is
inert until the operator approves it once (`:widgets trust <name>`, recorded
in the local config) — a file merely dropped in the dir is listed as
"untrusted, not loaded". This blocks the drop-a-file-runs-code supply chain.

A script implements `meta`/`view`/`on_key`. `view` returns DATA, not
drawing:

```rhai
fn meta()  // #{ name, min_w, min_h, refresh_secs }   refresh_secs clamped >= 1
fn view(ctx, cfg)   // rows: [ #{ key, cells: [#{text, align, tone}] } ]
                    // `key` REQUIRED per row → identity-stable selection (fixes 8.4)
fn on_key(key, ctx, cfg)  // optional; returns nav / request enums
```

Registrations (neovim-style API, all subordinate to the user's keybinding
file per §6): `ctx.command(name, …)`, `ctx.keymap(mode, keys, action)`,
`ctx.tile(cmd)` / `ctx.focus(target)`, `ctx.submit(entity_op)`.

### Sandbox (fixes 4.1, 4.2, 4.3, 4.4)

- **No effects in `view`/`meta`** — they are pure and must not call
  `ctx.submit`/`ctx.tile`/`ctx.focus`. Only `on_key` (an explicit operator
  keystroke) may request mutations. A mutation call from `view` is a load
  error. This closes the "mutate every render tick" hole.
- **`ctx.submit` is confirmed + logged**: a script entity write goes through
  the same confirm ladder as an operator edit (a diff prompt for structural
  DAG changes) and always appears in the EVENTS ops log with the script
  name. A script can propose no-money DAG structure; it can never mint
  reserved output types (`approved_order`/`target`/`fill`, server-enforced)
  and never arm real money (operator-CLI-only).
- **`rhai_node` path allowlist (server hardening, fixes 4.2)**: independent
  of the console, the entity API / reconciler confines a `rhai_node`
  record's script `path` to the server's own plugins dir, so a console
  script cannot make the *engine* load an arbitrary server-side file. Noted
  here because the console's script capability exposes it; the fix lives in
  the server.
- **Async, budgeted data (fixes 4.3)**: `ctx.get` is served from a snapshot
  fetched off the render thread; `view` reads last-good values and never
  blocks the UI. Per-`view` `ctx.get` call budget + the `refresh_secs >= 1`
  clamp bound server load; a slow endpoint degrades one widget, never the
  frame (and never the safety banner).
- Rhai op-limits apply; no filesystem, no raw network.
- **Binding precedence caveat (fixes 4.4)**: script keymaps sit above
  *defaults* but below the user file. To stop a script silently shadowing a
  default the operator relies on, a script rebinding a **built-in default**
  key requires the same one-time trust approval; user-file bindings are
  always inviolate.

`ctx.tile`/`ctx.focus` are `TileCmd` requests through the update loop
(never direct tree access); focus moves are refused while a widget is in
insert state; every script tile/focus change is ops-logged; the user config
can set `"tree_control": false` per script.

## 10. Safety visibility is not optional (fixes 5.1)

Blankness never hides trading state. Two guarantees, both independent of
what the operator has placed:

1. **A one-glyph safety indicator is permanent chrome** in the tab row's
   right edge (not a deletable widget): `●paper` / `▲LIVE` + kill state +
   connection dot. It cannot be removed, and live refresh `pause` (§ live
   discipline) never pauses it.
2. **The danger banner** is a persistent one-line stripe forced by ANY of:
   kill switch tripped · a broker live-armed · **server unreachable or
   truth stale > N seconds** (the unreachable case the review found missing
   from the banner but required by the design). Red, top of content, above
   every tile, un-dismissable while the condition holds.

The `Truth` widget (equity/allocation/exposure detail) remains an optional
placeable widget; the *minimum* safety signal above is not.

## 11. Deliberately NOT copied

Floating windows (modals cover pickers/help), multi-output (one terminal =
one output), marks/scratchpad (`:` and `gt` cover jump-to).

## 12. Traversal without push/pop (deck retired)

Master–detail on tiles: Enter on a record targets a `Detail{id}` widget —
the **nearest by tree distance** (fewest edges to a common ancestor;
screen-distance is the tiebreaker), created as a sibling only if none
exists; Enter on a relation edge retargets a `Records` widget to the
related set. Tiles are reused, not stacked; Esc pops each widget's own
back-target history. `Pane::Deck` is deleted at build stage 3.

## 13. Build stages (on hold)

1. `Tile` tree + pointer-path focus + directional focus + normalize
   (pure, property-tested; root exemption).
2. `TileCmd` verbs + the sequence trie + insert/normal boundary + keybinding
   file loader + which-key.
3. Local-JSON persistence (lock, preserve-unknown, versioned, `.bad`) +
   render; migrate MONITOR/Records/Form to widgets; delete `Pane::Deck`.
4. Scripted widgets (trust gate, async budgeted `ctx.get`, on_key-only
   mutation, ops log) + the `rhai_node` path allowlist server-side.

Safety chrome (§10) lands in stage 3 and is a release gate: no tiling build
ships without the permanent safety indicator and the three-state banner.
