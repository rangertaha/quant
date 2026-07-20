# Bots — Netting

> Part of the [bots](index.md) section. See the [docs index](../../index.md).

## Netting: two bots, one instrument

`btc_sma` targets +0.5 of its sleeve; `experiment` targets −0.3 of its. Both
valid, both pass risk. What do we hold?

**Policy: net at the portfolio level, attribute proportionally, keep shadow
books.**

Sleeves: `btc_sma` 0.4, `experiment` 0.1 of equity.

```mermaid
flowchart TB
    A["btc_sma<br/>target +0.5 of sleeve<br/>= +0.20 equity"] --> N["net<br/>+0.17 equity"]
    B["experiment<br/>target −0.3 of sleeve<br/>= −0.03 equity"] --> N
    N --> R["sizer → risk gate"] --> V["ONE venue order"]
    V --> F["fill"]
    F -.->|"books advance ON FILL"| A
    F -.->|"books advance ON FILL"| B
```

- **One venue order.** Offsetting intents cross internally rather than paying
  the spread twice.
- **Shadow books.** Each bot's *notional* position is tracked separately from
  the venue position. Per-bot P&L is computed against its notional book, so
  attribution stays meaningful.
- **Books advance on fills, never on intent.** This is the rule that keeps the
  invariant true; see below.

### The invariant, stated correctly

```
sum(bot notional positions) == venue position        // always, after every fill
```

Two mechanisms would break this if left implicit, and both bit an earlier draft:

**The spot clamp.** If the aggregate target goes negative on spot, it clamps to
zero (`RISK.NET_SHORT_CLAMPED`) — you cannot sell what you do not hold. If books
advanced on *intent*, a bot targeting −0.20 would book a short that does not
exist: on a 10% price drop it would report thousands in profit against an
account that made nothing, and a promotion gate reading per-bot Sharpe would
size up a track record made entirely of clamp artifacts.

Because books advance only on fills, the unfilled portion simply never lands.
Each affected bot receives `TargetPartiallyUnfilled { shortfall }`, its P&L on
that portion is exactly zero, and the gap is surfaced on `GET /bots/:name`
rather than counted as skill.

**Internal crosses.** The crossed portion never reaches the venue, so it has no
venue fill price and pays no venue fee. Attributing it pro-rata against the real
fill would charge the offsetting bot the wrong half of the spread and invent
fees that were never paid. Instead:

| Portion | Price | Fee |
|---|---|---|
| Crossed internally | Decision-bar mid | Half the modeled spread each side, **no venue fee** |
| Residual to venue | Actual fill price | Full actual fee, to the bots on that side |

```
assert!(sum(attributed_fees) == venue_fee);      // exact, per fill
assert!(sum(bot_books)       == venue_position); // exact at 8dp
```

Both are hard invariants with tests. Residual rounding uses largest-remainder
with the remainder to the largest contributor, so the quantity invariant holds
exactly rather than approximately.

Consequence worth knowing: a bot's notional book can hold a position the
account does not visibly have, because another bot offsets it. That is correct,
and it is why per-bot P&L must never be derived from venue position — and why
`flatten` on a single bot is not automatically exposure-reducing.

