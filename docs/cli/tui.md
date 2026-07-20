# CLI — `quant tui`

> Part of the [CLI](index.md) section. See the [docs index](../index.md).

A **full-screen** terminal application for a running `quant serve`, where
[`top`](top.md) is the compact status board that repaints in place. `tui` takes
over the whole screen on the alternate buffer — a persistent header, a scrolling
bot table, and a fixed footer — and reads the same control-plane REST API the
dashboard uses (`GET /bots` and `GET /account`) on an interval.

Where `top` repaints a single block on the current line and owns the destructive
actions, `tui` is a longer-lived cockpit: it selects a bot and **pauses or
resumes** it. Flatten and the kill switch deliberately stay behind [`top`](top.md)'s
`y`/`n` confirmation — `tui` never fires a live order path.

```
 quant tui — http://127.0.0.1:8088                          2026-07-20 02:50 UTC
 equity 100000   allocated 50000   exposure 0   kill switch off

 BOT           STATE     INSTRUMENT        POSITION   SLEEVE   TARGET
▸sma-btc       RUNNING   BTC-USD                0.5     0.50    0.620
 mr-eth        PAUSED    ETH-USD                  0     0.30       —
 brk-sol       RUNNING   SOL-USD               -2.0     0.20    0.310

 ↑/↓ j/k select · p pause · u resume · r refresh · q quit
```

The header and footer stay pinned; only the bot table repaints. The selected
row is marked `▸`.

## Connecting

Like `top`, `tui` is a client of a running server, so it needs the address and
the bearer token.

| Source | Default | Notes |
|---|---|---|
| `--url <URL>` | `http://127.0.0.1:8088` | matches `quant serve --bind`'s default |
| `QUANT_TOKEN` | *(unset)* | the server's bearer token; the bot and account views are authenticated |

```bash
QUANT_TOKEN=secret quant tui --url http://127.0.0.1:8088
```

## Flags

| Flag | Default | Purpose |
|---|---|---|
| `--url <URL>` | `http://127.0.0.1:8088` | server to monitor |
| `--interval <SECS>` | `2` | seconds between refreshes |

## Keys

| Key | Action |
|---|---|
| `↑` / `↓` or `j` / `k` | select a bot |
| `p` | pause the selected bot |
| `u` | resume the selected bot |
| `r` | refresh now |
| `q` | quit |

Pause and resume apply immediately, issuing the same `POST /commands` the
dashboard and `top` use. There is no confirmation because neither action places
an order — the two that do (flatten, kill) are reachable only from
[`top`](top.md).

## The terminal is always restored

`tui` enters the alternate screen and raw mode on start and must leave the
terminal exactly as it found it — cursor visible, cooked mode, main buffer — on
**every** exit path, including a panic. That teardown runs from an RAII guard
whose `Drop` restores the terminal, so an early return, a `q`, or an unexpected
error can never strand you in a broken shell.
