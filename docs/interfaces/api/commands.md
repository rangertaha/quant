# API — Commands

> Part of the [API](index.md) section. See the [docs index](../../index.md).

## Commands

```json
POST /commands
{
  "action": "flatten",
  "select": { "all": true },
  "reason": "manual — volatility spike",
  "idempotency_key": "01J8X...",
  "atomic": true,
  "dry_run": false
}
```

### Why commands rather than REST verbs

REST models CRUD on resources; a bot supervisor is a control plane. The
decisive case is bulk atomicity:

```
REST:      POST /bots/a/flatten
           POST /bots/b/flatten     <- market moves between these
           POST /bots/c/flatten     <- this one 500s

Command:   POST /commands {"action":"flatten","select":{"all":true}}
           one intent, one event-loop tick, applied atomically
```

"Flatten everything" is the operation reached for at the worst possible moment.
The envelope also maps 1:1 onto the internal `Command` event, so the HTTP layer
is a deserializer rather than a translation layer, and one intent produces one
audit record.

### Selectors

```json
{ "bots": ["btc_sma"] }         // explicit
{ "all": true }                  // everything
{ "tags": ["experimental"] }     // by label
{ "venue": "coinbase" }          // by venue
{ "status": "FAILED" }           // by state
{ "plugins": ["coinbase"] }      // plugin actions
{ "jobs": ["job_01J8X"] }        // job actions
{ "order_ids": ["ord_01J8X"] }   // order actions
```

### Responses are per-item

Partial success is real — one bot may be mid-flatten, another already stopped.

```json
{
  "command_id": "cmd_01J8X...",
  "applied_at": "2026-07-19T14:22:03.881Z",
  "results": [
    { "bot": "btc_sma", "ok": true,  "status": "PAUSED" },
    { "bot": "eth_mr",  "ok": false, "code": "COMMAND.INVALID_STATE",
      "message": "already STOPPED" }
  ]
}
```

`207 Multi-Status` on mixed outcomes. A blanket `200` hiding a failed flatten
is the kind of thing discovered later, holding a position believed closed.

### Required properties

| Property | Why |
|---|---|
| **Idempotency keys** | A timeout on `flatten` leaves you unsure whether it applied. Retry must be safe. Non-negotiable for anything that can trade. |
| **Single-tick decision atomicity** | All legs are decided in one tick. **Execution cannot be atomic** — the venue may fill BTC and reject SOL, and you cannot un-sell BTC. |
| **`dry_run`** | Which bots match, which positions would close, estimated notional. The difference between confidence and hesitation. |

### `flatten` is a durable goal, not a one-shot

Execution atomicity is impossible: three legs, two fill, one hits
`VENUE.RATE_LIMITED`. A one-shot request/response would lose the retryable leg,
and an operator told "all-or-nothing" reads *flatten sent* and walks away still
holding it.

So `flatten` stays open until every leg reaches a terminal state, with bounded
retries on retryable codes and a **persistent** `FLATTEN_INCOMPLETE` alarm — not
a one-shot response — while any leg is outstanding.

The CLI derives its idempotency key from `hash(action, selector, reason)` and
persists it, so `^C` on a hanging flatten followed by a re-run is a no-op rather
than a second market sell. `ClientOrderId`s derive from
`(command_id, bot, instrument)` for the same reason.

**On the kill switch:** there is no name-based exemption. Every order carries a
`reducing` flag computed *after netting* as
`|position_after| < |position_before|`, and checks declare whether they apply to
reducing orders. This matters because under netting `flatten` on one bot can be
exposure-*increasing* — flattening a short-notional bot buys. It also means
`set_target 0.0` on the operator bot passes, where a verb-based rule would have
blocked the natural command mid-incident.

## Manual trading: the operator is a bot

Placing an order by hand is a legitimate need — and the obvious implementation
(a `POST /orders` endpoint) is exactly the v1 mistake, because a manual order
path is a second route to the broker, and second routes bypass risk.

Instead, the operator is modelled as a bot with no script:

```toml
[bots.manual]
kind       = "operator"     # targets arrive via API, not from a script
allocation = 0.1
```

```json
POST /commands
{ "action": "set_target", "select": {"bots": ["manual"]}, "target": 0.5,
  "instrument": "BTC-USD", "reason": "discretionary" }
```

It flows through the identical pipeline — allocator, sleeve cap, risk gate,
router — which yields for free:

- Manual trades cannot exceed a bounded sleeve
- Every risk check applies, including global concentration
- P&L attribution works, so discretionary calls can be compared against bots
- It lands in the event log and replays like anything else
- The kill switch covers it

**One pipeline, no exceptions.** A second call site reaching `Broker::submit`
is the architecture failing.

Order cancellation is likewise a command, not a REST verb:

```json
POST /commands { "action": "cancel_order", "select": {"order_ids": ["..."]} }
POST /commands { "action": "cancel_all",   "select": {"bots": ["btc_sma"]} }
```
