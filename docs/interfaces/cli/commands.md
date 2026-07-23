# CLI — Commands

> Part of the [CLI](index.md) section. See the [docs index](../../index.md).

> **This page describes the *target* command surface — much of it is not yet
> built.** For the commands `quant --help` actually offers today, see
> **[index.md](index.md)** (the real surface). The namespaced verbs below —
> `quant run`, `quant job`, `quant config`, `quant plugin`, `quant secret`,
> `quant server`, `quant events`, `quant reconcile`, `quant research`, `quant
> cmd` — are design, not current behaviour; today those live over the HTTP API
> or not at all.

## The server is optional

**No command requires a running server.** The server is a deployment mode for
24/7 trading, not a dependency — `quant` is a complete tool on its own.

```mermaid
flowchart TB
    C["quant &lt;command&gt;"] --> Q{"engine holding<br/>the state.db lock?"}
    Q -->|no| E["EMBEDDED<br/>run in-process"]
    Q -->|yes| R["CLIENT<br/>HTTP to that engine"]
```

The instance lock already exists to stop two engines racing one account
([architecture.md](../../concepts/architecture/index.md)) — reusing it as the discovery mechanism
means there is no separate daemon-detection to get wrong, and no way to end up
with a CLI and a server both writing state.

| Command class | No server running | Server running |
|---|---|---|
| `backtest` `foretest` `validate` `research` `backfill` | **Embedded** — always, never contacts anything | Still embedded (run-scoped DB, no lock contention) |
| `bot list` `account` `position` `order` `run` `events` | Reads `state.db` **read-only** | Queries the server |
| `bot backtest` `bot foretest` | Embedded, reads the bot's config from `state.db` | Embedded (does not disturb the running bot) |
| `ctl *` `flatten` `kill` | `✗ No engine running` — nothing to control | Sends the command |
| `paper` `live` | **Embedded, foreground** — acquires the lock | `✗ LIVE.INSTANCE_LOCKED` — submit as a bot instead |

Research and backtesting never touch a server or a lock: they use run-scoped
databases, so a hundred parallel sweeps cannot contend with a live engine.

Read commands work against a stopped system because SQLite readers do not need
the write lock — so you can inspect yesterday's positions and P&L with nothing
running.

`quant live` in the foreground is legitimate and works. It warns once, because
the process must outlive your terminal:

```
$ quant live strategies/btc_sma.rhai

  ⚠  Running in the foreground. Closing this terminal stops the engine
     while positions are open. For unattended operation use:
       quant server start          (systemd unit: quant config systemd)

  Confirm live trading with real funds — type 'live' to continue: _
```

`--profile vps` targets a remote engine explicitly, skipping discovery.

## Full surface

**Every API route has a CLI equivalent.** This is a tested invariant, not a
goal: a capability reachable only over HTTP cannot be used over SSH during an
incident, and one reachable only from the CLI cannot be used by the dashboard.

```bash
# ad-hoc: a script file, run with defaults (no sleeve, full capital)
quant validate strategies/btc_sma.rhai
quant backtest strategies/btc_sma.rhai --from 2023-01-01 --to 2024-01-01
quant foretest strategies/btc_sma.rhai --from 2024-01-01 --to 2025-01-01
quant paper    strategies/btc_sma.rhai
quant live     strategies/btc_sma.rhai

# emergency — flat, never prompt
quant flatten --all
quant kill
quant panic                          # kill + flatten

# data / backfills
quant backfill BTC-USD --tf 1h --from 2020-01-01   # the operation
quant data fill --bot strategies/btc_sma.rhai --from 2024-01-01  # what a bot needs (symbol+tf from its config)
quant backfill status                              # what exists, with gaps
quant backfill verify                              # duplicates, gaps, bad OHLC
quant backfill gaps BTC-USD
quant backfill bars BTC-USD --tf 1h --from 1w      # GET /bars

# bots
quant bot list | show <n> | logs <n> -f | add <script> | rm <n>

# registered bot: runs with ITS configured instrument, sleeve and params
quant bot validate <bot>
quant bot backtest <bot> --from 2023-01-01 --to 2024-01-01
quant bot foretest <bot> --from 2024-01-01 --to 2025-01-01
quant bot paper    <bot> --from 2024-01-01 --to 2025-01-01
quant bot live     <bot> --from 2024-01-01 --to 2025-01-01

# live view
quant tui                             # full-screen alternate-screen cockpit

# control  (all mutations -> POST /commands)
quant ctl pause | resume | flatten | set | kill --engage|--release

# account & portfolio
quant account                         # GET /account   balances, equity, buying power
quant account history --since 30d     # GET /account/history
quant position list                   # GET /positions  aggregate + per-bot
quant position show BTC-USD
quant pnl --by bot|instrument --since 7d
quant perf --since 30d                # Sharpe, maxDD, win rate, exposure

# orders, fills, trades
quant order list --status working --bot btc_sma
quant order show <order-id>           # + full event history
quant order cancel <order-id>         # -> POST /commands
quant fill list --instrument BTC-USD --since 1d
quant trade list --bot btc_sma        # round-trip entry→exit with P&L

# venue & instruments
quant venue list | show coinbase      # capabilities, connection health
quant instrument list --venue coinbase
quant instrument show BTC-USD         # tick size, min notional, precision

# reconciliation
quant reconcile                       # GET /reconcile  internal vs venue, with diff
quant reconcile accept --reason "..." # documented exit from RECONCILE_MISMATCH
quant reconcile baseline set BTC 1.2  # managed_baseline for un-managed holdings

# risk
quant risk show                       # limits + current headroom
quant risk limits --edit

# jobs
quant job list | show <id> | cancel <id>

# events
quant events -f                       # tail the live event stream (SSE)
quant events --since 1h --kind Order* --bot btc_sma

# runs and research
quant run list | show | report | compare
quant run verify-parity <live-run>   # replay ticks, byte-diff target sequence
quant research sweep | walkforward

# config
quant config path                     # resolved locations, and why
quant config show [section]           # effective config + provenance of each value
quant config init | edit | validate | diff

# plugins, secrets, server
quant plugin list | show | set | test | enable | disable
quant secret list | set | rm | test
quant server start | status | stop

quant completion bash|zsh|fish
```

Selector flags map 1:1 onto API selectors — `--bots a,b`, `--all`, `--tag`,
`--venue`, `--status`, `--plugins`, `--jobs`, `--order-ids` — so anything doable
over HTTP is doable from a shell without a translation table.

### `quant tui` ships today

Most of the surface above is the target. **`quant tui` is implemented** — a
full-screen alternate-screen application that reads the same `/bots` and
`/account` API the dashboard uses and pauses/resumes the selected bot; see
[tui.md](tui.md).

### Two worth calling out

**`quant reconcile accept`** is the documented way out of
`VENUE.RECONCILE_MISMATCH`. Without it the system halts new orders and there is
no exit — the operator accepting the venue's number is itself an auditable
command, appended to the log as an event, which is what keeps state a genuine
projection of the log.

**`quant events -f`** is the debugging tool you will reach for most. Every
decision input, order transition, command, and rejection flows through it, and
it is the same stream the dashboard consumes:

```
$ quant events -f --bot btc_sma

14:00:00.001  Bar          BTC-USD 1h  c=61,204.11
14:00:00.004  TargetSet    btc_sma  1.0  (fast>slow, rsi 64.2)
14:00:00.005  OrderSized   +0.0031 BTC  ($190)  [deadband passed]
14:00:00.006  RiskAllow    btc_sma  BTC 24.1%/30%
14:00:00.007  OrderSubmit  cli_01J8X  buy 0.0031 @ market
14:00:00.412  OrderFill    cli_01J8X  0.0031 @ 61,208.44  fee $1.14
```
