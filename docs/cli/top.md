# CLI — `quant top`

> Part of the [CLI](index.md) section. See the [docs index](../index.md).

A live terminal monitor and control surface for a running `quant serve`, the
way `top(1)` is to `ps(1)`. It polls the control plane — the same REST API the
dashboard uses — and repaints a compact status board on an interval. On an
interactive terminal it also drives the plane: select a bot and pause, resume,
flatten, or engage the kill switch.

This is the implemented subset of the broader live-view vision in
[ux.md](ux.md) (a bare-`quant` snapshot and a universal `--watch` are still on
the roadmap). Its full-screen sibling is [`tui`](tui.md): where `top` repaints a
compact block **in place**, `tui` takes over the whole terminal on the alternate
screen. `top` keeps the destructive actions (flatten, kill); `tui` only pauses
and resumes.

```
 quant top  http://127.0.0.1:8088   2026-07-20 02:50:27 UTC
 equity 100000   allocated 50000   exposure 0   kill switch off
 3 bots (2 running)   1 jobs (1 active)

 BOT           STATE     INSTRUMENT        POSITION   SLEEVE   TARGET
▸sma-btc       RUNNING   BTC-USD                0.5     0.50    0.620
 mr-eth        PAUSED    ETH-USD                  0     0.30       —
 brk-sol       RUNNING   SOL-USD               -2.0     0.20    0.310

 JOB             KIND        STATE      PROGRESS            MESSAGE
 bt_9f2c         backtest    Running    [######······]  50% scanning bars

 ↑↓ select · p pause · u resume · f flatten · k kill · r refresh · q quit  (2s)
```

The selected bot is marked `▸`. Bot and job states are colour-coded; the kill
switch shows a red `KILL SWITCH ENGAGED` banner when set.

## Connecting

`top` is a client of a running server, so it needs the address and the bearer
token.

| Source | Default | Notes |
|---|---|---|
| `--url <URL>` | `http://127.0.0.1:8088` | matches `quant serve --bind`'s default |
| `QUANT_TOKEN` | *(unset)* | the server's bearer token; the bot and account views are authenticated |

```bash
QUANT_TOKEN=secret quant top --url http://127.0.0.1:8088
```

A wrong or missing token surfaces a `401` with the hint to set `QUANT_TOKEN`; an
unreachable server surfaces the connection error rather than a blank screen.

## Flags

| Flag | Default | Purpose |
|---|---|---|
| `--url <URL>` | `http://127.0.0.1:8088` | server to monitor |
| `--interval <SECS>` | `2` | seconds between refreshes (floored at 0.25) |
| `--once` | off | render a single frame and exit — for scripts and CI |

## Modes

`top` adapts to where its output goes:

- **Interactive terminal** — the keyboard-driven board above.
- **`--once`** — one frame, then exit. Read-only; colour is suppressed so a
  redirect or a pipe stays plain text. Exits non-zero if the server is
  unreachable, so it gates a health check in a script.
- **Piped, no `--once`** — a read-only auto-refresh loop (no keys); `Ctrl-C`
  ends it.

`--once` and piped runs **only ever GET** — mutations are reachable exclusively
through the interactive keymap.

```bash
quant top --once                       # one frame, for scripts/CI
quant top --once --url http://host:8088 # health-gate a remote server
quant top --interval 5                 # slower refresh
```

## Interactive keys

| Key | Action |
|---|---|
| `↑` / `↓` | select a bot |
| `p` | pause the selected bot |
| `u` | resume the selected bot |
| `f` | flatten the selected bot — **confirm `y`/`n`** |
| `k` | engage the kill switch (halts **all** bots) — **confirm `y`/`n`** |
| `r` | refresh now |
| `q` / `Esc` / `Ctrl-C` | quit |

Pause and resume apply immediately. The two destructive actions — flatten
(sends live market orders) and kill (halts trading) — stage a `y`/`n`
confirmation first, so a stray keypress never fires them. All actions issue the
same `POST /commands` the dashboard's order panel uses, with an idempotency key
so a timed-out flatten is safe to retry.

The terminal is restored (cursor and cooked mode) on any exit or panic.
