# CLI

> **Status: mostly design.** A handful of commands are implemented; the rest of
> this document is the target surface. See [index.md](index.md).

## What is implemented

This is the real command surface today, verified against `quant --help`
(primary names shown; `data` and `server` keep the older `backfill`/`serve`
aliases):

```bash
quant data run <SYMBOL> [--tf --from --to --venue]   # fetch candles (alias: fetch)
quant data status                            # what is stored, and where
quant data verify                            # gaps, duplicates, bad OHLC
quant data bars --sql "<DataFusion SQL>"     # query stored bars

quant backtest <SYMBOL> [--tf --from --to --bot --fast --slow
                         --cash --fee-bps --slippage-bps]

quant server [--bind --bot name=script.rhai:sleeve --equity
              --signal-source <file.toml>]   # repeatable, one file per source

quant plugin list | get <name> | config [name]  # plugins/users/groups console
quant login <user> · logout · status · tasks    # session + control-plane client
quant user … · group …                           # multi-user auth (local auth.db)
quant bot validate|list|log|… <name>             # bot lifecycle (validate is real)

quant tui [--url --interval]                      # full-screen terminal app
quant docs [--bind]                               # serve the OpenAPI reference
quant --completions <bash|zsh|fish|...>          # shell completion script (a flag)
```

`server` exposes jobs at `POST /jobs` / `GET /jobs/{id}` (backfill, verify,
reconcile, backtest, sweep) — API-only, driven from `quant tasks`. It also
serves its API reference at `/docs` and the OpenAPI spec at `/openapi.yaml` (or
run `quant docs` standalone). Signal sources are declared as conf.d-style TOML
files: `--signal-source` for an HTTP poller, `--ws-signal-source` for a
websocket, and `--webhook-signal` for one pushed to `POST /signals/:name`.

A same-host client (`tui`, `status`, `plugin config`, …) **auto-discovers** a
running `server`: the server publishes its URL + a named-admin token to a
per-user session file, so no `--url`/`QUANT_TOKEN` is needed locally. An
explicit flag or env var always overrides.

[`tui`](tui.md) watches a running `server` as a client of the same REST API: a
**full-screen** alternate-screen application with a persistent header, bot
table, and footer that restores the terminal on every exit. It pauses and
resumes the selected bot; flatten and kill are not bound there.

Every command carries copy-pasteable examples in its `--help`, `--tf`/`--venue`
list their valid values, and a bare `quant` (or bare `quant data`) prints
help rather than an error. `quant --completions <shell>` emits a completion
script generated from the parser itself, so it cannot drift from the real flags
(it is a top-level flag, not a subcommand).

The only global flag is `--data-dir` (env `QUANT_DATA_DIR`). Also read:
`QUANT_LOG`, `QUANT_TOKEN`. `--from`/`--to` accept absolute dates and relative
offsets like `2y` or `30d` — but **not** `last-monday`, which appears later in
this document. `data run --venue` selects the data source: `coinbase`
(default), `kraken` (batch candles only, added in M7), or `binance` (batch
klines plus a live feed — the first pure `DataSource`, keyless off the
`data-api.binance.vision` host). `paper --venue` instead picks the *live* feed
and accepts `coinbase` or `binance`; Kraken has no websocket adapter yet, so it
is fetch-only. `data_source::stream_trades` is the one place a venue maps to its
websocket.

Two divergences from what follows: fetching requires the `run` subcommand
(`quant data run BTC-USD`, not `quant data BTC-USD`), and `paper` takes
an instrument with `--bot`, not a bare script path. `gaps` is reserved but
unimplemented.

**Everything below this section is unimplemented** unless it appears above:
the promotion ladder (`validate`, `foretest`, `live`), every management noun
(`bot`, `run`, `ctl`, `plugin`, `secret`, `config`, `venue`, `position`,
`order`, `job`, `events`, `risk`, `reconcile`, `account`), the emergency verbs
(`flatten`, `kill`, `panic`), bare `quant` as a dashboard, and every global flag
other than `--data-dir`. It is retained as the design target, not as
documentation of behaviour. (`top`, `tui`, and `compare` graduated out of this
list — they ship today.)

---

CLI nouns mirror API routes, so the two surfaces teach each other:
`/bots` ↔ `quant bot`, `/secrets` ↔ `quant secret`, `/commands` ↔ `quant ctl`.

## Structure

```
quant <noun> <verb> [args]        # management: nests by noun
quant <ladder-verb> <script>      # promotion ladder: flat
quant <emergency>                 # panic buttons: flat, shortest possible
```

Three shapes, each earning its form. `quant <noun>` with no verb lists that
noun's verbs.

The split between the first two: **flat verbs are operations that run and
produce a result** — `backfill`, `validate`, `backtest`, `foretest`, `paper`,
`live`. **Nouns are things you inspect and manage** — `bot`, `run`, `plugin`,
`secret`.

### `backfill` is both, and that is unambiguous

`quant backfill BTC-USD` runs the operation; `quant backfill status` inspects
it. The parse rule: **`status`, `verify`, `gaps`, and `bars` are reserved
words**, everything else in that position is an instrument. Instruments always
contain a `-` (`BTC-USD`), so the two cannot collide, and an unrecognized
bare word errors with a suggestion rather than silently backfilling nothing.

Same shape as `git stash` / `git stash list`.

## Contents

- [The Ladder](ladder.md) — the five-rung promotion ladder and the two ways to run it.
- [Commands](commands.md) — the full command surface, and why the server is optional.
- [tui](tui.md) — the full-screen alternate-screen terminal application.
- [User Experience](ux.md) — first run, orientation, errors, confirmations, progress, results, ergonomics, and global flags.
- [Exit Codes](exit-codes.md) — how exit codes map to status namespaces.
