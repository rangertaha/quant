# Bots — Signals

> Part of the [bots](index.md) section. See the [docs index](../../index.md).

## Signals

Beyond market data, bots subscribe to named signal streams — funding rates,
sentiment, on-chain metrics, an inbound webhook, or signals published by other
bots.

**A signal a bot subscribes to must have recorded history, or that bot cannot
be backtested.** History accrues only forward, so start recording a signal
before you have a bot that needs it. Signal values persist to the same Parquet
catalog as bars.

### Point-in-time correctness

Every signal value carries two timestamps:

| Field | Meaning |
|---|---|
| `ts_event` | what the value refers to |
| `ts_available` | when it could actually have been known |

Backtests filter on `ts_available`. A figure for Monday published Wednesday
must not be visible on Monday. Getting this wrong yields excellent backtests
and no live performance, and it is nearly invisible once introduced.

```mermaid
flowchart LR
    subgraph mon["Monday's bar"]
        M["value refers to Monday<br/>ts_event = Mon"]
    end
    subgraph wed["Wednesday's bar"]
        W["published Wed<br/>ts_available = Wed"]
    end
    M -. "the figure exists but<br/>was NOT knowable yet" .-> W
    W ==> READ["a backtest on Wed<br/>reads it — filtered on ts_available"]
    M -.->|"reading it on Mon<br/>would be lookahead"| X(("✗"))
```

`SignalBook::visible_at` enforces this with a strict `<` on `ts_available`, so a
value is never visible on the bar that produced it — the same rule whether the
source is an external feed or another bot.

### Bot-to-bot

```rhai
fn on_bar(ctx) {
    ctx.publish("regime", if vol > threshold { "risk_off" } else { "risk_on" });
}
```

Two rules keep this deterministic:

- **Publish at end of bar, consume from the next** — a one-bar lag. Without it,
  whether bot B sees bot A's signal depends on execution order within the bar.
- **Cycles are rejected at submission.** Subscribe/publish declarations form a
  DAG, validated when a bot is submitted.

