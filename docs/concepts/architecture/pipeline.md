# Architecture — The Pipeline

> Part of the [architecture](index.md) section. See the [docs index](../../index.md).

## The pipeline: target → order

```mermaid
flowchart LR
    A["<b>bot</b><br/>ctx.target(0.5)<br/><i>intent only</i>"]
    B["<b>allocator</b><br/>× sleeve<br/><i>0.5 × 0.4 equity</i>"]
    C["<b>risk</b><br/>per-bot + global<br/><i>may reject</i>"]
    D["<b>router</b><br/>venue by config<br/><i>bot never names it</i>"]
    E["<b>broker</b><br/>Simulated · Coinbase"]
    A --> B --> C --> D --> E
```

A bot expresses a *target position* and cannot place an order. Sizing, sleeve
scaling, and risk are downstream and unbypassable. This is the single most
important structural property: in v1, `Engine::evaluate` only ever saw LLM
proposals while every strategy order went straight to a broker with sizing
inlined at four separate call sites.

The same path over time, for one bar — note where an intent can quietly become
*nothing* (deadband) or a hard *stop* (risk reject):

```mermaid
sequenceDiagram
    participant Bar
    participant Bot as Bot (Rhai)
    participant Alloc as Allocator
    participant Sizer
    participant Risk as Risk gate
    participant Router as BrokerRouter
    participant Broker

    Bar->>Bot: on_bar(ctx) — indicators + close
    Bot-->>Alloc: target 0.5 (intent, not an order)
    Alloc->>Sizer: 0.5 × sleeve → target notional
    Note over Sizer: net → delta → buying power →<br/>round → deadband → min-notional
    alt delta within deadband
        Sizer-->>Bar: no order — nothing to do
    else order produced
        Sizer->>Risk: Order{venue, symbol, side, qty}
        alt any check rejects
            Risk-->>Bar: Reject (RISK.*) — logged, no order
        else Allow / Reduce
            Risk->>Router: submit(order, reference, ts)
            Router->>Broker: dispatch by order.venue
            Broker-->>Bar: Fill (price, fee)
        end
    end
```

The bot appears once, at the top, and never again — it has no handle on any
participant below it. That is the structural claim made literal: there is no
arrow a script can draw to the broker.

### Target → order: the sizer

The stage between the allocator and the gate, and the one an earlier draft
omitted entirely. Six defects traced back to its absence, because this is where
every conversion from *intent* to *executable order* belongs:

```mermaid
flowchart TB
    T["targets<br/><i>fraction of sleeve, per bot</i>"]
    N["net across bots<br/>+ spot clamp"]
    D["delta vs current venue position"]
    BP["clip to buying power<br/><i>free quote − holds − fee headroom</i>"]
    RD["round to tick / precision<br/><i>toward reducing exposure</i>"]
    MN["min-notional + deadband gate"]
    O["orders"]
    T --> N --> D --> BP --> RD --> MN --> O
```

| Stage | Rule |
|---|---|
| **Net** | One venue order per instrument per tick; offsetting intents cross internally |
| **Spot clamp** | Aggregate target below zero on spot clamps to zero, `RISK.NET_SHORT_CLAMPED` |
| **Delta** | Order size is `target − current`, never `target` |
| **Buying power** | Clip to free quote minus holds minus fee headroom; `RISK.BUYING_POWER_CLIPPED` rather than a venue reject |
| **Rounding** | To tick size and base precision, always *toward* reducing exposure |
| **Deadband** | Emit only if `|delta| > max(band_bps × sleeve, min_notional)`. Without it, equity drift alone generates an order every bar — roughly 9.5%/yr in fees on a flat position |
| **Min notional** | Below the floor, accumulate the shortfall rather than rejecting forever; `RISK.BELOW_MIN_NOTIONAL` (Info) |

`band_bps` is recorded in `meta.json`; `quant compare` refuses runs that differ.

The sizer is **fixed core, not a plugin.** It is where sizing lives, and sizing
being unbypassable is the design's central claim.
