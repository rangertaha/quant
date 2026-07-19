# Control plane

> **Status: mixed.** Implemented routes: `GET /bots`, `GET /account`,
> `POST /commands`, `GET|POST /jobs`, `GET /jobs/{id}`, `POST /signals/{name}`,
> `GET|POST /secrets`, `DELETE /secrets/{name}`, `POST /secrets/{name}/test`,
> `GET /health`, plus the M8 dashboard reads `GET /`, `GET /runs`,
> `GET /runs/{id}`, `GET /bars` — with token auth on mutations and a refusal to
> bind `0.0.0.0` without TLS. Jobs (M7) run `backfill`, `verify`, `backtest`, and
> `sweep` on their own tasks with progress, and report `PARTIAL` distinctly from
> `SUCCEEDED`. **Not implemented:** `POST /bots` (bots load only from `--bot` at
> startup). See [index.md](index.md).

HTTP via [axum](https://github.com/tokio-rs/axum). Reads are REST; mutations are
commands.

Transport is a plugin (`ControlTransport`) over a transport-agnostic envelope,
so nng, gRPC, or a Unix socket can be added later without touching handlers.
HTTP is the default because a monitoring UI eventually needs it, `curl` matters
most when something is wrong, it is pure Rust with no C toolchain, and the
control plane is low-throughput — the hot path never touches a socket.

## Routes

```
GET  /bots                     list + status
GET  /bots/:name               detail, P&L, positions
GET  /bots/:name/logs
GET  /jobs/:id                 status, progress, result
GET  /commands/:id             command outcome
GET  /events                   SSE stream (from the in-process bus)

GET  /account                  balances per currency, equity, buying power
GET  /account/history          equity curve over time
GET  /positions                aggregate + per-bot
GET  /positions/:instrument
GET  /orders                   ?status=&bot=&instrument=&from=&to=
GET  /orders/:id               detail + full event history for that order
GET  /fills                    execution history
GET  /trades                   round-trip entry→exit with realized P&L
GET  /pnl                      realized/unrealized by bot, instrument, period
GET  /performance              Sharpe, max DD, win rate, exposure
GET  /instruments              tick size, min notional, precision
GET  /venues                   capabilities, connection status
GET  /reconcile                venue vs internal state, with diff

POST /bots      {name, script, config}    submit — validate, compile, start
                                          (replace = delete_bot then re-submit)
POST /jobs      {type, params}            backfill | verify | backtest | sweep
POST /signals/:name {value, ts_event?}    push to a webhook signal source
POST /commands  {action, select, ...}     ALL mutations

GET    /secrets                           names + metadata, NEVER values
POST   /secrets            {name, value}  set or rotate — write-only
DELETE /secrets/:name
POST   /secrets/:name/test                verify against venue; ok/error only

GET    /plugins                           name, kind, enabled, health, last error
GET    /plugins/:name                     schema + settings + secret field status
POST   /commands {action:set_plugin_config}  secret fields routed to SecretStore
POST   /plugins/:name/test                validate + connectivity check
```

> Secrets management makes this API a credential endpoint, so **authentication
> is required before it ships** — see [security.md](security.md). The server
> refuses to bind `0.0.0.0` without TLS, and `/secrets` request bodies are
> never logged.

Creation and control stay on separate paths: `POST /bots` means "create a bot,"
so control lives at `/commands` rather than overloading one endpoint with two
meanings. It also lets a selector target jobs and system-wide actions through
the same envelope.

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

## Plugin configuration

Plugin config is **settings plus secret-marked fields**, driven by a schema the
plugin declares. The API needs no per-plugin code — validation, storage
routing, and redaction all derive from the schema.

```rust
pub struct FieldSpec {
    pub name:        &'static str,
    pub kind:        FieldKind,   // String | Int | Bool | Duration | Enum | Secret
    pub required:    bool,
    pub default:     Option<Value>,
    pub apply:       Apply,       // Live | Reconnect | Restart
    pub description: &'static str,
}
```

Marking a field `Secret` is what routes it: stored in the `SecretStore` rather
than the config store, never returned by `GET`, redacted in logs.

```json
GET /plugins/coinbase
{
  "name": "coinbase",
  "kind": "DataSource+Broker",
  "enabled": true,
  "health": "connected",
  "config": {
    "base_url": "https://api.exchange.coinbase.com",
    "rate_limit_rps": 10,
    "ws_reconnect_backoff": "5s"
  },
  "secrets": {
    "api_key":    { "set": true,  "fingerprint": "sha256:ab12…", "updated_at": "…" },
    "api_secret": { "set": true,  "fingerprint": "sha256:cd34…", "updated_at": "…" },
    "passphrase": { "set": false }
  }
}
```

Fingerprints confirm *which* credential is loaded without exposing it — useful
when it is unclear whether the paper or live key is active.

### `apply` semantics

A rate limit can change live; a base URL or credential requires a reconnect.
The plugin declares this per field so the server knows whether to hot-apply or
cycle the adapter. Same problem as changing a warmed indicator's period, same
shape of answer.

| `apply` | Behavior |
|---|---|
| `Live` | Takes effect on next use |
| `Reconnect` | Adapter is cycled; open orders unaffected (venue-side state) |
| `Restart` | Requires a process restart; flagged in the response |

### Disable while in use

Disabling a venue plugin that running bots depend on is refused with
`PLUGIN.IN_USE`, unless the command carries `force: true` — which flattens and
stops the dependent bots first. Silently pulling a broker out from under live
positions is the failure this prevents.

```json
POST /commands
{ "action": "disable_plugin", "select": {"plugins": ["coinbase"]}, "force": false }
```

### Config changes are events

Applied through the event loop and appended to the log like any other command.
Non-secret values are logged in full; secret fields are logged by name and
fingerprint only, never by value.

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

## Venue truth vs cached view

Balances and positions have two sources: what the venue reports, and what was
derived from the event log. **Both are always returned, with a sync timestamp.**

```json
{
  "instrument": "BTC-USD",
  "internal": { "qty": "0.4500", "avg_px": "61200.00" },
  "venue":    { "qty": "0.4500", "synced_at": "2026-07-19T14:22:03Z" },
  "in_sync":  true
}
```

A view showing a single number is one that lies during precisely the incident
where truth matters. Divergence raises `VENUE.RECONCILE_MISMATCH` — `Critical`,
halts new orders, alerts.

## Jobs

```json
POST /jobs { "type": "backfill", "venue": "coinbase", "symbol": "BTC-USD",
             "timeframe": "1h", "from": "2020-01-01" }
POST /jobs { "type": "verify",   "symbol": "BTC-USD" }
POST /jobs { "type": "backtest", "symbol": "BTC-USD", "bot": "<rhai source>",
             "from": "2023-01-01", "to": "2024-01-01" }
POST /jobs { "type": "sweep",    "symbol": "BTC-USD",
             "fast": [10, 20], "slow": [50, 100] }
```

Jobs are built-in operations with typed parameters, not scripts. Backfill's
hard parts — HMAC signing, pagination cursors, rate limits, retry with
backoff — are exactly what scripts are bad at.

**Backtest is a job, not a separate program.** The same bot source submitted as
the `bot` field of `/jobs {type:backtest}` is what `/bots` would run; only the
clock and broker differ. Both reach the one `backtest::run` the CLI drives, so
the paths cannot diverge — with no `bot`, the built-in `sma_cross` runs over the
`fast`/`slow` periods, which is also what `sweep` grid-searches and ranks by
Sharpe. If those paths diverged, the whole design would leak.

## Signals

Signals reach the engine three ways, all landing on the same point-in-time store
a backtest reads: an HTTP poller and a websocket the engine *pulls* from, and a
webhook it *receives* on.

```json
POST /signals/tv_alert { "value": 1.0 }
POST /signals/funding  { "value": "0.0125", "ts_event": "2024-01-01T08:00:00Z" }
```

The sink must have been registered from a `--webhook-signal` config at startup;
an unknown name is `VALIDATION.UNKNOWN_SIGNAL`. The body is
`{"value": <number|string>}` with an optional `ts_event` (RFC 3339) naming when
the underlying event occurred — absent, the value is known as of arrival. A
numeric string is accepted for a `float` source. A wrong-typed, non-finite, or
future-dated value is `DATA.BAD_SIGNAL`.

**This route is authenticated** — unlike the dashboard's `/runs` and `/bars`
reads, a signal steers trading, so pushing one is a mutation and needs the
bearer token. The value is staged through the one-bar visibility lag exactly as
a polled or streamed value is, so a webhook cannot smuggle in lookahead.

## CLI

Every route here has a CLI equivalent — a tested invariant, so nothing is
reachable only over HTTP. Nouns mirror routes (`/bots` ↔ `quant bot`,
`/commands` ↔ `quant ctl`, `/reconcile` ↔ `quant reconcile`).

See **[cli.md](cli.md)** for the full surface, UX conventions, and exit codes.
