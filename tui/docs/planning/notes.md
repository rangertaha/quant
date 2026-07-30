# Scope-based navigation

**A key means what the current LEVEL says it means. `$mod` reaches past every
level.**

Minimum vim: motion, and in/out. No operators, no objects, no registers — those
are explored in `VIM.md` and none of them are needed for this to work.

---

## The stack

The console owns the outer levels. **The widget owns the inner ones, and the
console does not know how many there are.**

```
   ══ console-owned ════════════════════════════════════
   WORKSPACE   the tree on this workspace
        ▲ o                              │ i
   CONTAINER   a container is selected
        ▲ o                              │ i
   PANE        a leaf is focused   ← rests here
        ▲ Esc                            │ i
   ══ widget-owned ═════════════════════════════════════
   grid: ROW → CELL    chart: SERIES → POINT    form: FIELD → VALUE
```

**Two rules.**

1. **`i` goes in, `Esc` goes out — one level per press, at any depth.** `o` is an
   alias for `Esc` in the console-owned levels, where bare keys are free. Inside
   a widget only `Esc` works, because `o` may be the widget's.
2. **Bare key = whoever owns this level. `$mod` = global, always.** The innermost
   level may claim every bare key there is, so anything that must survive it
   carries a modifier. That is why today's keymap is `$mod`-prefixed throughout —
   and why bare keys are free the moment a console-owned level exists to spend
   them at.

**PANE rests.** It is the boundary, and where an operator sits while watching.

---

## The keys, at a glance

The same physical key, answered by whichever level owns it. This table IS the
design; everything else is detail.

```
              CONTAINER          PANE              widget (grid)
  ──────────────────────────────────────────────────────────────────
  h j k l     move selection     move focus        move cursor
  o           out                out               (widget's own)
  i           in                 into the widget   into the cell
  Esc         unselect → PANE    —                 ascend one level
  v           layout rows        —                 visual select
  y           —                  —                 yank
  ──────────────────────────────────────────────────────────────────
  $mod-hjkl   move FOCUS         move FOCUS        move FOCUS
  $mod-HJKL   move container     move pane         move pane
  $mod-1..9   workspace          workspace         workspace
  :           command line       command line      command line
```

Above the line, meaning depends on level. Below it, it does not — that is rule 2,
and the reason a widget can safely claim every bare key.

**`$mod-hjkl` is the one motion that never changes meaning**, and it earns that
by being the ONLY way to move focus from inside a widget. Bare `h` there belongs
to the widget; without a modified form, leaving a grid to reach the pane next to
it would mean `Esc` first. Both meanings are exactly what they are today
(`alt-h` focuses, `alt-H` moves), so nothing is relearned.

`$mod-HJKL` moves "whatever this level is about" — the container in CONTAINER,
the pane elsewhere. That is level-dependent, and deliberately: it is the same
rule that makes `i` and `Esc` work at any depth.

---

## `$mod` is a name, not a key

The operator picks the physical modifier; it defaults to Alt. `settings.toml`
holds `mod = "alt"`; bindings write `$mod-h`. That is i3's `set $mod Mod1` /
`bindsym $mod+h` split — the key that defines it, and the reference that uses it.

Two gaps: `Chord::parse` takes `ctrl`/`alt`/`meta` but not `mod`, so the symbolic
form is unspellable today; and help must render whatever was chosen, or it lies
to exactly the operator who changed it.

`Ctrl` is unaffected — where a binding names it (`Ctrl-r`, `Ctrl-d`) it means
that key.

---

## Global — every level

All `:` commands are global. These are the subset worth a chord, and all exist
today.

| Key | Action |
|---|---|
| `:` | command line |
| `$mod-1`…`9` / `$mod-!`…`(` | go to / move pane to workspace 1–9 |
| `$mod-Tab` | last workspace |
| `Ctrl-r` / `$mod-D` | find a pane |
| `$mod-Enter` / `$mod-d` | new pane (table) / add widget via picker |
| `$mod-c` | configure pane |
| `$mod-,` · `g ,` | rename pane · rename tab |
| `$mod-q` · `$mod-Q` | close · quit |
| `$mod-f` · `$mod-space` · `$mod-F` | fullscreen · float ⇄ tile · focus float |
| `$mod-?` / `F1` | help |

---

## PANE — resting

| Key | Action | Today |
|---|---|---|
| `h` `j` `k` `l` | move focus | `$mod-h/j/k/l` |
| `$mod-h/j/k/l` | move focus — **unchanged** | `$mod-h/j/k/l` |
| `$mod-H/J/K/L` | move this pane — **unchanged** | `$mod-H/J/K/L` |
| `o` | out — select the container BEYOND the pane's own | `$mod-a` |
| `i` | in to the widget | **new** |
| `g t` / `g T` | next / prev tab | unchanged |

`$mod-h/j/k/l` keeps today's meaning exactly. It is not a courtesy alias — it is
load-bearing, because bare `h` inside a widget belongs to the widget, so this is
the only way to move focus without pressing `Esc` first.

**`o` from PANE skips the pane's own container, deliberately.** It selects the
GRANDparent, and that is not an off-by-one. With nothing selected the console
already acts on the pane's own container — `add_widget` places into it, the
layout verbs reshape it — so selecting it would select what is already in effect
and change nothing an operator can see. The first `o` has to widen BEYOND it.

The step is one level of SELECTION, and the pane's own container is level zero.
Recorded because "one press, one container" reads well enough that it has
already been implemented once by mistake and reverted.

## CONTAINER — a container is selected

Bare keys select; `$mod-` moves what is selected.

| Key | Action | Today |
|---|---|---|
| `h` `j` `k` `l` | move the SELECTION | **new** |
| `$mod-h/j/k/l` | move focus — **unchanged**, same as everywhere | `$mod-h/j/k/l` |
| `$mod-H/J/K/L` | move the container | `$mod-H/J/K/L` |
| `o` / `i` | out / in one container | `$mod-a` / `$mod-A` |
| `$mod-o` | out one level — the only predictable way to leave a stack | **new** |
| `Esc` | unselect → PANE | **new** |
| `v` `b` · `w` `s` · `e` · `=` · `r` | rows/cols · tabbed/stacked · split ⇄ · equalize · resize | `$mod-` forms |

---

## How `hjkl` moves — this already works

`Tile::focus_dir` is i3's rule: **ascend to an ancestor whose orientation matches
the direction, step to its sibling, descend to a leaf.** It crosses container
boundaries, which is what makes a tree navigable with four keys.

Not sibling-bound. "Left sibling if available" would do nothing inside a rows
container — half of `hjkl` dead at any moment.

Two facts to design around:

- ~~**Tabs and stacks are invisible to `hjkl`.**~~ **ANSWERED, i3's way.** A
  tabbed container's titles run across the top, so `h`/`l` walk them; a stacked
  container's run down the side, so `j`/`k` do. `SplitLayout::nav_orientation`
  is that axis, kept apart from `orientation` — which still says `Stack`,
  because the renderer and the breadcrumb are asking how children are LAID OUT,
  not which way a direction key travels. `g t` / `g T` still work.
  **The workspace strip is exempt**, and has to be said now: the root is a stack
  whose children are workspaces, so without it `l` off the last pane of
  workspace 1 walked into workspace 2. It held by accident while `Stack` matched
  nothing.
- **`move_focused` ascends the same way**, and already descends into a
  neighbouring container and extracts outward — so "move in" and "move out" are
  consequences of pressing a direction, not verbs to add.

**Creation is already level-determined.** `add_widget` resolves through
`container_path(selected)`: with a container selected the new pane goes *inside*
it; with nothing selected it goes *beside* the focused pane. One key, meaning set
by level — this model, already implemented.

---

## Widget levels — navigation and editing

Below PANE the console hands over. Its contract is **two lines**:

1. Bare keys go to the widget.
2. `Esc` ascends one level when the widget reports it is at its outermost.

Everything else — how many levels, their names, their keys — is the widget's.
The grid today, as a shape rather than a specification:

| Key | Action |
|---|---|
| `j` `k` / `↑` `↓` · `h` `l` / `←` `→` | row cursor · column cursor |
| `Ctrl-d` / `Ctrl-u` · `g` / `G` | half page · first / last row |
| `/` · `v` · `y` | search · visual select · yank |
| `Enter` | submit the selection |
| `i` | descend — edit the cell |
| `Esc` | ascend one level |

**Editing is just going deeper.** `i` on a row enters the cell, `Esc` leaves it.
No separate edit mode to name and no separate way out — a chart's POINT and a
form's VALUE work identically, and the console needs to know none of it.

### Widget keymaps must be DATA — DONE

Today they cannot be. The grid's keys are a `match` on the key code and its help
is a hand-written list, whose own doc comment says it: *"these are not keymap
bindings, so nothing else in the console can enumerate them."*

That blocks three things: the operator cannot rebind the keys they use most, help
drifts from the `match` that actually decides, and **a plugin widget cannot have
keys at all** — it cannot add a line to a compiled `match`.

Route them through the same `trie`, under modes the widget declares in its
manifest beside the config schema it already declares. Rebinding, non-stale help
and counts come free: `3j` works the moment grid keys go through the trie, and
the only reason `Ctrl-d` exists as its own key is that a `match` cannot count.

**No registry or conflict detection is needed.** `$mod-` never reaches the
widget, so it may claim every bare key and the operator can still always escape.
The modifier IS the reservation.

---

## The level must be on screen — a breadcrumb

```
   1 monitor › cols › [rows] › positions › row 14
   └─ workspace  └─ containers, selected one in brackets  └─ widget levels
```

**A workspace is labelled by its NUMBER**, name second — that is how it is
reached (`$mod-3` goes to workspace 3), so the number is the only label that
always answers the question the path is asked. Deeper containers have no number
and are named by what they are: their name if they have one, else their layout.

**The selected container is bracketed.** Marking it is the point rather than a
flourish: the border already says *a* container is selected, and only the path
says which of the nested ones — which is exactly what `o` and `i` are moving
between, and the only thing that makes a second `o` visibly different from the
first.

A mode badge was enough for three fixed scopes; a stack of unknown depth needs a
path. Same status-bar row, strictly more information: it says how deep you are,
so `Esc` has a knowable end, and its widget-owned tail renders from what the
widget reports. The CONTAINER selection border and PANE focus border stay as the
fast visual.

Without it `Esc` is guesswork — the grid alone has five `Esc` consumers, so
"press it twice" was never a promise this design could keep. It becomes *hold
`Esc` until the path is short*.

---

## Components — where a keystroke goes

```
   ┌──────────┐
   │ key event│
   └────┬─────┘
        ▼
   ┌──────────────────┐
   │ Ctrl-C           │──────────────────────────────► quit
   └────┬─────────────┘                        (from any level, always)
        ▼
   ┌──────────────────┐        ┌────────────────────────────────┐
   │ carries $mod?    │──yes──►│ GLOBAL                         │
   └────┬─────────────┘        │ trie · command registry        │──┐
        │ no                   └────────────────────────────────┘  │
        ▼                                                          │
   ┌──────────────────┐                                            │
   │ which level owns │  ◄── the stack: Owner + selected           │
   │ the keyboard?    │      + how deep the widget says it is      │
   └──┬────────────┬──┘                                            │
      │ console    │ widget                                        │
      ▼            ▼                                               │
  ┌─────────┐  ┌──────────────┐                                    │
  │ trie    │  │ widget keymap│  ← declared in the widget MANIFEST  │
  │ mode =  │  │ (data, same  │    (does not exist yet — see below) │
  │ PANE /  │  │  trie)       │                                    │
  │CONTAINER│  └──────┬───────┘                                    │
  └────┬────┘         │                                            │
       ▼              ▼                                            ▼
  ┌─────────┐  ┌──────────────┐                          ┌──────────────┐
  │ tile    │  │ widget verbs │                          │ app verbs    │
  │focus_dir│  │ cursor, edit,│                          │ workspace,   │
  │move_    │  │ submit       │                          │ fullscreen,  │
  │ focused │  │              │                          │ float, quit  │
  └────┬────┘  └──────┬───────┘                          └──────┬───────┘
       └──────────────┴────────────────┬───────────────────────┘
                                       ▼
                            ┌────────────────────┐
                            │ breadcrumb + draw  │
                            └────────────────────┘
```

**Who owns what:**

| Component | Owns | Comes from |
|---|---|---|
| `settings.toml` | which physical key `$mod` is | operator |
| `keybindings.toml` | console bindings, per level | operator, over defaults |
| widget manifest | that widget's levels and keys | the widget |
| `trie::Keymap` | (chord, mode) → action name | all three above |
| `command` | the only valid action names | the binary |
| `Owner` + `selected` | which level has the keyboard | runtime state |
| `tile` | the tree and its verbs | runtime state |
| `chrome` | the breadcrumb | derived, every frame |

The shape to notice: **one resolver, three sources of bindings.** The widget's
keymap is not a second mechanism — it is the same trie under a mode the widget
named. That is what makes rebinding, help and counts work for a widget the
console has never seen.

---

## What already exists

- **Counts** — `Pending::count`, parsed and threaded through `Resolve`.
- **Sequences** — the trie resolves `g t`; `$mod-o` and widget chords are more of
  the same.
- **Levels as modes** — `resolve(&mode, …)` and `mode:resize`.
- **The console/widget boundary** — `Owner`, already enforced and drawn.
- **Directional motion and moves** — `focus_dir`, `move_focused`.
- **Level-determined creation** — `add_widget` via `container_path`.

Genuinely new: `hjkl` driving the SELECTION, `$mod-o`, the breadcrumb, and widget
keymaps as data. Everything else is a rebinding of a verb that already works.

---

## Open questions

1. **Does a focused grid capture bare keys immediately?** Today yes. PANE as a
   resting level where the widget does *not* hold the keyboard is the one real
   behavioural change, and the rest follows from it. Fallback: rest at the
   widget's outermost level and reach PANE with `Esc`.
2. ~~**Should `hjkl` reach into a stack?**~~ **Answered: yes, on the stack's own
   axis** — tabbed is horizontal, stacked is vertical, as i3 has it. See the
   note above, including the workspace-strip exemption it forced.
3. **`i` into a container — first child, or last focused?** Last-focused makes
   `o i` a round trip that returns you where you were.
4. **`o` at the outermost container** — today it says "already the outermost".

---

Every key here is a default. `keybindings.toml` overrides them and
`commands.toml` renames the actions. **The levels are the design; the letters are
an opinion.**
