# Console widget plugins

A **widget plugin** extends `quant console` with a custom widget written in
[Rhai](https://rhai.rs). It sits on the exact same
[`Widget`](../../../src/console/widget.rs) interface as the built-in widgets
(account, bots, brokers, …) and is placed into the tiling layout the same way.
This is the console's own plugin system — distinct from the engine's
`rhai_node` DAG scripts, which run **in the server** and are a separate
subsystem (see [tiling.md §9](tiling.md)).

Runnable starters live in [`examples/console-widgets/`](../../../examples/console-widgets/).

## Where scripts live

```
~/.config/quant/console/
├── keybindings.json      # your key overlay (i3-style)
├── theme.json            # colors
├── tree.json             # saved layout
├── trusted.json          # the trust ledger (managed by :widgets trust)
└── widgets/
    ├── equity.rhai       # a widget plugin → kind `script:equity`
    └── bots.rhai         # a widget plugin → kind `script:bots`
```

A file `widgets/<name>.rhai` provides a widget of kind `script:<name>`. The
console is self-contained: it loads its scripts locally; the server provides
**data only**.

## The contract

A script defines up to four functions. Only `view` is required.

```rhai
fn meta()       { #{ title: "My Widget", min_w: 20, min_h: 3 } }   // optional
fn data_needs() { ["/account", "/bots"] }                          // optional
fn view(data)   { [ #{ key: "r1", cells: ["a", "b"] } ] }          // required
fn on_key(key)  { if key == "r" { "consumed" } else { "ignored" } } // optional
```

### `meta()` → map

Static shape hints. `min_w`/`min_h` (cells) drive the min-size rule: below that
size the tile shows a `▢` placeholder rather than a squashed table. Defaults:
`min_w = 10`, `min_h = 1`. Values are clamped to `1..=400`.

### `data_needs()` → array of route strings

The server routes this widget reads. The console fetches and coalesces them on
the idle cadence; `view` receives **exactly these keys** in its `data` map (so
declaring only what you use bounds the work per frame). Returning `[]`, or
omitting the function, means the widget needs no server data.

Routes you can read (all read-only GETs):

| Route | Payload |
|-------|---------|
| `/account` | `{ equity, kill_switch, … }` |
| `/bots` | `{ bots: [ { name, instrument, state, position } ] }` |
| `/brokers` | `{ brokers: [ { name, connected, paper } ] }` |
| `/runs` | `{ runs: [ … ] }` |
| `/alerts` | `{ alerts: [ … ] }` |
| `/metrics` | Prometheus text, delivered as a single JSON string |
| `/entity/types` | `{ types: [ { name, props } ] }` |
| `/entity/of/<type>` | `{ entities: [ { id, props } ] }` |

### `view(data)` → array of rows

Pure. Turns `data` into the rows the renderer paints. `data` is a map of
`route → parsed-JSON` (`()` for a route that has not arrived yet — guard for
it). A **row** is `#{ key, cells }`:

- `key` — a **stable identity** (an id/name, never the row index) so the
  console's selection and scroll survive a data refresh. Missing/empty keys
  fall back to `row<i>`.
- `cells` — an array. A cell is either a plain string (left-aligned, default
  tone) or a map `#{ text, align, tone }`:
  - `align`: `"left"` (default) or `"right"`.
  - `tone`: `"text"` (default), `"muted"`, `"ok"`, `"warn"`, `"danger"` — the
    theme maps these to colors, so tone carries *meaning*, not a raw color.

If `view` raises a Rhai error, the widget renders a single danger-toned error
row instead of taking down the console.

### `on_key(key)` → "consumed" | "ignored"

Optional. When the widget is focused and the tile layer did not claim the key,
the console calls `on_key` with a chord string (`"j"`, `"ctrl-x"`, `"enter"`).
Return `"consumed"` (or `true`) to swallow it, `"ignored"` (or anything else)
to let it fall through. **A script may only swallow or ignore a key** — it
cannot request an effect, so it can never write an entity, place an order, or
arm money.

## Trust & the `:widgets` commands

A script is **inert until trusted**. Trust is pinned to the file's exact bytes
(SHA-256, recorded in `trusted.json`), so editing a trusted file re-gates it —
dropping or editing a `.rhai` never auto-runs it.

From the `:` command line inside the console:

| Command | Effect |
|---------|--------|
| `:widgets list` | Show loaded scripts and why others were skipped. |
| `:widgets trust <name>` | Trust the current bytes of `widgets/<name>.rhai` and reload. |
| `:widgets reload` | Re-scan the widgets dir under the current trust ledger. |

Then `Ctrl-w n` (add-widget picker) lists trusted scripts as `script:<name>`.

## Security model

The console runs with the operator's token, so a widget can *read* whatever the
operator can. The guards that matter:

1. **Read-only.** `meta`/`data_needs`/`view` are pure over the snapshot;
   `on_key` may only swallow/ignore. A script produces rows and a key verdict —
   never a write request. The write/arm/reserved-output paths are
   compiled-trusted-only and unreachable from here.
2. **Sandboxed engine.** Rhai has no filesystem or network access; `eval` is
   disabled; operations, call depth, string/array/map sizes are bounded, so a
   runaway script errors out instead of hanging the console.
3. **Trust is bytes-exact** (above), containing the supply chain.
4. **Server RBAC is the real wall.** Every route a widget reads is still
   authorized server-side against the operator's token.

## Adding a *built-in* widget

Built-ins live in [`src/console/widget.rs`](../../../src/console/widget.rs).
To add one: implement `Widget` (`meta`/`data_needs`/`view`, and `on_key` if
interactive), add a `build()` arm mapping its kind string to the struct, and
add its kind to `catalog()` so the picker offers it. Scripts are the
zero-recompile path; built-ins are for widgets that need Rust (heavier parsing,
interactive write flows through `Request` effects).

See also: [architecture.md](architecture.md) · [tiling.md](tiling.md) ·
[widget-contract.md](widget-contract.md).
