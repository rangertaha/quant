# API — Routes

> Part of the [API](index.md) section. See the [docs index](../../index.md).

> **This page is the design target — the full intended route surface, much of it
> not yet built.** For the routes that actually exist today and their exact
> request/response shapes, the canonical reference is the **[OpenAPI
> spec](openapi.yaml)** — served live at `/openapi.yaml`, browsable at `/docs`,
> or via `quant docs`.

## Routes

```
GET  /bots                     list + status
GET  /bots/:name               detail, P&L, positions
GET  /bots/:name/logs
GET  /bots/:name/source        editable source of a scripted bot; {source, scripted}
PUT  /bots/:name/source        {source} hot-reload — swaps decision logic in
                               place, keeps position; a compile error or a
                               changed instrument/signal contract is a domain
                               no ({reloaded:false, code, message}), running
                               script untouched
GET  /bots/:name/actions       custom actions the script registered
POST /bots/:name/actions/:name run one custom action (sandboxed — no orders)
GET  /jobs/:id                 status, progress, result
GET  /commands/:id             command outcome
GET  /events                   SSE stream (public; CORS-open so the desktop app
                               subscribes with native EventSource)
GET  /bars                     ?symbol=&tf=&venue=&from=&to= — OHLCV candles
GET  /indicators               indicator kinds the engine can compute
GET  /indicators/:kind         ?symbol=&tf=&venue=&period=&from=&to= — series
                               computed by the engine's own code (chart parity)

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
POST /jobs      {type, params}            backfill | verify | reconcile |
                                          backtest | sweep | compare | parity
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
> is required before it ships** — see [security.md](../../operate/security.md). The server
> refuses to bind `0.0.0.0` without TLS, and `/secrets` request bodies are
> never logged.

Creation and control stay on separate paths: `POST /bots` means "create a bot,"
so control lives at `/commands` rather than overloading one endpoint with two
meanings. It also lets a selector target jobs and system-wide actions through
the same envelope.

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

See **[cli.md](../cli/index.md)** for the full surface, UX conventions, and exit codes.
