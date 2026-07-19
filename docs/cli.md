# CLI

> **Status: mostly design.** Five commands are implemented; the rest of this
> document is the target surface. See [index.md](index.md).

## What is implemented

This is the entire real surface today, verified against `quant --help`:

```bash
quant backfill run <SYMBOL> [--tf --from --to --venue]  # fetch candles
quant backfill status                            # what is stored, and where
quant backfill verify                            # gaps, duplicates, bad OHLC
quant backfill bars --sql "<DataFusion SQL>"     # query stored bars

quant backtest <SYMBOL> [--tf --from --to --bot --fast --slow
                         --cash --fee-bps --slippage-bps]

quant paper <SYMBOL> --bot <script> [--tf --bars --record <file>]

quant verify-parity --ticks <file> --bot <script> [--symbol --tf]

quant serve [--bind --bot name=script.rhai:sleeve --equity
             --signal-source <file.toml>]   # repeatable, one file per source

quant completions <bash|zsh|fish|...>            # shell completion script
```

`serve` exposes jobs at `POST /jobs` / `GET /jobs/{id}` (backfill, verify,
backtest, sweep) — API-only, there is no `quant jobs` verb. Signal sources are
declared as conf.d-style TOML files: `--signal-source` for an HTTP poller,
`--ws-signal-source` for a websocket, and `--webhook-signal` for one pushed to
`POST /signals/:name` (M7).

Every command carries copy-pasteable examples in its `--help`, `--tf`/`--venue`
list their valid values, and a bare `quant` (or bare `quant backfill`) prints
help rather than an error. `quant completions <shell>` emits a completion script
generated from the parser itself, so it cannot drift from the real flags.

The only global flag is `--data-dir` (env `QUANT_DATA_DIR`). Also read:
`QUANT_LOG`, `QUANT_TOKEN`. `--from`/`--to` accept absolute dates and relative
offsets like `2y` or `30d` — but **not** `last-monday`, which appears later in
this document. `backfill run --venue` selects the data source (`coinbase`
default, or `kraken`, added in M7).

Two divergences from what follows: fetching requires the `run` subcommand
(`quant backfill run BTC-USD`, not `quant backfill BTC-USD`), and `paper` takes
an instrument with `--bot`, not a bare script path. `gaps` is reserved but
unimplemented.

**Everything below this section is unimplemented** unless it appears above:
the promotion ladder (`validate`, `foretest`, `live`), every management noun
(`bot`, `run`, `ctl`, `plugin`, `secret`, `config`, `venue`, `position`,
`order`, `job`, `events`, `risk`, `reconcile`, `account`), the emergency verbs
(`flatten`, `kill`, `panic`), `top`, `compare`, bare `quant` as a dashboard,
and every global flag other than `--data-dir`. It is retained as the design
target, not as documentation of behaviour.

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

### Two ways to run the ladder, and the difference matters

```bash
quant backtest strategies/btc_sma.rhai    # a FILE — defaults, full capital, no sleeve
quant bot backtest btc_sma                # a REGISTERED BOT — its instrument,
                                          # sleeve, allocation and params
```

The script-path form is for iterating on a file that is not registered yet —
fast, no config, no allocation. The bot-scoped form runs what would actually
happen in production, because it applies the bot's configured sleeve.

**This distinction is the point.** A strategy that looks good at full capital
can behave differently at a 40% sleeve once the sizer's deadband and
min-notional gate apply. `quant bot backtest` is therefore the form that
matters before promotion; `quant backtest <file>` is the development loop.

Both reach the same `run()` function — a test proves it, so the two forms
cannot fork the pipeline.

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
([architecture.md](architecture.md)) — reusing it as the discovery mechanism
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

## First run just works

No config is an expected state, not an error. Any command creates what is
missing, says so, and continues:

```
$ quant

  No config found. Created:
    ~/.config/quant/config.toml     defaults, commented
    ~/.config/quant/conf.d/         plugin drop-ins
    ~/.local/share/quant/           data
    ~/.local/state/quant/           state

  No venue configured yet. Next:
    quant secret set coinbase.paper.key
    quant plugin test coinbase
```

Paths follow platform conventions and differ for user vs system installs — see
[config.md](config.md). `quant config path` prints every resolved location.

## `quant` alone orients you

The most-typed command should answer "what is happening right now" without
arguments.

```
$ quant

  quant · vps:coinbase · LIVE            equity $10,432  today +2.4% ▲

  BOT          STATE      SLEEVE   POSITION      P&L      LAST
  btc_sma      RUNNING    40% ·61%  0.40 BTC    +$212    2m ago
  eth_mr       PAUSED     30% · 0%       —       -$18    1h ago
  experiment   FAILED     10% · 0%       —         $0    SCRIPT.TIMEOUT ×3

  RISK    BTC 24%/30% ████████████░░░  ·  daily -0.8%/5%  ·  kill switch OFF
  SYNC    in sync, 3s ago
  ⚠  experiment failed 14m ago — quant bot logs experiment

  quant bot show <name> · quant ctl pause --bots <name> · quant flatten --all
```

Three things are always visible because they are what you actually need:
**risk headroom**, **reconciliation age**, and **anything wrong**. A dashboard
that hides a failed bot behind a subcommand is a dashboard you will not check.

`quant` prints once and exits — pipeable, scriptable, `-o json`-able.
**`quant top` is the same view, live**, the way `top(1)` is to `ps(1)`. That is
the one to leave open on a second monitor while bots are running.

## Errors say what broke *and* what to do

Every failure carries its domain code, the numbers behind it, and the next
action. The status-code catalogue exists to make this mechanical.

```
$ quant ctl set --bots btc_sma --param target=1.0

✗ RISK.GLOBAL_CONCENTRATION
  Order would put BTC-USD at 34% of equity. Global limit is 30%.

     current   28%  ██████████████░░░░░░
     would be  34%  █████████████████▲░░   limit 30%

  Fix one of:
    quant ctl set --bots btc_sma --param target=0.85   # fits under the cap
    quant bot show btc_sma --why                       # what drove this
    quant risk limits --edit                           # raise the cap

  exit 20
```

Compare with `Error: risk check failed`. Same information available, one of them
usable at 2am.

**Did-you-mean** on typos, for bot names, instruments, and verbs:

```
$ quant bot logs btc_sms
✗ No bot named 'btc_sms'.  Did you mean:  btc_sma
```

## Confirmations show consequences, not questions

"Are you sure?" trains you to type `y`. Showing the money does not.

```
$ quant bot rm btc_sma

  btc_sma is RUNNING and holds 0.40 BTC ($24,480)
  Removing will FLATTEN at market before deleting.

     est. fees        $147
     est. spread       $12
     realized P&L     +$212  →  +$53 after costs

  Type the bot name to confirm: _
```

Typing the name rather than `y` is reserved for operations that close a real
position. Everything else takes `[y/N]` and `--yes`.

**Exception: exposure-reducing commands never prompt.** `quant flatten`,
`quant kill`, and `quant panic` execute immediately — hesitation is the larger
risk, and they can only reduce exposure.

**Inverse exception:** `quant live` always confirms, and `--yes` does *not*
suppress it. Unattended live trading is `quant server start` with pre-cleared
gates — a deliberate audited path, not a suppressed prompt.

## Long operations: progress, ETA, resumability

```
$ quant backfill BTC-USD --from 2020-01-01

  BTC-USD 1h  ████████████████░░░░░░░  62%   2022-08-14
  18,432 bars · 1.4 MB · 340 bars/s · ETA 41s

  ^C is safe — re-run resumes from the gap
```

```
$ quant research sweep strategies/btc_sma.rhai --param fast=5..30

  500 combos  ███████░░░░░░░░░░░░░  142/500   8 cores   ETA 2m10s
  best so far  fast=12 slow=26   Sharpe 1.61

  ⚠  sweep results are hypotheses — promote via `quant foretest`
```

That warning is not decoration. A 500-combo sweep produces a great-looking best
result from noise alone, and the CLI should say so at the moment you are most
likely to believe it.

## Results tell you what to do next

```
$ quant backtest strategies/btc_sma.rhai --from 2023-01-01 --to 2024-01-01

  ✓ run 2026-07-19T14:22-a3f9        BTC-USD 1h   8,760 bars   0.8s

     return      +18.4%        Sharpe        1.42
     max DD      -12.3%        Sortino       1.88
     trades         247        win rate      54%
     costs      $1,204         18% of gross P&L

  ⚠  costs are 18% of gross P&L — edge is thin relative to fees
  ⚠  n_trials=1 · deflated Sharpe not meaningful until swept

  Next:  quant run report 2026-07-19T14:22-a3f9
         quant foretest strategies/btc_sma.rhai --from 2024-01-01
```

**Automatic warnings on suspicious results** are the highest-value UX feature
here. The tool knows when costs dominate, when a result rests on too few
trades, when a backtest ran over data gaps, and when deflated Sharpe collapses
against the trial count. Surfacing that unprompted is the difference between a
tool that reports numbers and one that keeps you honest.

Thresholds that trigger a warning:

| Condition | Warning |
|---|---|
| costs > 15% of gross P&L | edge thin relative to fees |
| trades < 30 | not statistically meaningful |
| any data gap in range | results include fictional bars |
| deflated Sharpe < 0.5 × raw | likely selection noise |
| max position > 20% of bar volume | fill model optimistic for this size |
| warm-up unconverged at `--from` | early trades unreliable |

## Ergonomics

**Fuzzy time and run references** — nobody wants to type ISO timestamps:

```bash
quant backtest s.rhai --from 2y            # two years ago
quant backtest s.rhai --from last-monday
quant run report last                       # most recent run
quant run compare last last~1               # last vs previous
quant bot logs btc_sma --since 1h
```

**`quant top` is the live dashboard**, and `--watch` re-renders any other read
command:

```bash
quant top                    # live dashboard, like top(1)
quant bot list --watch
quant run show last --watch  # a running backtest's progress
```

`quant` and `quant top` pair the way `ps` and `top` do — a snapshot you can
pipe, and a live view you sit in front of. `quant top` is the one to leave open
on a second monitor while bots are running.

**`--why` explains a decision:**

```
$ quant bot show btc_sma --why

  Last decision  2026-07-19 14:00:00 UTC  (bar close)
    fast(12)  61,204.11   >  slow(26)  61,198.02     → bullish
    rsi(14)        64.2   <  70                      → not overbought
    signal regime = risk_on                          → permitted
    → target(1.0) = 0.40 equity = 0.40 BTC
    → sizer: delta +0.00 BTC (already at target, inside 50bps deadband)
    → no order
```

This is the feature you will use most while developing strategies, and it is
nearly free — the event log already contains every input.

## Global flags

| Flag | Purpose |
|---|---|
| `-o, --output` | `table` (default), `json`, `yaml`, `csv` |
| `--watch` | Re-render a read command on change (see `quant top`) |
| `--dry-run` | Preview any mutation |
| `--yes` | Skip confirmation (never for `quant live`) |
| `--profile` | Target a server: `local`, `vps`; or `QUANT_PROFILE` |
| `--reason` | Recorded in the audit log with the command |
| `--quiet` / `-q` | Errors only |
| `--no-color` | Also honors `NO_COLOR` and non-TTY automatically |

**Pipe-safe by default.** Detecting a non-TTY drops color, progress bars, and
box drawing, so `quant bot list | grep` behaves. `-o json` is stable and
versioned; the table format is not, and is explicitly not an API.

## Exit codes map to status namespaces

The payoff for the status-code catalogue: scripts branch on *why*.

| Exit | Meaning |
|---|---|
| `0` | Success |
| `1` | Unexpected error |
| `2` | Usage error |
| `10` | `VALIDATION.*` — rejected at submission |
| `20` | `RISK.*` — refused by the gate |
| `30` | `VENUE.*` — external (check `retryable`) |
| `40` | `LIVE.*` — a live-trading gate blocked it |
| `41` | Auth failure — *not yet mapped* |
| `50` | `COMMAND.NO_MATCH` — selector matched nothing — *not yet mapped* |

`0`, `10`, `20`, `30`, `40` are implemented in `src/core/error.rs`; everything
else currently exits `1`, except usage errors, where `2` comes from clap.

```bash
quant ctl flatten --all || case $? in
  30) sleep 5; exec "$0" ;;              # venue down — retry
  20) notify "risk refused the flatten" ;;
  *)  notify "FLATTEN FAILED"; exit 1 ;;
esac
```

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

# live dashboard
quant top                             # like top(1); `quant` alone is the snapshot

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

## The ladder

Five rungs, each a stricter test than the last. Everything left of the wall runs
on simulated fills; only `live` moves money — and it swaps just the clock and
the broker to get there.

```mermaid
flowchart LR
    subgraph sim["no money at risk — simulated fills"]
        direction LR
        V["validate<br/><i>would it be accepted?</i>"] --> B["backtest<br/><i>in-sample</i>"]
        B --> F["foretest<br/><i>held-out</i>"] --> P["paper<br/><i>live feed</i>"]
    end
    P ==>|"the wall"| L["live<br/><b>real money</b>"]
```

Only `backtest` and `paper` run today; the rest is designed — see
[What is implemented](#what-is-implemented).

| Verb | Clock | Broker | Data | Money |
|---|---|---|---|---|
| `validate` | — | — | checks only, no run | no |
| `backtest` | `TestClock` | `SimulatedBroker` | historical, **in-sample** | no |
| `foretest` | `TestClock` | `SimulatedBroker` | historical, **held-out** | no |
| `paper` | `LiveClock` | `PaperBroker` | live feed | no |
| `live` | `LiveClock` | `CoinbaseBroker` | live feed | **yes** |

`validate` runs exactly the checks `POST /bots` performs — compiles, checks
config against the schema, verifies instrument and timeframe against venue
capabilities, confirms *converged* warm-up history, resolves signals, rejects
publish/subscribe cycles. It answers "would this be accepted?" without running.

`foretest` is `backtest` over a **hold-out range the sweep is not permitted to
read**. The run registry carries `n_trials` forward so deflated Sharpe is
computed against the cumulative trial count across everything that has touched
that range.

`paper` and `live` take no range — they run forward from now.

### Script-path form vs bot-scoped form

Every ladder verb has a bot-scoped twin. They differ only in where config comes
from:

```bash
quant backtest strategies/btc_sma.rhai    # a FILE — defaults, full capital
quant bot backtest btc_sma                # a REGISTERED BOT — its instrument,
                                          # sleeve, allocation, params
```

**Run the bot-scoped form before promotion.** A strategy that looks good at full
capital can behave differently at a 40% sleeve, because sleeve size changes what
the sizer's deadband and min-notional gate actually do — a $4 rebalance inside a
$800 sleeve is dropped, where the same signal at full capital trades. The
script-path form is the development loop; the bot-scoped form is what production
will do.

Both reach the same `run()` below, and a test proves it, so the two forms cannot
fork the pipeline.

> **Not implemented.** The real entry point is
> `backtest::run(&[Bar], &mut dyn Strategy, &BacktestConfig) -> Result<BacktestResult>`
> — no clock or broker injection, no `RunId`. `quant paper` runs its own inline
> loop and does *not* call it, so the "all verbs reach one function" invariant
> is currently unenforced. Collapsing these two paths is the work that makes the
> signature below real.

```rust
/// TEACHES (Rust): every ladder verb builds the same call. The trait objects
/// are the ONLY difference between backtesting and trading real money — the
/// design's central claim made literal rather than asserted. A test proves all
/// five verbs reach this function, so a future verb cannot fork the pipeline.
fn run(
    script: &Path,
    range:  Option<TimeRange>,
    clock:  Box<dyn Clock>,
    broker: Box<dyn Broker>,
    source: EventSource,
) -> Result<RunId>
```

`live` additionally requires every gate in [security.md](security.md) — kill
switch off, `live.enabled`, dry-run disarmed, credentials present and tested,
instance lock acquired — and refuses a config that has not cleared its
promotion gates (`LIVE.GATES_NOT_CLEARED`).
