# Console — information & experience architecture

The design for `quant console`: what places exist, how the operator moves,
how every screen earns its pixels, and how the whole thing stays generated
from schema. Written after two research passes: (1) the interaction patterns
of the best terminal apps — k9s, lazygit, btop/htop, Harlequin, Posting,
Bloomberg's keyboard grammar, Textual's framework guidance — and (2) a full
inventory of the HTTP/data surfaces this server actually exposes, so the
design only promises views we can feed.

Wireframes: [01 place map](01-place-map.svg) ·
[02 screen anatomy](02-chrome.svg) · [03 monitor](03-monitor.svg) ·
[04 schema & objects](04-schema-objects.svg) ·
[05 graph & events](05-graph-events.svg) ·
[06 component tree](06-component-tree.svg) ·
[07 the compact grid as built](07-compact-grid.svg) ·
[09 hierarchy](09-hierarchy.svg) — [tiling.md](tiling.md) is the layout spec

---

## 1. What the research says (condensed)

Twelve patterns recur across every excellent TUI; the design below is built
on the first eight:

1. **One universal command line** (`:`) reachable from anywhere — navigation,
   actions, and search in one fuzzy prompt (k9s, Bloomberg, Textual). Depth
   collapses to O(1): any place is a mnemonic away.
2. **Noun-first grammar, contextual verbs** — select an object, single keys
   act on *it* (lazygit's per-panel keys, Bloomberg's ticker-then-function).
3. **The hint bar is generated from the real binding table** (htop's F-row,
   Textual's footer) — it cannot drift. Help (`?`) should be *executable*.
4. **Esc pops exactly one level, always.** Places are stacks; one trusted
   "back" makes operators fearless about drilling in.
5. **Selection tracks identity, not row index, under live refresh** (htop
   pins the PID). The single most consequential detail in a live console.
6. **Persistent status header**: what am I connected to, is it healthy —
   on every screen, no exceptions.
7. **Show the real commands** — lazygit's most-loved feature is its log of
   the actual git commands run. Trust in a consequential tool comes from
   transparency: the console logs every API call it issues.
8. **Friction proportional to consequence** — one key to read, a chord +
   confirm to destroy, typed confirmation + 2FA on the money path.

(9–12: master–detail with a live-bound main panel; zoom any pane; focus by
border color with text entry suppressing single-key verbs; counts in every
title. Anti-patterns to avoid: cursor jump under refresh, hidden keymaps,
inconsistent Esc, floating-window soup, magic defaults.)

## 2. The operator's tasks, ranked

The keystroke budget follows frequency:

| Rank | Task | Place | Cost |
|---|---|---|---|
| 1 | "What's the state of the system?" | MONITOR (home) | 0 — it's the landing screen |
| 2 | Configure / toggle a plugin | PLUGINS | `:pl coinbase` → toggle → Save |
| 3 | Find & browse records | OBJECTS | `:o asset` or `/` filter |
| 4 | Create / edit a record | OBJECTS | `n` / `e` → form → Save |
| 5 | Watch what changed (events, runs, alerts) | EVENTS | `:ev`; live via SSE |
| 6 | Wire the DAG (link records, `feeds` edges) | OBJECTS ▸ relations, GRAPH | `r` → `a` |
| 7 | Evolve a schema | SCHEMA | `:s trader` → edit |
| 8 | Admin: users, groups, secrets *(names only)* | ADMIN | rare, permission-gated |
| 9 | Safety commands: pause / flatten / kill | anywhere | typed confirm + 2FA; **arming live is CLI-only, never console** |

## 3. The default tabs (formerly "places"/"sections" — concept removed)

Eight SEED TABS of the root Tabbed container — not a fixed concept; each
is a named child of the one tree (tiling.md), deletable/renamable, with
per-container focus memory. Esc pops within a tab's tree.

```
MONITOR   the landing dashboard: account, bots, brokers, activity   (rank-1 task)
OBJECTS   entity browser: records of each type, relations           (CRUD, wiring)
SCHEMA    type designer: properties, relations, cardinality         (meta-schema)
GRAPH     the live DAG, rendered from types + feeds edges           (read view of the engine)
PLUGINS   descriptor-generated config forms                         (exists today)
EVENTS    live activity: runs, alerts, + the console's own op log   (trust surface)
ALERTS    price-alert definitions: arm, edit, delete                (POST/DELETE /alerts)
ADMIN     users, groups, secret names                               (permission-gated)
```

ALERTS is its own section (not just a MONITOR panel): defining an alert is a
write (`POST /alerts {symbol, op, price, message}`, RunCommands permission,
`dd` delete), while MONITOR only glances at what's armed; fired alerts stream
into EVENTS via the SSE nudge.

Number keys `1`–`7` jump straight to a place; the tab bar in the header
shows them in order with the active one lit. The current SETTINGS/TYPES/
OBJECTS/PLUGINS sections map onto this as: SETTINGS→ADMIN, TYPES→SCHEMA,
OBJECTS→OBJECTS, PLUGINS→PLUGINS; MONITOR, GRAPH, EVENTS are new.

**Custom views** (the "terminal UI defined in the database" principle) are
not an eighth place: a `view` entity type defines *records* — name, source
(route or entity type), columns, filter, sort — and each enabled `view`
record materializes as an extra tab inside MONITOR or OBJECTS. The UI's own
configuration lives in the same store it edits, exactly like `keybinding`
records already do.

> **2026-07-29 (rev 2):** sections abolished; then workspaces-as-records
> superseded the same day by NAMED TAB CONTAINERS — the root of the one
> Tile tree is a Tabbed split; the tab row IS the tree; jump keys bind to
> container names. Workspace records (the 8 below ship as seeds), and the footer is removed
> (chrome = one tab row; `:`/status are transient; truth-strip is a
> widget with a forced danger banner exception). See tiling.md §1.

## 3b. The composition hierarchy (the operator's taxonomy)

Every screen decomposes the same five ways — the shared vocabulary for code,
docs, and future `view` records:

```
App                the console: ONE Tile tree, root = Tabbed
└─ Named tabs      children of the root (seed defaults: MONITOR … ALERTS);
                   tabs nest anywhere — there is no "section" concept
   └─ Layouts      how a section arranges space: the Tile tree
                   (i3-copied — see tiling.md); single panes
                   (records/form/sheet) until they become widgets
      └─ Panels    the widgets in tree leaves (BOTS, BROKERS, Records, …)
         └─ Components   what fills a panel: a table, a form, a key/value
                         list, a flow strip
            └─ Elements  the atoms: cells, editors, markers, status spans
```

Layouts are one mechanism now — the Tile tree — but the levels never change.

**Grilled-and-decided (2026-07-24):** panels in multi-panel layouts are
FOCUSABLE (now via `Ctrl-w` h/j/k/l — tiling.md; the focused widget gets a cursor + contextual
actions); `view` records may declare the FULL hierarchy — a new Section
with its own Layout tree of Panels/Components, whole screens as data; the
push/pop deck is RETIRED (2026-07-27, tiling.md §9) — traversal is tiled
master–detail; editing is
FORMS-ONLY — every write goes selection → form → Save → GraphOp.

## 4. The navigation grammar

```
:            command line (from anywhere) — fuzzy over places, types,
             plugins, records, and verbs; empty input shows the discover
             list (places + recent). Mnemonics: :mon :o[bjects] :s[chema]
             :g[raph] :pl[ugins] :ev[ents] :adm — plus ":o asset",
             ":pl coinbase" to land scoped.
1..7         jump to place                 Esc      pop one level
Tab / ←→     move focus between panes      Enter    drill into selection
j/k ↑↓       move within a pane            /        filter (persists across refresh)
?            executable help overlay       F5       hard reload
```

Verbs stay contextual and single-key exactly as today (`n` new, `e` edit,
`d d` delete, `r` relations, `a`/`x` link/unlink, Space toggle) — the
noun-first pattern. All bindings remain data (`keybinding` records override
per mode).

**The friction ladder** (pattern 8):

| Consequence | Cost |
|---|---|
| read / navigate | one key |
| create / edit | form + explicit Save |
| delete a record | `d` `d` (double-press) |
| delete a type | refused while records exist (server 409) |
| pause / resume / flatten / kill | typed word confirm + YubiKey OTP (`/commands`) |
| arm real money | **not in the console.** CLI + operator flags only |

## 5. Screen anatomy (every place, same chrome)

```
 1 MONITOR  2 SETTINGS … 8 ALERTS                               (menu: tabs only)
 ───────────────────────────────────────────────────────────────
  [content: the Section's Tile tree of widgets — tiling.md]
 ───────────────────────────────────────────────────────────────
 ✓ saved band1              PAPER · kill:ok · $10412 · RECORDS 3/12 ▸ live
 ⌕ : search · 1-9 menu                     n new · dd delete · ? help
```

- **Header**: wordmark, numbered place tabs (active lit), then the truth
  that must never be off-screen: **mode (paper/live), server, kill-switch
  state, equity** (from `/account`). Red header stripe if kill-switch is
  tripped or the server is unreachable.
- **Crumbs**: the current stack, walked backwards by Esc (k9s pattern).
- **Hint bar**: generated from the active keymap table (already true).
- **Status bar**: last action + severity color (left); mode, list position,
  and live/paused indicator (right).

## 6. The places, wired to real data

Every panel names the route that feeds it (from the surface inventory).

### MONITOR — the landing screen
| Panel | Source | Refresh |
|---|---|---|
| Account strip: equity, allocated, exposure, kill-switch | `GET /account` | tick |
| Bots table: name, instrument, state, sleeve, position, last target | `GET /bots` | tick |
| Brokers: connected/paper, secrets-ready | `GET /brokers` | tick |
| Order-flow counters: proposed/approved/rejected{code}/fills | `GET /metrics` (Prometheus text) | tick |
| Recent runs (id, kind, return) + alerts | `GET /runs`, `GET /alerts` | SSE nudge → refetch |

### OBJECTS — the entity browser (exists; gains)
Master–detail: records list left, selected record's props + relations right
(no extra keystroke to "open" — pattern 9). Identity-keyed selection (fix:
today's `sel` is an index). Custom `view` records add scoped tabs.

### SCHEMA — the type designer (new; API exists)
Master–detail: types list left; right pane = the TypeDef as an editable
form — name (`valid_ident`: letters/digits/`_`, no leading digit), kind
(fixed 5: group/person/place/thing/asset), properties (key, label, type:
Text/Number/Date/Bool/Enum+options/Reference+target, required), relations
(edge, target type, cardinality One/Many). `PUT /entity/types/{name}`
on Save; delete surfaces the server's 409 ENTITY.IN_USE plainly. Editing a
type that drives the DAG *is* engine mutation — the form says so.

### GRAPH — the engine, visible (new)
The console can already *compute* the desired DAG the way the reconciler
does: types + `feeds` relations from `/entity/*`. Render nodes grouped in
topological tiers with box-drawing edges; Enter on a node jumps to its
OBJECTS record. Panel footnote states what this is: *desired* state from
the store. Live per-node throughput needs `node_metrics` over HTTP —
logged as a server gap below.

### PLUGINS — as today, plus instance keys (`coinbase.backup`) surfaced.

### EVENTS — the trust surface (new)
Three tabs: **Activity** (SSE-nudged runs + fired alerts), **Ops log** —
every GraphOp/API call this console issued, lazygit-style (client-side,
already funneled through `Client::apply`, so the log is one `Vec` away) —
and **Runs** (drill into `/runs/{id}`: equity curve as a braille sparkline,
fills, rejections).

### ADMIN — users/groups/secret-names (`ManageUsers`/`ManageSecrets`
gated); panes hide (with a one-line "no permission" note) when the token
lacks the permission rather than erroring on use.

## 6b. The tiling model — the console IS an i3 for panels (2026-07-26)

> Full internal spec (i3's architecture copied onto our types):
> [tiling.md](tiling.md) — the Tile tree, focus markers, normalization
> invariants, TileCmd language, render function, record persistence.

The content area is a tiling window manager over panels; i3's model, mapped:

| i3 concept | console equivalent |
|---|---|
| workspace | a Section (1-9 switches, like i3 workspaces) |
| container tree | the Region tree (Rows/Cols splits, weighted) |
| window | a Widget (BOTS table, a form, a records list) |
| focused window | the focused Panel — accent border/title, receives keys |
| $mod keys | neovim window grammar instead: `Ctrl-w` pending (tiling.md §4) |
| focus / move / resize / split / close / add | `Ctrl-w` h/j/k/l · H/J/K/L · +-<>= · s/v · q · n |
| layout saving | the tree persists as a `view` record per Section (GraphOp) |

Rules: every Section owns one tree; panels are the i3 "windows" and any
panel kind can tile anywhere (a records list next to a monitor table next
to a records list); focus is single; all verbs live in the
`keybinding`-overridable `Ctrl-w` layer; the tree is data end-to-end — render is interpretation, edits
are GraphOps, so a sculpted workspace is persisted schema and follows the
operator. Empty regions collapse; weights renormalize on remove.

**Placing & rearranging (the operator is the layout author):**

```
place      Ctrl-w n → widget picker (fuzzy: built-ins · records of <type>
           · .rhai script widgets · custom views) → Enter drops it in
rearrange  Ctrl-w H/J/K/L drags the focused widget through the tree —
           swap with neighbor, or push into/out of a split
resize     Ctrl-w +/-/</>/= reweights            split  Ctrl-w s/v
remove     Ctrl-w q closes the focused widget; its region collapses,
           weights renormalize — no dead space
persist    every edit writes the Section's `view` record (GraphOp) —
           the arrangement follows the operator; F5 re-reads it
```

The widget picker is schema-fed: its list = built-in panel kinds ⊕ one
entry per entity type ("records of …") ⊕ enabled custom views — so new
types automatically become placeable widgets.

**Startup restore (the console is stateless — the store is the memory):**

On launch the app rebuilds itself entirely from entity records, in order:

1. `theme` records → palette (else built-in navy)
2. `keybinding` records → keymap overlays (else defaults)
3. `view` records → each Section's layout tree + every widget's own
   config (which entity type a records widget shows, its filter/sort,
   a Detail's target) — placements land exactly where the operator left them
4. `console-state` record → last active section + focused widget, restored
   so reopening feels like never having left

Missing/invalid records degrade to defaults silently (noted on the status
line, never fatal) — a fresh database still boots a working console with
the built-in MONITOR tree. Writes happen on each edit (not on exit), so a
crash loses nothing. Records are per-user once config scoping lands.

Build order: (1) focus in the tree + focused-panel keys, (2) move/resize/
split/close/add verbs, (3) persist per-Section trees as `view` records,
(4) fold MONITOR's fixed grid into a default tree record.

## 7. Live data discipline

- Idle tick (3s) refreshes the visible pane; **never** during form entry,
  filtering, or a pending confirm (already true). SSE nudges (`alerts`,
  `{"run":…}`) trigger targeted refetch instead of polling `/runs`.
- Selection is re-anchored by id after every refresh (pattern 5).
- `p` pauses live refresh; the status bar shows `▸ live` / `‖ paused`.
- Filters persist across refreshes.

## 8. Server gaps this design surfaces (backlog, not blockers)

1. **Read the live graph**: `GET /graph` returning the applied `GraphSpec`
   (+ per-node `node_metrics` counters, currently computed then filtered
   out before the sink). GRAPH renders desired-state without it; live
   state needs it.
2. **Typed SSE events**: today the stream carries two refetch strings;
   orders/fills/node-metrics as typed events would make MONITOR/EVENTS
   push-driven.
3. **`/orders`, `/positions` routes** — live order/position detail is only
   available aggregated (`/account`, `/bots`) or per-run (`/runs/{id}`).

## 9. Build order (ON HOLD — planning only)

1. ~~MONITOR + truth-strip~~ · ~~command line `:` + numbered menu~~ — done.
2. **The tiling core** — stages 1-4 in [tiling.md](tiling.md) §8 (tree,
   Ctrl-w verbs, `view`-record persistence, MONITOR/Records as widgets;
   removes Pane::Deck). This absorbs the old "view records → custom tabs"
   step and the focusable-panels decision.
3. **SCHEMA** designer (API exists; unlocks "create and manage schemas").
4. **EVENTS** with the ops log and SSE nudges · **ALERTS** section.
5. **GRAPH** desired-state view; propose `GET /graph` server-side.
6. **Identity-keyed selection + pause** across all live tables.
7. **Scripted .rhai widgets** (tiling.md §9b).

Each step lands green through the full gate and is independently useful.
