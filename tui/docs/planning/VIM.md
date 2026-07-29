# A vim grammar for the tile tree

*Theoretical. Nothing here is built. See `notes.md` for the scope model this
sits on top of.*

---

## The thesis

Most "vim keybindings" for a window manager are just `hjkl`. That is the least
interesting thing about vim, and copying it gets you i3 — which already
happened, deliberately, and works.

What makes vim *vim* is a **grammar**: a small set of operators applied to a
small set of objects, multiplied by counts, repeatable, recordable. You do not
learn a thousand commands; you learn thirty pieces and the rules for combining
them, and the combinations you never explicitly learned still work.

```
[count] operator [count] { motion | text-object }
```

`d2w` — delete two words. `ci"` — change inside quotes. `3dd` — delete three
lines. Nobody memorised `d2w`; it fell out.

**Instead of characters and words, you have tiles.** That is the whole
translation. Vim's grammar is not really about text — it is about a *hierarchy
of units* and a set of verbs that apply at any level of it. Swap the units and
every verb comes along unchanged.

| Vim's unit | Here | Why it lines up |
|---|---|---|
| character | **pane** | the atom — the smallest thing a motion steps over and an operator can take |
| word | **container** | a bounded group of adjacent atoms; `w`/`b` step over one |
| line | **row / column** | a container along one axis — the level `>>` and `==` act at |
| paragraph | **workspace** | a bounded region with everything inside it, taken whole by `ap` |
| buffer | **the layout** | what gets saved to disk |
| tab page | **workspace** | numbered, switched by number — and the console already binds `g t` / `g T`, which is vim's own tab motion, for exactly this |

The last row is not a coincidence to be proud of; it is evidence. The console
arrived at `g t` independently because workspaces *are* vim tabs, and once one
unit lines up the rest are worth checking.

**And the tree's units are better than text's.** A paragraph is a heuristic —
vim guesses where it ends. A container is a *fact*, stored, with an exact
boundary. `diw` ("delete inner container") means something precise that vim's own
`dip` can only approximate. The grammar fits the tree
better than it fits the text it was invented for.

Two rows are judgement calls, and the doc flags them rather than hiding them:
**word ↔ container** and **line ↔ row/column** overlap, because a tree has one
grouping mechanism where text has two. The resolution taken below is that `w`
is *tree order over panes* and the container is reached as an OBJECT (`aw`)
rather than as a motion — text's word/line split does not survive the move, and
pretending it does would buy a `dd` nobody could predict.

What follows is the design that falls out.

---

## Scope sets the level. The grammar is what you do at it.

**The scope model in `notes.md` stays. It is the intuitive half, and this
document layers on top of it rather than replacing it.**

The two turn out to be answering the same question from opposite ends:

- **Vim** names the level *inline, every time*: `diw` says "container" in the
  keystroke. Precise, composable, and you retype it on every command.
- **Scopes** name the level *persistently and visibly*: you are IN container
  scope, the border shows it, and `d` needs no suffix.

Neither is wrong; scopes are the better default because the level you are
working at is usually stable for many keystrokes, and because the console can
*draw* a scope but cannot draw a keystroke you have not typed yet.

So the rule is:

> **Scope sets the default object. The grammar overrides it inline.**

| You press | In PANE scope | In CONTAINER scope |
|---|---|---|
| `dd` | close this **pane** | close this **container** |
| `yy` | yank this **pane** | yank this **container** |
| `>>` | grow this **pane** | grow this **container** |

Same keys, level set by where you are — and `daw` still means "the container"
explicitly from either scope, for when you want to reach past the current level
without leaving it.

This is exactly how vim already behaves and nobody notices: `d` in normal mode
and `d` in visual mode are the same operator over different implied objects.
Scope is visual mode made persistent and given a name. **The doubled forms
(`dd`, `yy`, `>>`) are not a special case to memorise — they are "the operator,
applied to whatever this scope is about".**

The practical consequence is that **most of the grammar below is optional.** An
operator who never learns an object still gets `dd`, `yy`, `p`, `>>`, `.` and
marks, scoped correctly, because the scope is doing the work the object would
have done. The objects are there for the cases scope cannot express — reaching
two levels out, or operating on a container without selecting it first.

---

## Objects — the letters keep their LEVEL, not their name

This is where "instead of characters and words, you have tiles" earns its keep.

The obvious move is to invent mnemonic nouns — `c` for container, `w` for
workspace. **Don't.** Vim's object letters should keep the *position in the
hierarchy* they already have, and take their new content from the table above.
Muscle memory is attached to the level, not to the word "word".

| Object | Vim | Here |
|---|---|---|
| `iw` / `aw` | inner / around **word** | inner / around **container** |
| `ip` / `ap` | inner / around **paragraph** | inner / around **workspace** |
| `ib` / `ab` | inner / around **block** `()` | inner / around **float** |

So `daw` removes a container and `dap` clears a workspace — and a vim user's
fingers already know that `aw` is "the group I am in" and `ap` is "the region I
am in". Nothing new is learned; the units underneath changed.

The **pane is the character-level unit** and therefore has no object at all,
exactly as a character has none in vim. You take it with `x`, or with a doubled
operator (`dd`), never with `dip`. That falls straight out of the mapping and is
the cleanest evidence it is the right one.

`i` versus `a` keeps its vim meaning precisely:

- `diw` — empty the container, keep the container
- `daw` — remove the container, promoting or discarding what was inside

That is the same distinction as `ci(` versus `ca(`, and it matters more here
than in text: "clear this column" and "remove this column" are different
intentions, and every tiling WM makes you spell them out longhand.

Counts nest the object outward, which is `vim-indent-object`'s trick and reads
naturally on a tree: `d2aw` — remove the container *two levels up*.

---

## Widgets — the hierarchy does not stop at the pane

The unit table stops at "pane = character", but a pane is not an atom. A grid
has rows, columns and cells. **The hierarchy continues downward, and so does the
grammar.**

| Vim's unit | Tile plane | Grid plane |
|---|---|---|
| character | pane | **cell** |
| word | container | **column** |
| line | row / column | **row** |
| paragraph | workspace | **row group / section** |
| buffer | the layout | **the table** |

**The console already built this and never called it that.** `grid::help_keys`
reports what a focused grid answers to:

```
j k / ↑ ↓   move the cursor          g G   first row / last row
h l / ← →   move the column cursor   /     search the rows
^d ^u       half a page              v     visual mode — select rows
y           yank the selection       Esc   clear the mark
```

That is vim, on the grid plane, already shipped: motions, half-page scroll,
first/last, search, visual mode, yank. Nobody designed it as "the same grammar
one level down" — it was arrived at because it is the obvious thing.

### This resolves the tension `notes.md` opens with

`notes.md` says: *"A grid scans rows with `j`/`k`. So does a tree walk. Both are
right, and only scope can tell them apart."*

With the hierarchy extended, that is no longer a collision needing a referee.
**They are the same motion at different depths of one hierarchy.** `j` means
"next unit at my current level" everywhere; scope says which level that is.
`i` descends a plane, `Esc` ascends one. There is nothing to disambiguate
because there was never more than one meaning.

That is a much stronger justification for the scope model than "we need
somewhere to put the bare keys".

---

## Widgets must own their keybindings — and today they structurally cannot

**Yes, each widget needs its own keymap.** A chart has series and a time axis; a
form has fields; a log has lines and a follow mode. Each declares its own units,
and the grammar applies to whatever it declares.

Today that is impossible, and the reason is worth stating exactly. The grid's
keys are handled by a `match` on the key code, and its help is a hand-written
`&'static [(&str, &str)]`. The function's own doc comment admits the problem:

> *"Listed here because they are handled here: these are not keymap bindings, so
> nothing else in the console can enumerate them."*

Three consequences follow, and all three are real limits rather than tidiness
complaints:

- **The operator cannot rebind them.** `keybindings.toml` reaches every console
  action and none of the grid's. A vim user who wants `n`/`p` instead of `j`/`k`
  can change the whole console except the part they spend the most time in.
- **Help can go stale and has.** The list is maintained by hand next to the
  `match` that actually decides. Nothing ties them; they drift silently.
- **A plugin widget cannot have keys at all.** The console is moving to
  self-describing stdio nodes with manifests. A widget the console has never
  seen cannot add a line to a `match` statement compiled into the binary.

### The fix: widget keymaps are data, in the same trie

A widget's keymap should be a keymap — resolved by `trie`, under a mode the
widget owns, declared in its manifest beside the config schema it already
declares.

That buys, immediately and without new mechanism:

- **Rebinding**, through the same file and the same overlay rules.
- **Help that cannot go stale**, because it is generated from the bindings
  rather than written beside them.
- **Counts and sequences for free.** `3j` and `g g` work in a grid because the
  trie already parses counts and multi-key paths — the hand-rolled `match`
  supports neither, which is why `Ctrl-d` exists as a separate key rather than
  `10j` just working.
- **Plugin widgets with real keys**, declared the same way as their config.

### The boundary that makes it safe

There is no conflict to arbitrate, and this is the part the scope model already
guarantees: **`$mod-` chords never reach the widget.** A widget may claim any
bare key it likes — every one of them, if it wants — and the console's global
controls still work, because they carry the modifier that INPUT scope cannot
consume. A widget cannot capture the operator.

So widget keymaps need no registry, no conflict detection and no reserved list.
The modifier IS the reservation. That is the same rule `notes.md` derives for
global controls, doing a second job.

---

## Motions — navigating the tree

| Motion | Goes to |
|---|---|
| `h` `j` `k` `l` | directionally, i3-style: ascend to a matching ancestor, step, descend |
| `w` / `b` | next / previous pane in *tree order* — depth-first, ignores geometry |
| `gg` / `G` | first / last pane in tree order |
| `{` / `}` | previous / next **sibling**, staying in this container |
| `(` / `)` | previous / next **container** at this level |
| `%` | jump to the matching edge — from a container's first child to its last |
| `[[` / `]]` | out to parent / in to first child (`notes.md`'s `o` and `i`) |
| `H` `M` `L` | leftmost / middle / rightmost pane on screen |
| `''` | **the pane you were just on** |

`w`/`b` deserve a note. Directional motion is geometric and gets stuck in
stacks; tree-order motion visits *everything* exactly once. Two ways to traverse
is not redundancy — vim has `w` and `l` for the same reason.

**`''` alone closes the biggest gap in `notes.md`.** There is no "last pane"
today, and bouncing between two panes is the most frequent move in any
multi-pane tool.

---

## Operators

| Operator | Does | `dd`-style doubled form |
|---|---|---|
| `d` | close / delete | `dd` — close whatever the scope is about |
| `y` | **yank a subtree** | `yy` — yank whatever the scope is about |
| `p` / `P` | put after / before | — |
| `c` | change — replace the widget, opening the picker | `cc` |
| `>` / `<` | grow / shrink | `>>` `<<` |
| `=` | equalize | `==` |
| `z` | fold — collapse a container to tabbed/stacked | `zc` `zo` |
| `g?` | describe what is under the cursor | — |

Doubling for "this one" is vim's own convention (`dd`, `yy`, `>>`), and here it
means "this scope's unit" — so the common case needs no object at all. See
*Scope sets the level* above: this is the half of the design that works without
learning any grammar.

### Registers are the point

**`y` and `p` over a tree are layout copy-paste, and no tiling WM has it.**

- `yaw` — yank this container, whole
- `"ayaw` — yank it to register `a`
- `p` — put it back beside the focused pane
- `"ap` on another workspace — the same arrangement, again

`Tile` is already `Clone`, and `take_child` / `put_child` are already the
splice primitives. A register is a `Tile` in a map. This is close to free, and
it turns "set up my three-pane risk view over there too" from a minute of
window management into two keystrokes.

Numbered registers fall out the same way vim's do: `"1p` puts back the last
thing you closed. **That is layout undo for the common case**, and there is no
undo today at all.

---

## Marks and jumps

| Key | Does |
|---|---|
| `m{a-z}` | mark this pane |
| `'{a-z}` | jump to that pane, wherever it now is |
| `''` | the previous pane |
| `Ctrl-o` / `Ctrl-i` | back / forward through the jump list |

Marks must be **by pane id, not by position** — the whole point is that the mark
survives the layout being rearranged around it. The console already keys
everything by pane id, so this is a `BTreeMap<char, u64>` and a lookup.

For an operator console this is the strongest idea in the document after
registers: `ma` on the position blotter, `'a` from anywhere, across workspaces,
regardless of how the layout has changed since.

---

## Repeat and macros

`.` repeats the last *structural change*. `3.` repeats it three times.

Macros are where this stops being a keybinding scheme and starts being a tool:

```
qq  $mod-Enter  ci  grid  <Esc>  l  q      record building one pane
5@q                                        build five more
```

A dashboard is a repetitive construction — split, place, configure, move on —
which is exactly what macros are for. `notes.md` has `$mod-Enter` to create and
`c` to choose a widget; recording those is the difference between building a
six-pane layout by hand and building it once.

---

## Visual mode — multi-select

`v` enters visual **pane** mode; `V` visual **container** mode (linewise's
analogue — the whole container, not a range of panes); `Ctrl-v` block mode over
a geometric rectangle of panes.

Then motions extend the selection and operators apply to all of it: `vjjd`
closes three panes; `V}y` yanks two containers.

The console already has visual mode *inside* a grid, over rows. Same gesture,
one level up. That parallel is worth keeping exact — `v` should mean "start
selecting the things at this level" everywhere.

---

## Modes, and how they map to scopes

`notes.md`'s scope STACK is vim's modes, and this only supplies the names it was
already reaching for:

| Level | Vim mode | Enter | Leave |
|---|---|---|---|
| WORKSPACE | **normal**, zoomed out | `o` from CONTAINER | `i` |
| CONTAINER | **visual** — a persistent, drawn selection | `o` or `V` | `Esc` |
| PANE | **normal** | — (rest here) | — |
| *widget levels* | **insert**, and however many the widget declares | `i` | `Esc`, one per level |
| — | **command-line** | `:` | `Esc` / `Enter` |
| — | **operator-pending** | after `d`, `y`, `c` | completes or `Esc` |

The stack is why vim's mode list stops being a list and becomes a **ladder**:
normal-at-a-level, repeated, with `i` and `Esc` as the rungs. Vim only ever had
one text buffer to be inside, so it never needed the generalisation. A console
whose widgets are plugins does.

Operator-pending is the one genuinely new mode, and it is the price of the
grammar: after `d` the console is waiting for an object and must **say so**. It
belongs on the breadcrumb `notes.md` specifies — appended as a pending verb
(`monitor › cols › positions › d…`), which is also how vim's own `showcmd`
works, and for the same reason: it is a state you enter by accident and must be
able to see and escape.

---

## Ex commands with ranges

`:` already reaches every command. Vim's addition is **ranges**:

```
:%close                  every pane on this workspace
:2,4layout tabbed        panes 2 through 4
:g/health/close          every pane whose title matches — :global
:'a,'bequalize           between two marks
```

`:g/{pattern}/{cmd}` over panes is the sharpest of these. "Close every feed
pane", "equalize everything named risk" — the find palette already searches
pane names and descriptions, so the matcher exists.

---

## What already exists

More than you would expect:

- **Counts.** `Pending::count` is already parsed and threaded through
  `Resolve::Action { name, count }`. `3l` works today if something honours it.
- **Multi-key sequences.** The trie already resolves `g t` / `g T`; `[[`, `aw`,
  `yaw` are longer paths through the same structure.
- **Modes.** `resolve(&mode, …)` and `mode:resize` are the mechanism; normal /
  operator-pending / visual are more of the same.
- **Subtree splicing.** `take_child` / `put_child`, and `Tile: Clone`.
- **Pane identity.** Everything is keyed by pane id, which is what makes marks
  survive rearrangement.
- **Search over panes.** The find palette matches names and descriptions —
  `:g//` needs the matcher, not a new index.

Genuinely missing: registers, marks, the jump list, `.`, macros, undo,
operator-pending, and objects.

---

## Where the analogy breaks

Honest problems, not footnotes.

**1. Text is a sequence; a tree is not.** `dw` deletes forward through a
one-dimensional buffer. `dl` on a tree deletes *the pane to the right* — but
"the pane to the right" is the result of an ascend-and-step that may cross three
containers. Operators over directional motions are far less predictable than
operators over text motions, and a wrong `d` closes something you were watching.
Suggestion: **operators compose with objects and tree-order motions, not with
directional ones.** `dw` (next in tree order) yes; `dl` no.

**2. Deletion is not symmetric with text.** Deleting a word leaves a gap that
closes. Deleting a pane makes its siblings *grow*, and deleting the last child
dissolves the container — `normalize` already does this. So `dd` has effects at
a distance that `x` never has. Undo is not a nicety here; it is what makes the
grammar safe enough to have.

**3. Counts over a tree are ambiguous.** `3dd` in vim is three lines, obviously.
Three panes — in what order? Tree order, or geometric? It must be tree order to
be well-defined, which means `3dd` may close panes that are not adjacent on
screen. That is defensible and it is also a trap.

**4. The grammar is a lot to hold.** Vim's grammar pays for itself over
thousands of edits a day. A layout is rearranged a few times a day and then left
alone. **The honest risk is that this is a beautiful design nobody keeps in
their fingers**, because the repetition that makes vim's grammar automatic is
not there.

The parts that survive that objection are the ones with a high payoff per use
and a low memory cost: **marks, `''`, registers, undo, and macros.** Those are
worth having even if the full operator grammar is never built. The operator
grammar is worth having only if the console is used hard enough that it becomes
reflex.

---

## If only three things were built

1. **Marks and `''`** — closes the last-pane gap, cheap, immediately useful.
2. **Registers with `y`/`p` over subtrees** — layout copy-paste, which nothing
   else in this class has, and `"1p` gives undo-for-closes almost for free.
3. **`.` and macros** — makes building a dashboard a recorded gesture rather
   than a manual chore.

None of the three needs the operator grammar. All three are reachable from
`notes.md`'s PANE scope with bare keys that are currently unspent.

**And one that is not on the list because it is not a feature.** Moving widget
keys out of their `match` and into the trie is a prerequisite, not an item: no
widget-plane grammar, no rebinding and no plugin widget with keys can happen
until they are data. It is also the only entry here that removes code rather
than adding it.
