# Developing the console

`quantui` is one crate with one binary, and it is deliberately not part of the
engine's dependency tree. That is what makes it pleasant to work on: **174
dependencies against the engine's 604**, and none of DataFusion, Arrow, Parquet
or SurrealDB. A change to a border style does not rebuild a query planner.

Both numbers are the unique packages in
`cargo tree -p <crate> --edges normal --prefix none | sed 's/ (\*)$//' | sort -u`
— normal edges only, so dev- and build-dependencies are out, and a subtree cargo
prints once and then abbreviates counts once. Re-measure rather than trust the
number; it moves.

```sh
cargo check -p quantui        # from anywhere in the workspace
cargo test  -p quantui        # the whole suite, including the render tests
cargo run   -p quantui        # the console itself
```

From inside `tui/` the `-p quantui` is redundant and `cargo run` is enough.

> **`use quant::…` will not compile here, and that is the point.** The console
> cannot open the catalogue, the event store or the auth database, because the
> crate that knows how is not a dependency. If you find yourself wanting it, what
> you want is a route on `quant serve` or — increasingly — a node on the wire
> described in `docs/planning/console-plugins.md`.

## There is nothing to look at yet

**The data layer has been deleted rather than migrated.** Route polling, the
data-source drivers, the widget trait and every built-in widget, and the
hand-written config editor are all gone; the replacement is designed and not
built. See `docs/architecture.md` §3 for what went and why, and
`docs/planning/console-plugins.md` for what replaces it.

What that means in practice when you run the console:

- The window manager works. Splits, tabs, floats, focus movement, renaming,
  the `:` line and its completion, the which-key drawer, the help screen, the
  theme, `:perf` — all of it is live and all of it is testable.
- **A `table` pane draws rows from the bus.** The service manager runs a node,
  the node's points land on the bus, and the pane draws them with columns taken
  from the node's own manifest. `cargo run -- --dev` is a console with a
  1000-instrument tape in it.
- **Every OTHER pane draws its frame, its label, and `<kind> — no data layer`.**
  `health` and `perf` compute their own rows and are not yet wired to it; that
  placeholder is deliberate rather than a bug you have found. A blank pane is
  indistinguishable from a producer that is working and has nothing to say, and
  refusing to be ambiguous about that is one of the replacement design's stated
  goals — so the placeholder states it outright. The same rule is why a pane
  bound to a topic that is not there says which, and why a pane with two feeds
  and no instruction asks instead of guessing.
- The `--url` flag and the session-file discovery behind it are still in place
  (`src/client/`), but nothing polls the server: the code that turned routes into
  rows went with the rest of the data layer. **Rows no longer come from the
  server at all** — they come from nodes, which is the point of the replacement.

So the honest summary is that data flows: `console-plugins.md` steps 1–4 and
`task-manager.md` steps 1–3 are built, and a pane can watch a live feed. What is
still missing is everything an operator does TO that data — a pane's own cursor,
filters and alerts over a topic, and the config form generated from a node's
manifest — plus the manager's DAG half (groups, `After`/`Pipe`, custom actions
on stdin).

**There is no mock server, and there no longer needs to be one.** `quantui-mock`
— a second binary that spoke the console's side of the contract with invented
data — was removed along with the routes it faked. Its replacement is not another
binary but the ordinary path: `services/gen.py` is a NODE, the service manager
runs it exactly as it would run a real feed, and the console has no idea the
prices are invented.

Its one genuinely valuable test came back with it. That test —
`payloads_carry_exactly_the_keys_the_widgets_read` — asserted the fake server's
payloads against what the widgets parsed, because two binaries cannot check each
other at compile time, and it had caught two real contract bugs. The equivalent
is `the_bundled_services_land_real_points_on_the_bus` in `node::manager`, which
runs the actual scripts through the actual supervisor and fails if a single line
is refused. It is a better test than the one it replaces, because a node declares
its schema on the wire instead of the console inferring it.

```sh
cargo run -- --dev          # the console, with a 1000-instrument tape running
```

## What you can drive today: `services/`

`services/gen.py` and `services/news.py` are standard-library Python producers
that speak the outbound half of the wire, and neither is compiled into anything.
**The console runs them now:** `--dev` starts `gen`, and any node registered with
`quantui service add` starts on its own. They also still run standalone, which is
the fastest way to look at what they emit:

```sh
python3 services/gen.py  --count 1000 --seed 7 --rate 50 | head
python3 services/news.py --seed 3 --count 5
```

They are seeded and print their seed, so a bug seen once can be seen again.
`services/README.md` documents their stdin control channel and the stdout /
stderr contract.

## Where the console keeps its files

Everything is per-user and local; the console stores nothing on the server.

| | Path (Linux, non-root) |
|---|---|
| Config | `~/.config/quant/console/` |
| Layout, default profile | `~/.config/quant/console/tree.json` |
| Layout, named profile | `~/.config/quant/console/profiles/<name>/tree.json` |
| Action-event log, if enabled | `<data>/console/actions.jsonl` (off by default) |

`--config DIR` moves the config root, and it is applied before anything reads a
path — a directory that changed mid-run would leave half the files loaded from
one place and half from another. A superuser (Unix uid 0) gets `/etc/quant`
instead, unless `--config` says otherwise.

`--profile NAME` gives an independent, separately-saved workspace with its own
layout file and its own single-instance lock, so several consoles can run at
once. Keybindings and theme stay shared — they are not something you want to
diverge per workspace.

**A throwaway config directory is the easiest way to test first-run behaviour**,
since seeding only happens when a file is absent:

```sh
cargo run -p quantui -- --config /tmp/console-scratch
```

## Config files

Six optional files under `<config>/console/`, all seeded on first run with their
own defaults, all TOML because they are hand-edited and JSON cannot carry a
comment. `docs/architecture.md` §4 has the table and the rules that go with it —
in particular why four of the six are seeded entirely commented out, and why
`sources.toml` is no longer among them.

The one thing worth knowing before you add a seventh: a new config file is **one
entry in `config::all`** and nothing else. Three places used to enumerate "all
the config files" and each kept its own array, so three of them were seeded and
read while being checked by none of the class tests.

## Testing habits

- **Layout arithmetic is unit-tested separately from drawing.** A bad `Rect` is a
  panic that leaves the terminal in raw mode, which is a bad way to find out.
- **Rendering is asserted against a `TestBackend` string**, so a test says what
  the operator would see rather than what a function returned. Several of them
  run down to a 40×10 terminal, because that is where the arithmetic breaks.
- **Prefer a class test to a regression test.** The suite already walks every
  input owner (`no_shortcut_fires_while_anything_owns_the_keyboard`,
  `every_owner_that_holds_the_keyboard_is_drawn`) and every config file
  (`the_empty_on_purpose_templates_have_no_active_setting`,
  `the_architecture_doc_names_every_file_that_is_seeded`). Each of those exists
  because the same defect had already appeared twice, and each now covers the
  next instance without anyone remembering to.
- **`docs/architecture.md` is checked by the suite.** Its config table is
  asserted against `config::all`, and the pre-TOML file names are asserted
  absent. A doc that sends an operator to a file the console does not read is
  worse than no doc.

## Lints

`clippy.toml` disallows `Ord::clamp` — it panics when `min` exceeds `max`, and
three shipped crashes came from exactly that shape. Use `quantui::clamped`, which
resolves inverted bounds in favour of the ceiling rather than panicking.
