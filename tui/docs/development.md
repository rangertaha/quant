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
- **Every pane draws its frame, its label, and the line `<kind> — no data
  layer`.** That is deliberate rather than a bug you have found. A blank pane is
  indistinguishable from a producer that is working and has nothing to say, and
  refusing to be ambiguous about that is one of the replacement design's stated
  goals — so the placeholder states it outright.
- The `--url` flag and the session-file discovery behind it are still in place
  (`src/client/`), but nothing polls the server: the code that turned routes into
  rows went with the rest of the data layer.

So the honest summary is that this is currently a window manager you can develop
against, not a console you can watch data in. Layout, interaction and drawing
work are unblocked; anything that needs rows is blocked on
`console-plugins.md` steps 1–4.

**There is no mock server either.** `quantui-mock` — a second binary that spoke
the console's side of the contract with invented data — was removed along with
the routes it faked. It existed because this crate deliberately does not depend
on `quant`, so without a stand-in there was nothing to point a widget at. Its one
genuinely valuable test went with it:
`payloads_carry_exactly_the_keys_the_widgets_read` asserted the fake server's
payloads against what the widgets parsed, since two binaries cannot check each
other at compile time, and it had caught two real contract bugs. Under the new
design that check has a better home, because a node declares its schema on the
wire instead of the console inferring it.

## What you can drive today: `services/`

`services/gen.py` and `services/news.py` are standard-library Python producers
that already speak the outbound half of the wire the new design specifies, and
neither is compiled into anything. Nothing in the console reads them yet — the
manager that would run them is `docs/planning/task-manager.md`, also unbuilt —
but they run on their own and they are the reference shape:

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
