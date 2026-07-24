# Common widget interaction — the Grid substrate

Most console widgets show a **table of records queried from the server**. Rather
than each widget reimplementing scrolling, search, selection, highlighting, and
alerts, these live once in a shared **`Grid`** component that every data widget
embeds. A widget becomes a thin adapter — *what to query* and *how to shape
columns* — and the Grid owns *all interaction*. This is the model behind
"the most basic widget is a table; I want all widgets to support similar
functionality."

Companion: [widget-contract.md](widget-contract.md) (the `Widget` trait),
[widget-plugins.md](widget-plugins.md) (scripted widgets), [tiling.md](tiling.md)
(keys/modes).

## Per-widget modes

Independent of the App-level i3 modes ([tiling.md §9](tiling.md)), each widget
has its own mode, shown in its title (e.g. `bots · VISUAL`). `Esc` always
returns to `normal`; from `normal`, `Esc` is ignored so it bubbles to the tile
layer. The mode keys switch **directly** between modes — `e`/`i` and `v` work
from any mode, so visual↔edit needs no Esc-to-normal round-trip.

| Mode | Keys |
|------|------|
| **normal** | `j`/`k` row, `h`/`l` column, `g`/`G` top/bottom, `Ctrl-d`/`Ctrl-u` page, `/` search, `n`/`N` next/prev match · `v` visual · `e`/`i` edit |
| **visual** | `v` enter/exit · `j`/`k` extend row selection · `Ctrl-v` column selection · `y`/`Enter` submit selection · `e`/`i` → edit · `Esc` normal |
| **edit** | `e`/`i` enter · edit filters / columns / highlight rules / alerts · `v` → visual · `Esc`/`Enter` normal |

## Capabilities

1. **Query filters** — `[{col, op, value}]`, `op ∈ eq|ne|contains|gt|lt`.
   Applied client-side to loaded records (server-side push-down is a later
   optimization).
2. **Columns** — an ordered include list plus a hidden set; the visible columns
   form a horizontal window that `h`/`l` scroll.
3. **Highlight rules** — `[{col, op, value, target: row|cell, tone}]`; matching
   cells (or whole rows) take the theme `tone` (`ok|warn|danger|info|muted`).
   Tone carries meaning; the theme maps it to color.
4. **Alerts** — `[{col, op, value, severity, message}]`; a matching row raises
   an alert (routed to the Alerts widget / notifier), de-duped per row key.
5. **Search** — `/` substring over the loaded, filtered rows; `n`/`N` cycle
   matches.
6. **Selection + submit** — visual-mode row/column selection becomes a
   `Submit` request the runtime fulfils. The set of custom functions a
   selection can be submitted to is defined later; v1 records the selection and
   surfaces it (status/log).

## Architecture

- **`Grid`** (a struct, not a `Widget`) owns interaction + config state. It
  lives per-leaf in the existing `Store` (so cursor/mode/selection survive a
  data refresh), exactly like today's stateful widgets.
- The host **`Widget`** each frame builds `Vec<GridRow>` (a stable `key` + typed
  cells) from the snapshot and hands them to the grid; `grid.render()` returns
  the `Row`s the console paints — applying filters, search, column visibility,
  highlight rules, and the cursor/selection emphasis.
- **Viewport:** a new `Widget::on_area(&mut self, w, h)` (default no-op) is
  called during the render walk (which gains `&mut Store`) so the grid can
  scroll-to-cursor and window columns to the real width.
- **Keys:** the host's `on_key` delegates to `grid.on_key`, which returns
  navigate / consume / `Submit` / `ConfigChanged`. A config change marks the
  tree dirty so the widget's filters/columns/highlights/alerts persist to
  `tree.json`.
- **Row emphasis:** the render model gains a row-level emphasis
  (`none|cursor|selected`) so the cursor and visual selection read at a glance
  without fighting per-cell highlight tones.

## Widgets as adapters

| Widget | Grid over | Columns |
|--------|-----------|---------|
| `table:<type>`, `records:<type>` | `/entity/of/<type>` | from the type's props |
| `bots`, `runs`, `brokers`, `alerts` | their route | fixed |
| `account`, `flow` | their route | a small key/value / metric table |
| scripted (`.rhai`) | records the script returns | script-declared (opt-in; a script may still return raw rows) |

## Staging

1. **Grid core + normal mode** — scroll / search / columns / highlight +
   viewport plumbing; the `table` widget as the first host. ✅ **Done.**
2. **Migrate built-ins** — bots / runs / brokers / alerts / **records** are now
   Grid adapters (each keeps its own column formatting + semantic tone, and
   inherits all Grid interaction). Records layers entity CRUD (`n`/`e`/Enter/`r`/
   `dd`) on the grid cursor. ✅ **Done** (account/flow stay as small key/value
   tables — not grids).
3. **Visual mode** — selection + `Submit` request (stub consumer). ✅ **Done.**
4. **Edit mode** — in-widget config editor, persisted to the layout via a
   `SetConfig` effect the app merges into the focused leaf. A sectioned list
   (COLUMNS / FILTERS / HIGHLIGHTS / ALERTS): `j`/`k` navigate, `space` toggles a
   column, `d` deletes a rule, and `f`/`h`/`a` open a compact rule prompt:
   - filter — `col op value` (e.g. `state = RUNNING`)
   - highlight — `col op value tone [row|cell]` (e.g. `pnl < 0 danger row`)
   - alert — `col op value severity [message]` (e.g. `price > 100 warn breakout`)

   Filters apply (AND) on top of search; highlights tone matching cells/rows;
   alert rules are edited + persisted (firing is stage 5). ✅ **Done.**
5. **Alerts firing** — matching rows → notifier / Alerts widget.

## Security

Unchanged from [plan.md §4](plan.md): all queries are read-only and authorized
server-side (RBAC). `Submit` and alert actions are *requests* the runtime
fulfils, never widget-side I/O. Scripted widgets still cannot mint an effect —
a script adapter produces rows and a key verdict only.
