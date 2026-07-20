# CLI — User Experience

> Part of the [CLI](index.md) section. See the [docs index](../../index.md).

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
[config.md](../../operate/config.md). `quant config path` prints every resolved location.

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
**`quant tui` is the same view, live**, the way `top(1)` is to `ps(1)`. That is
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

**`quant tui` is the live dashboard**, and `--watch` re-renders any other read
command:

```bash
quant tui                    # live dashboard, like top(1)
quant bot list --watch
quant run show last --watch  # a running backtest's progress
```

`quant` and `quant tui` pair the way `ps` and `top` do — a snapshot you can
pipe, and a live view you sit in front of. `quant tui` is the one to leave open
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
| `--watch` | Re-render a read command on change (see `quant tui`) |
| `--dry-run` | Preview any mutation |
| `--yes` | Skip confirmation (never for `quant live`) |
| `--profile` | Target a server: `local`, `vps`; or `QUANT_PROFILE` |
| `--reason` | Recorded in the audit log with the command |
| `--quiet` / `-q` | Errors only |
| `--no-color` | Also honors `NO_COLOR` and non-TTY automatically |

**Pipe-safe by default.** Detecting a non-TTY drops color, progress bars, and
box drawing, so `quant bot list | grep` behaves. `-o json` is stable and
versioned; the table format is not, and is explicitly not an API.
