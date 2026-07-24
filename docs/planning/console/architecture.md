# Console architecture (diagram-first)

The entry point for the console design. **Read the diagrams top to bottom** —
the prose under each only names what the picture already shows. Full specs:
[plan.md](plan.md) (forward build + security), [tiling.md](tiling.md) (the
authoritative layout/keys/scripting core), [design.md](design.md) (research +
widget data sources), [widget-contract.md](widget-contract.md) (the
`Widget` trait, concurrency, performance),
[widget-plugins.md](widget-plugins.md) (authoring `.rhai` widget plugins), and
[widget-interaction.md](widget-interaction.md) (the shared Grid substrate —
modes, scroll, search, highlight, alerts).

## 1. Overview — self-contained console, server for data only

![Overview](diagrams/1-overview.svg)

The console loads everything about *itself* from a local config folder and
reaches the server only for **data**. Config (keybindings, theme, layout,
widget scripts) is local and per-machine; data (entities, trading state) is
remote. The two Rhai worlds — console widget scripts vs. engine `rhai_node`
nodes — are separate subsystems (diagram 5).

## 2. The Tile tree

![Tile tree](diagrams/2-tile-tree.svg)

One tree, root `Tabbed`. Named children are tabs; splits (Rows/Cols) divide
space by ppt weights; widgets are the leaves. Focus is a path of per-container
markers (a stable reference, not an index), so it survives normalization.
Blank start = an empty root — the operator builds everything.

## 3. The update loop (TEA)

![Update loop](diagrams/3-loop.svg)

Every mutation takes one path: key → sequence trie → command → **pure**
update → **pure** normalize → render, with effects (local layout persist,
server content writes) requested at the edges. The pure core has no I/O.
Typing a filter/form bypasses the trie (insert vs. normal, like vim).

## 4. Internal systems — how the parts communicate

![Internal systems](diagrams/6-internal-systems.svg)

Solid = control flow, dashed = data/effects. Input → keymap → dispatcher →
the pure model (update + normalize) → render → frame. The data client and
script host sit at the edges; the pure core never does I/O — it emits
requests that the edges fulfil.

## 5. Two Rhai subsystems — do not conflate

![Rhai subsystems](diagrams/5-rhai-subsystems.svg)

Console widget scripts (`meta`/`view`/`on_key`, in the console, from
`widgets/`) are not engine `rhai_node` scripts (DAG nodes, in the server,
from the plugins dir). The only bridge is that a widget's `ctx.submit` may
write an entity the engine later loads — validated entirely server-side.

## 6. Concurrency — one UI thread, effects on a pool

![Concurrency](diagrams/7-concurrency.svg)

The UI thread owns the Model and never blocks: `update`/`normalize` are pure
and only enqueue effects; a tokio pool fetches, results return as messages
folded into a snapshot cache, and `view` reads last-good values. Stale
results are dropped by generation counter. The full contract (the `Widget`
trait, this model, and the PERFORMANCE requirements) is
[widget-contract.md](widget-contract.md).

## 7. Security — layered, server is the only real wall

![Security](diagrams/4-security.svg)

Server RBAC authorizes every call; reserved output types and real-money
arming are engine/CLI-enforced and unreachable from the console; scripts are
trust-gated and mutate only on explicit keystrokes; safety chrome cannot be
hidden or paused. The `rhai_node` path allowlist is a server-side hardening
(engine subsystem), not a console concern.
