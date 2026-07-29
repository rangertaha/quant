# Developing the console

The console is a client: everything it draws comes from HTTP to a running
`quant serve`, or from a data source it reads directly.

> **There is no longer a mock server.** `quantui-mock` — a second binary that
> spoke the console's side of the contract with invented data — was removed, and
> with it the ability to build, run and iterate on `tui/` with no engine. That
> was the reason it existed: this crate deliberately does not depend on `quant`,
> so without a stand-in, changing a widget means building and starting the whole
> engine. If that gets painful, `docs/planning/` has a standalone simulator in
> the backlog which was always the better home for the harder fault injection
> (half-open sockets, truncated frames, reconnect storms).

## Console-local config

Three files under the console's config directory (`~/.config/quant/console/` on
Linux), all read once at startup and all optional — read if present, defaults if
not, and a malformed file warns rather than refusing to start:

| File | Holds |
|---|---|
| `settings.json` | console behaviour (`slide_ms`, …) |
| `theme.json` | colours, border style and which edges are drawn |
| `sources.json` | the data sources a grid widget can be pointed at |

`sources.json` is the one that is **seeded**: on a first run with no file, the
built-in sources are written out, so configuring one starts from a file that
already exists and already works.

```json
{
  "sources": [
    {"name": "SQLite", "kind": "sqlite", "dsn": ""},
    {"name": "SurrealDB", "kind": "surrealdb", "dsn": ""}
  ]
}
```

Every `name` shows in the SOURCE dropdown of a data-grid widget's config, plus
whatever the widget is currently pointed at (so a source that has since been
removed from the file is still visible rather than silently blank). An empty
`dsn` means the server's own default for that engine. A list that parses
**replaces** the built-ins — including an empty one, which means "none".
