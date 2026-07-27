# Developing the console

The console is a client. Everything it draws comes from HTTP, so historically
changing a widget meant building the engine, starting `quant serve`, and getting
data into it — three steps involving a crate `tui/` deliberately does not depend
on.

`quantui-mock` removes them. It is a second binary in this crate that speaks the
console's side of the contract and nothing else.

```sh
cargo run -p quant-tui --bin quantui-mock          # terminal one
cargo run -p quant-tui --bin quantui -- --url http://127.0.0.1:8099
```

That is the whole setup. No config, no token, no database.

> The mock serves **invented data**. It is a development tool: loopback-bound,
> unauthenticated by default, and unable to place an order because there is
> nowhere for one to go.

## What it gives you

**A world that moves.** Prices walk, bots propose and fill, counters climb, runs
land. A console rendering a frozen fixture exercises none of what a console
is — refresh, cursor identity across a refetch, an alert rule firing on a
crossing.

**A world that replays.** `--seed N` fixes the entire series, including which
requests the fault injector fails. "The row was wrong" becomes reproducible.

**Writes that stick.** Create, edit, delete, link and unlink mutate the mock's
state, so the console's whole CRUD path round-trips exactly as it does against
the server.

**A log worth watching.** Every request served and every engine event invented
goes to stdout with a timestamp and a level, so a widget that renders nothing is
immediately distinguishable from a widget that never fetched:

```
15:05:12.409 INFO  engine.bot     momo-btc proposed BUY 0.1292 BTC-USD @ 64101.85
15:05:12.409 INFO  engine.broker  momo-btc: filled BUY 0.1292 BTC-USD @ 64101.85 (position 0.8792)
15:05:14.804 DEBUG http           GET /entity/record/trader:ada-okafor/related/trades → 200 (0.1ms) 1 related
15:05:14.846 WARN  http           GET /entity/of/nonesuch → 404 (0.2ms) unknown entity type: nonesuch
```

The same stream is served on `GET /logs`, so it can be read from inside the
console too.

## Driving the states that are hard to reach

| You want to see | Run |
| --- | --- |
| The red LIVE chrome and the armed-broker alarm | `--live` |
| The kill-switch alarm | `--kill-switch`, or trip it while running (below) |
| The "server unreachable" alarm | stop the mock |
| Slow fetches | `--latency-ms 800` |
| Error handling, the danger banner | `--error-rate 0.3` |
| One fixed frame, for a screenshot | `--frozen` |
| The auth path | `--token secret`, then `QUANT_TOKEN=secret quantui …` |

The kill switch can be driven without restarting either process:

```sh
curl -XPOST http://127.0.0.1:8099/mock/kill-switch -d '{"tripped":true}'
curl -XPOST http://127.0.0.1:8099/mock/kill-switch -d '{"tripped":false}'
```

`/mock/*` and `/logs` are the mock's own surface and are namespaced so they can
never be mistaken for part of the server contract.

## The seeded world

Four entity types — `team`, `trader`, `instrument`, `venue` — chosen so that
between them they exercise every form input the console can render (Text, Bool,
Enum, Reference) and the relations modal. Ids are readable (`trader:ada-okafor`,
`instrument:btc-usd`) and contain the `:` a real record id does, so the
console's id-in-a-URL handling is exercised rather than dodged.

Five bots, four brokers, six plugins (including secret fields, which are served
by reference and never by value), fourteen runs, four price alerts.

## Keeping the mock honest

The payloads are the server's contract, not the mock's. Every JSON key the mock
emits is one `src/console/widget/builtins.rs` reads, and the two live in
separate binaries so the compiler cannot check them against each other. The
tests in `src/mock/world.rs` do it instead — `payloads_carry_exactly_the_keys_the_widgets_read`
asserts both the keys **and their types**.

That test earned its keep on the first run. `position` is a `Decimal` on the
server, and `Decimal` serialises as a *string*; the mock sent a number, the bots
widget reads it with `sstr`, and every row's POSITION column rendered as `—`. A
mock that drifts from the widgets is worse than no mock, because it renders
blank and the widget takes the blame.

If you add a widget or change a payload, add the shape here in the same change.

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

## What the mock is not

It is not the troubleshooting simulator. Half-open sockets, truncated frames,
reconnect storms, backpressure and clock skew need a process built for it;
`--latency-ms` and `--error-rate` are the two conditions cheap enough to be
worth having in a tool this size.

It adds no dependencies. The HTTP server is a few hundred lines on `std::net`,
because pulling a framework in for a development fixture would put the server's
dependency tree back into a crate whose whole point is not having it.
