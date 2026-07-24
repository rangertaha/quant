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

## Listener scripts (attach to a grid widget)

A **listener** is a different use of the same trusted-script machinery: instead
of drawing a widget, it attaches to an existing **grid** widget (bots, runs,
brokers, alerts, records, table) and observes its events. Attach it via that
widget's config:

```json
{ "type": "trader", "script": "escalate" }
```

The script (still trusted with `:widgets trust <name>`) defines optional event
hooks:

| Hook | Fires when | Argument |
|------|-----------|----------|
| `on_alert(alert)` | an alert rule matches a row | `#{ severity, message, row }` |
| `on_submit(rows)` | a visual selection is submitted | array of row maps |
| `on_cursor(row)` | the cursor moves onto a row | a row map |
| `on_config(cfg)` | filters/columns/highlights/alerts are edited | the config map |
| `on_key(key, row)` | any key reaches the widget | key string + cursor row (or `()`) |

A **row map** is `#{ key, <column>: <cell-text>, … }`.

Each hook returns nothing, one **action**, or an array of actions. **One map is
one action** — a map naming several (`#{ hide: "a", show: "b" }`) applies only
the first it matches, in the order `notify`, `write`, `filter`, `hide`, `show`;
return an **array** to combine them. The available actions:

```rhai
#{ notify: #{ severity: "low"|"mid"|"high"|"critical", message: "…" } }
#{ write:  #{ type: "note", id: "…"?, props: #{ … } } }
#{ filter: "state eq STOP" }          // or [ "a eq 1", "b gt 2" ], or () to clear
#{ hide:   "pnl" }                     // or [ "pnl", "notes" ]
#{ show:   "pnl" }                     // or [ … ]
```

- **`notify`** raises a console alert (Notices widget **and** the server
  notifier — the same firing path as an alert rule).
- **`write`** requests an entity create (no `id`) or update (`id` given). It is
  **never silent**: the console pops an operator **confirm** showing the target
  and props, and only on approval does it go through the normal, RBAC-validated
  entity API (which rejects reserved types). Denials and approvals are logged.
  The `type`/`id` are validated to keep the request on the entity API — a value
  containing `/`, `\`, or `..` is refused, so a script can't use URL
  normalization to redirect a confirmed write to another endpoint (e.g.
  `/orders`). The `props` are converted with a bounded nesting depth.
- **`filter`** replaces the grid's row **query** with the given compact
  `col op value` expressions (`()` / `[]` clears it); **`hide`**/**`show`**
  remove/add columns from the view. An expression that does not parse is
  **refused** (the whole action is ignored and a notice explains why) — a typo
  never silently clears your saved filters; clearing requires an explicitly
  empty list. These reshape the grid's own display —
  exactly what the operator can do in **edit** mode — so they apply immediately
  with **no confirm** and the new view is persisted to the layout. They touch no
  data and no money: a script still cannot change a record, place an order, or
  arm anything through them.

**A listener has no other outward power** — it cannot place an order, arm money,
or mint a reserved output type; those are compiled-trusted-only and unreachable
from a script.

**Non-blocking.** Listener hooks run on the UI thread but on a *tighter* Rhai
operation budget than `view` (they fire on every key/alert). Combined with no
filesystem/network access and `eval` disabled, a hook cannot do blocking I/O or
hang — a runaway hook hits the cap and returns no actions. A hook's return value
is consumed without deep-cloning and converted with a depth cap (the deep
remainder is torn down iteratively), so a pathologically nested value can't
overflow the console's stack via the conversion. Example:
[`examples/console-widgets/escalate.rhai`](../../../examples/console-widgets/escalate.rhai).

## Adding a *built-in* widget

Built-ins live in [`src/console/widget.rs`](../../../src/console/widget.rs).
To add one: implement `Widget` (`meta`/`data_needs`/`view`, and `on_key` if
interactive), add a `build()` arm mapping its kind string to the struct, and
add its kind to `catalog()` so the picker offers it. Scripts are the
zero-recompile path; built-ins are for widgets that need Rust (heavier parsing,
interactive write flows through `Request` effects).

See also: [architecture.md](architecture.md) · [tiling.md](tiling.md) ·
[widget-contract.md](widget-contract.md).
