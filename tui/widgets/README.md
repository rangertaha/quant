# Console widget plugins — examples

These are starter [console widget plugins](../../docs/planning/console/widget-plugins.md):
small `.rhai` scripts that add a custom widget to `quant console`, on the same
interface as the built-in widgets.

| File | What it shows |
|------|---------------|
| [`hello.rhai`](hello.rhai)   | The minimum: just a `view` returning static rows. |
| [`equity.rhai`](equity.rhai) | `data_needs` + `meta`; reading a route; toning cells by meaning. |
| [`bots.rhai`](bots.rhai)     | Iterating a JSON array into rows with stable keys; the `on_key` hook. |
| [`escalate.rhai`](escalate.rhai) | A **listener** attached to a grid widget (`script:` config): `on_alert`/`on_submit` hooks returning `notify` actions. |

## Install one

```sh
mkdir -p ~/.config/quant/console/widgets
cp examples/console-widgets/equity.rhai ~/.config/quant/console/widgets/
```

Then, inside `quant console`:

```
:widgets trust equity      # trust the exact bytes now on disk
Ctrl-w n                    # add-widget picker → choose `script:equity`
```

A script is **inert until trusted**, and trust is pinned to the file's exact
bytes — editing the file re-gates it, so you re-run `:widgets trust <name>`
after every change (or `:widgets reload` to pick up newly-trusted files). This
is the supply-chain guard: dropping or editing a file never auto-runs it.

## The contract, in one screen

```rhai
fn meta()       { #{ title: "…", min_w: 20, min_h: 3 } }   // optional
fn data_needs() { ["/account", "/bots"] }                  // optional
fn view(data)   { [ #{ key: "r1", cells: ["a", "b"] } ] }  // required
fn on_key(key)  { "ignored" }                              // optional
```

- `view(data)` is **pure**: `data` is a map of `route → parsed-JSON` for exactly
  the routes you declared, and you return rows. A row is `#{ key, cells }`; a
  cell is a plain string or `#{ text, align: "left"|"right", tone: "text"|
  "muted"|"ok"|"warn"|"danger" }`.
- `on_key(key)` may only return `"consumed"` or `"ignored"`. A script **cannot**
  write data, place orders, or arm money — see the
  [full doc](../../docs/planning/console/widget-plugins.md) for the security
  model and the list of data routes you can read.
- A widget script has **no notice channel**: `notify`/`info`/`warn`/`alert`/
  `critical` exist only for LISTENER scripts, which have somewhere to put them.
  Calling one from a `view` is an error, drawn as the widget's error row. Use
  `log("…")` to trace — it goes to the console's log file and shouts at nobody.
- A listener's actions are **bounded**, whether raised by calling `warn()` or by
  returning an array: past 64 the rest are dropped and one notice says so. Each
  action costs real work on the UI thread, so an unbounded list is a freeze.
