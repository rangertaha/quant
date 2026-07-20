# Quickstart

> **Status: built.** Every command and every block of output below was captured
> from a real run on this repository. See [index.md](../../index.md).

From a clone to a backtest on real Coinbase data in five commands. No config
files, no services, no API keys — backtesting and backfill need none.

## Prerequisites

- Rust 1.85 or newer (`rustc --version`)
- Network access to Coinbase's public REST API for the backfill step

## 1. Build

```bash
git clone https://github.com/Rangertaha/quant
cd quant
cargo build --release
```

The examples below use `cargo run --` for clarity; a release binary lands at
`target/release/quant` once built.

## 2. Choose where data lives

Every command reads and writes one data directory. Point it somewhere explicit
so the demo stays self-contained:

```bash
export QUANT_DATA_DIR="$PWD/.quant-data"
```

Omit this and quant uses your platform's data directory — see
[config.md](../../operate/config.md).

## 3. Backfill real candles

Fetch the last 30 days of hourly BTC-USD candles into the local catalogue.
`--from` takes absolute dates (`2024-01-01`) or relative offsets (`30d`, `2y`):

```bash
quant backfill run BTC-USD --tf 1h --from 30d
```

```
  BTC-USD 1h  fetching 1 range(s), ~720 bars
    2026-06-19 .. 2026-07-19  720 bars

  ✓ 720 bars written · 720 stored total
```

Backfill is idempotent and incremental — run it again and it fetches only
what's missing.

## 4. Inspect and verify

```bash
quant backfill status
```

```
  /home/you/quant/.quant-data

  VENUE      SYMBOL     TF        BARS  RANGE                    GAPS
  coinbase   BTC-USD    1h         720  2026-06-19 .. 2026-07-19 —
```

```bash
quant backfill verify
```

```
  ✓ coinbase BTC-USD 1h  720 bars
```

`verify` is not decoration: it checks for gaps, duplicate timestamps, and
malformed OHLC (e.g. `high < close`). A backtest on unverified data is a
backtest on a guess.

## 5. Backtest

Run the built-in moving-average crossover. Fees (60bps) and slippage (5bps) are
charged on every fill, and orders reference the *next* bar's open, so there is
no lookahead:

```bash
quant backtest BTC-USD --tf 1h --fast 10 --slow 30
```

```
  BTC-USD 1h · sma_cross(10,30) · 720 bars · 2026-06-19 .. 2026-07-19 · 440.70µs

     return       -8.14%        Sharpe        -4.87
     max DD        8.14%        trades            6
     equity        9186         win rate         0%
     fees        345.38         in market        6%
                                costs           74% of gross

  ⚠  costs are 74% of gross P&L — the edge is thin relative to fees
  ⚠  only 6 trades — not statistically meaningful
```

Those warnings are the point. This strategy loses money on this window, and the
tool says so plainly rather than reporting a tidy equity curve. The previous
version of this project scored strategies against a sine wave; this one charges
real costs against real candles and flags when the result is noise.

## Run your own strategy

Strategies are sandboxed [Rhai](https://rhai.rs) scripts. The one in
`strategies/btc_sma.rhai`:

```rhai
fn config() {
    #{
        instrument: "BTC-USD",
        timeframe:  "1h",
        indicators: #{ fast: sma(20), slow: sma(50) },
    }
}

fn on_bar(ctx) {
    if ctx.fast > ctx.slow { 1.0 }   // fully allocated
    else                   { 0.0 }   // flat
}
```

`on_bar` returns a **target** — a fraction of the bot's capital, never an order.
A script cannot place an order, size a position, name a venue, or reach the
network, disk, or credentials. A bad script is a bad trade, never a blown
account. Run it with `--bot`:

```bash
quant backtest BTC-USD --tf 1h --bot strategies/btc_sma.rhai
```

See [bots.md](../bots/index.md) for the full scripting API.

## Query the catalogue with SQL

The catalogue is queryable with DataFusion SQL over a `bars` table. Indicators
are registered as window functions, so `sma(close, 20)` works in a query
exactly as it does in a live bot:

```bash
quant backfill bars BTC-USD --sql \
  "select ts_close, close, volume from bars order by ts_close desc limit 5"
```

```
+------------+----------+--------------+
| ts_close   | close    | volume       |
+------------+----------+--------------+
| 1784491200 | 64386.02 | 24.0758232   |
| 1784487600 | 64374.23 | 95.94862831  |
| 1784484000 | 64502.4  | 122.49983238 |
+------------+----------+--------------+
```

Columns: `venue, symbol, timeframe, ts_open, ts_close, open, high, low, close,
volume`. Omit `--sql` for a plain formatted listing with `--limit`.

## Where to go next

| You want to… | Read |
|---|---|
| Understand the design and the one risk gate | [architecture.md](../../concepts/architecture/index.md) |
| Write a strategy | [bots.md](../bots/index.md) |
| Paper-trade on the live feed | [cli.md](../../interfaces/cli/index.md) — `quant paper` |
| Know exactly what runs vs. what's designed | [roadmap.md](../../planning/roadmap.md) |
| See how backtest and live stay identical | `quant verify-parity` in [cli.md](../../interfaces/cli/index.md) |

## What you cannot do yet

**Trade real money.** The Coinbase live broker exists, signs requests, and
enforces four arming gates — but the final submit step is deliberately unbuilt,
and the broker is not reachable from the CLI. See
[security.md](../../operate/security.md#arming-gates). Paper trading (`quant paper`) runs on
the live feed with simulated fills and is the furthest the ladder goes today.
