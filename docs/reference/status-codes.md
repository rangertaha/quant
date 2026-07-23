# Status codes & lifecycles

> **Status: mixed.** The catalogue is the design target and most codes are not
> yet emitted by any code path. Codes that are live today: the `LIVE.*` arming
> gates, `VENUE.NOT_CONFIGURED`, and the `RISK.*` codes from the mandatory
> prelude. Codes are still string literals, but M7 added `Severity` and
> `severity_of(code)` in `src/core/status.rs` — so the *alerting policy* below
> is real even though the full `StatusSpec` type is not.
> See [index.md](../index.md).

Every state a bot or job can be in, and every reason an action can be refused,
is a stable machine-readable code. This is what makes alerting policy a lookup
instead of a regex over log strings, and what makes the audit log queryable.

## Bot lifecycle

A finite state machine, same discipline as the FIX-style order state machine.
Illegal transitions are rejected rather than silently corrupting state.

```mermaid
stateDiagram-v2
    [*] --> PENDING
    PENDING --> VALIDATING
    VALIDATING --> REJECTED : validation failed
    VALIDATING --> WARMING : ok
    WARMING --> RUNNING : indicators warm
    WARMING --> FAILED : script error
    RUNNING --> PAUSED : pause
    PAUSED --> RUNNING : resume
    RUNNING --> WARMING : param change (re-warm)
    PAUSED --> WARMING : param change (re-warm)
    RUNNING --> FLATTENING : flatten / stop
    PAUSED --> FLATTENING : flatten / stop
    RUNNING --> FAILED : script error / timeout
    FAILED --> FLATTENING : auto-flatten sleeve
    FLATTENING --> STOPPED : positions closed
    REJECTED --> [*]
    STOPPED --> [*]
```

| State | Meaning |
|---|---|
| `PENDING` | Submitted, queued for validation |
| `VALIDATING` | Compiling script, checking config, data, signals, cycles |
| `REJECTED` | Failed validation — never ran, terminal |
| `WARMING` | Loading history, warming indicators; not yet trading |
| `RUNNING` | Active |
| `PAUSED` | No new entries; still manages open positions |
| `FLATTENING` | Closing positions |
| `FAILED` | Error; sleeve auto-flattened |
| `STOPPED` | Clean stop, no positions, terminal |

**Policy:** failures escalate rather than liquidating on first offence. A first
`SCRIPT.TIMEOUT` moves the bot to `PAUSED` with its position and protective
orders intact; repeated timeouts, or any failure while the position is
*unprotected*, go to `FAILED` + flatten. `SCRIPT.RUNTIME_ERROR` and
`SCRIPT.OPERATION_LIMIT` flatten immediately — those are structural breakage,
not slowness. See [bots.md](../build/bots/lifecycle.md#lifecycle-and-isolation).

## Job lifecycle

Jobs are finite, report progress, and produce a result — unlike bots, which are
long-lived and hold positions.

```mermaid
stateDiagram-v2
    [*] --> QUEUED
    QUEUED --> RUNNING : slot available
    QUEUED --> CANCELLED : cancelled before start
    RUNNING --> SUCCEEDED : complete
    RUNNING --> PARTIAL : incomplete but usable
    RUNNING --> FAILED : error
    RUNNING --> CANCELLED : cancelled
    SUCCEEDED --> [*]
    PARTIAL --> [*]
    FAILED --> [*]
    CANCELLED --> [*]
```

| State | Meaning |
|---|---|
| `QUEUED` | Accepted, awaiting a runner slot |
| `RUNNING` | Executing; reports `progress` (0.0–1.0) and a message |
| `SUCCEEDED` | Completed, result available |
| `PARTIAL` | Completed with gaps — e.g. backfill got 2020–2023 but the venue has no 2019 data. **Usable, but the caller must know.** |
| `FAILED` | Terminal error, result unusable |
| `CANCELLED` | Stopped by operator |

`PARTIAL` matters: a backfill that silently returns less than requested is how
you end up backtesting three years while believing you tested five.

## Code format

Namespaced strings, not numerics — readable in logs, self-documenting, no
central registry needed to avoid collisions.

```
NAMESPACE.SPECIFIC_REASON
```

### Metadata drives behavior

```rust
pub struct StatusSpec {
    pub code:      &'static str,
    pub severity:  Severity,     // Info | Warn | Error | Critical
    pub retryable: bool,
    pub halts_bot: bool,
}
```

Alerting, retry, and halt behavior are derived from the code rather than
hand-coded at each call site. Adding a code means declaring its policy once.

> **Partly real (M7).** `severity_of(code) -> Severity` in
> `src/core/status.rs` derives severity from the code — a specific code first,
> then its namespace, defaulting a `LIVE.*` code no one has seen yet to
> `Critical`. That is the `severity` field of the spec above, live and tested.
> `retryable` and `halts_bot` are not yet a declared type — the full
> `StatusSpec` remains design.

## Catalogue

### `VALIDATION.*` — submission-time, bot never runs

| Code | Meaning |
|---|---|
| `VALIDATION.SCRIPT_COMPILE_ERROR` | Rhai failed to compile |
| `VALIDATION.MISSING_HANDLER` | No `config()` or `on_bar()` |
| `VALIDATION.BAD_CONFIG` | Config does not match schema |
| `VALIDATION.UNKNOWN_INSTRUMENT` | Instrument not offered by the venue |
| `VALIDATION.UNSUPPORTED_TIMEFRAME` | Venue capability mismatch |
| `VALIDATION.UNKNOWN_INDICATOR` | `GET /indicators/{kind}` named an indicator the engine has no builder for |
| `VALIDATION.INVALID_PERIOD` | Indicator period out of range (`1 ..= 100000`); an unbounded value would abort the process via a giant allocation |
| `VALIDATION.UNKNOWN_SIGNAL` | Subscribed signal not registered |
| `VALIDATION.INSUFFICIENT_HISTORY` | Not enough data to backtest |
| `VALIDATION.CYCLE_DETECTED` | Publish/subscribe graph is cyclic |
| `VALIDATION.ALLOCATION_EXCEEDED` | Sleeves would sum above `1 − fee_headroom` |
| `VALIDATION.SLEEVE_EXCEEDS_GLOBAL_CAP` | Sleeve > global concentration cap; bot could never fill |
| `VALIDATION.DUPLICATE_NAME` | Bot name already exists |
| `VALIDATION.BAD_ALERT` | `POST /alerts` price not positive/finite, or symbol blank |

### `RISK.*` — order refused by the gate

| Code | Severity | Halts |
|---|---|---|
| `RISK.ORDER_NOTIONAL_EXCEEDED` | Warn | no |
| `RISK.SLEEVE_EXCEEDED` | Warn | no |
| `RISK.GLOBAL_CONCENTRATION` | Warn | no |
| `RISK.PRICE_COLLAR` | Warn | no |
| `RISK.RATE_LIMIT` | Warn | no |
| `RISK.NET_SHORT_CLAMPED` | Warn | no |
| `RISK.BUYING_POWER_CLIPPED` | Warn | no |
| `RISK.BELOW_MIN_NOTIONAL` | Info | no |
| `RISK.INVALID_REDUCE` | Error | no |
| `RISK.UNVALUABLE_MARK` | **Critical** | **all bots** |
| `RISK.DAILY_LOSS_HALT` | **Critical** | **all bots** |
| `RISK.KILL_SWITCH` | Critical | all bots |

Checks in the **mandatory prelude** — kill switch, daily loss, global
concentration, sleeve cap, spot clamp, order state machine — are compiled in and
cannot be disabled or reconfigured via `disable_plugin` or
`set_plugin_config`. Plugin checks append to that set; they never replace it.
A plugin check's `Reduce` verdict is validated by the gate itself — a malformed
reduction (≤ 0, or larger than the order it claims to reduce) is rejected as
`RISK.INVALID_REDUCE` rather than trusted, since the mandatory prelude only
ever examined the original size. Unlike the routine user-facing reject reasons
above (a strategy hitting its own notional/sleeve limit), an invalid reduction
is a *plugin bug*, so it carries the `RISK` family-default `Error` severity from
`severity_of` — worth an alert, not a quiet warn. (The finer Warn/Info policy
the other rows document is the design target; `severity_of` names only the three
halts — `DAILY_LOSS_HALT`, `KILL_SWITCH`, `UNVALUABLE_MARK` — as `Critical` and
resolves every other `RISK.*` code to the `Error` default.)
`disable_plugin` refuses `kind: RiskCheck` outright, and a startup assertion
verifies the mandatory set is non-empty.

`RISK.UNVALUABLE_MARK` is raised when the account cannot be marked to market in
its base currency — a held position's quote currency has no FX rate, so
`Portfolio::equity_in` returns `None`. A mark you cannot value must not trade:
the live loop engages the kill switch (halting opens, still allowing flattens,
and pushing the alert onto the notifier) and CLI `paper` stops. The FX table is
seeded with the USD-pegged stablecoins (`USDT`, `USDC` → USD 1:1), so every
USD-denominated Coinbase product (`*-USD`, `*-USDT`, `*-USDC`) values without a
rate feed; this fires only for a genuinely foreign quote (`EUR`, `GBP`, or a
crypto quote like `ETH-BTC`) held without a rate.

### `SCRIPT.*` — bot runtime failure

| Code | Meaning |
|---|---|
| `SCRIPT.RUNTIME_ERROR` | Uncaught error in a handler |
| `SCRIPT.TIMEOUT` | Handler exceeded its time budget |
| `SCRIPT.OPERATION_LIMIT` | Rhai operation cap hit — likely a runaway loop |
| `SCRIPT.BAD_TARGET` | `target()` non-finite (NaN/inf) or outside `[-1, 1]` |
| `SCRIPT.NO_SUCH_ACTION` | `POST /bots/{name}/actions/{action}` named an action the script does not define |
| `SCRIPT.ACTION_FAILED` | A custom action raised while running |
| `SCRIPT.NOT_SCRIPTED` | `PUT /bots/{name}/source` against a compiled-in Rust bot (no editable source) |
| `SCRIPT.RELOAD_CONTRACT_CHANGED` | A hot reload changed the instrument or signal contract; needs a redeploy |

`RUNTIME_ERROR`, `OPERATION_LIMIT`, and `BAD_TARGET` flatten immediately.
`TIMEOUT` escalates — see the policy above.

**`BAD_TARGET` checks `is_finite()` before the range test.** Every IEEE-754
comparison with NaN is false, so a naive `x > 1.0 || x < -1.0` passes NaN
straight through to the allocator.

### `JOB.*`

| Code | Retryable | Meaning |
|---|---|---|
| `JOB.UNKNOWN_TYPE` | no | Not a registered job type |
| `JOB.BAD_PARAMS` | no | Parameters failed schema validation |
| `JOB.ALREADY_RUNNING` | no | Identical job in flight — deduped |
| `JOB.TIMEOUT` | yes | Exceeded its time budget |
| `JOB.CANCELLED` | no | Stopped by operator |
| `JOB.UPSTREAM_FAILED` | yes | Venue unavailable mid-backfill |
| `JOB.PARTIAL_RANGE` | no | Completed, but venue had no data for part of the range |
| `JOB.NO_DATA` | no | Requested range returned nothing |
| `JOB.INSUFFICIENT_HISTORY` | no | Backtest requested beyond available data |
| `JOB.NOT_FOUND` | no | `GET /jobs/:id` for an unknown job id |
| `JOB.PANIC` | no | The job task panicked; caught and recorded as `FAILED` rather than stranding it `RUNNING` |

### `VENUE.*` — external

| Code | Retryable |
|---|---|
| `VENUE.UNAVAILABLE` | yes |
| `VENUE.RATE_LIMITED` | yes |
| `VENUE.AUTH_FAILED` | no — halts trading, alerts |
| `VENUE.REJECTED` | no |
| `VENUE.INSUFFICIENT_FUNDS` | no |
| `VENUE.RECONCILE_MISMATCH` | no — **Critical**, halts new orders |
| `VENUE.NOT_CONFIGURED` | no — no broker registered for the order's venue |

`VENUE.NOT_CONFIGURED` is raised by `BrokerRouter` when an order names a venue
that has no registered broker. It is an error rather than a no-op on purpose: a
silently dropped order is indistinguishable from a bot that chose not to trade.

### `DATA.*`

| Code | Meaning |
|---|---|
| `DATA.STALE_FEED` | No tick within the expected interval |
| `DATA.GAP_DETECTED` | Missing bars in the catalog |
| `DATA.BAD_OHLC` | e.g. `high < close` |
| `DATA.SIGNAL_STALE` | Subscribed signal past its freshness budget |
| `DATA.BAD_SIGNAL` | A signal value is the wrong type, non-finite, or knowable before its event |
| `DATA.SINK_UNAVAILABLE` | A pushed signal could not be queued — the runner is not draining |
| `DATA.WARMUP_DIVERGENCE` | Snapshot and re-warmed indicator state disagree |
| `DATA.BAR_MISMATCH` | Locally aggregated bar differs from the venue's official candle |
| `DATA.PARITY_DIVERGENCE` | Replay produced a different target sequence than the live run |
| `DATA.SNAPSHOT_MISMATCH` | Snapshot disagrees with replay-from-genesis — **Critical**, blocks truncation |
| `DATA.SCHEMA_MISMATCH` | A stored parquet (catalogue bars or signals) has an unexpected schema — a truncated, foreign, or version-mismatched file in the directory. Surfaces in the message; its machine code is `INTERNAL.UNEXPECTED` (an `anyhow`-wrapped read error) |
| `DATA.PRECISION_LOSS` | A stored value needs more than `f64`'s ~15 significant digits — the write path refuses it rather than silently rounding (see the Decimal128 migration) |

### `COMPARE.*` — `quant compare` gates

The outcome counterpart to `DATA.PARITY_DIVERGENCE`: where parity checks the
*decisions* match, these check the *outcomes* are close enough to promote. Both
exit non-zero so a promotion script stops on them.

| Code | Meaning |
|---|---|
| `COMPARE.SLIPPAGE_EXCEEDED` | Mean execution slippage of B vs A is over the `--tolerance-bps` budget |
| `COMPARE.FILLS_DIVERGED` | The two runs' fills do not line up (count or side) — outcomes are not comparable at the fill level; use `verify-parity` |

### `COMMAND.*`

| Code | Meaning |
|---|---|
| `COMMAND.UNKNOWN_ACTION` | Not a registered action |
| `COMMAND.NO_MATCH` | Selector matched zero targets |
| `COMMAND.INVALID_STATE` | e.g. resume on a `FAILED` bot |
| `COMMAND.NOT_ACCEPTED` | Script declares no matching `on_command` |
| `COMMAND.DUPLICATE` | Idempotency key already applied |
| `COMMAND.IDEMPOTENCY_KEY_REUSED` | The same idempotency key was reused for a *different* command — a `409`, so a new command is never silently no-op'd by replaying the original |

### `SECRET.*`

| Code | Meaning |
|---|---|
| `SECRET.NOT_FOUND` | No such secret name |
| `SECRET.TEST_FAILED` | Credential rejected by the venue |
| `SECRET.IN_USE` | Delete refused — a running bot depends on it |

### `LIVE.*`

| Code | Meaning |
|---|---|
| `LIVE.INSTANCE_LOCKED` | Another engine holds the `state.db` lock — one engine per account |
| `LIVE.NOT_ENABLED` | `live.enabled` is false |
| `LIVE.KILL_SWITCH_ENGAGED` | Kill switch must be explicitly disengaged |
| `LIVE.GATES_NOT_CLEARED` | Config has not passed its promotion gates |
| `LIVE.NO_CREDENTIALS` | Venue credentials absent or untested |
| `LIVE.DRY_RUN` | `live.dry_run` is set — order simulated, nothing sent |
| `LIVE.NOT_IMPLEMENTED` | Armed, but the venue's order placement is unbuilt |
| `LIVE.SANDBOX_VALIDATION_REQUIRED` | Armed; Polymarket order was EIP-712 **signed** but deliberately not sent — sending is gated on operator sandbox validation of the order schema + verifying contract |
| `LIVE.NOT_WIRED` | Armed, but the engine's `submit` deliberately does not auto-place — the live path (`place_order`) is opt-in |
| `LIVE.NOT_FILLED` | An order response reports no executed fill (pending/rejected, or needs settlement polling) |
| `LIVE.MALFORMED_FILL` | An order response is missing or has an unparseable `filled_size`/`executed_value`/`fill_fees` field |

The first four `LIVE.*` codes above are the [arming gates](../operate/security.md#arming-gates),
checked in a fixed order; only the first failing gate is reported.

`LIVE.DRY_RUN` is the one refusal that still returns `Ok(Fill)`: the order is
recorded, a synthetic fill at the reference price (zero fee) is returned, and
the engine proceeds exactly as it would live. That is what makes dry-run a
faithful rehearsal rather than a separate code path.

`LIVE.NOT_IMPLEMENTED` / `LIVE.NOT_WIRED` are returned when all four gates pass
but the venue's send path is intentionally not auto-wired. `LIVE.SANDBOX_VALIDATION_REQUIRED`
is the Polymarket case: the order IS built and EIP-712 signed (the crypto path is
real and vector-verified), but it is deliberately not POSTed — a subtly-wrong
`verifyingContract` or order-schema constant would be silently rejected by the
venue, so sending stays gated until an operator validates a signed order against
the CLOB sandbox. See the [roadmap](../planning/roadmap.md) for when this closes.

### `PLUGIN.*`

| Code | Meaning |
|---|---|
| `PLUGIN.NOT_FOUND` | No such plugin registered |
| `PLUGIN.BAD_CONFIG` | Value failed the declared field schema |
| `PLUGIN.MISSING_REQUIRED` | A required field is unset |
| `PLUGIN.UNKNOWN_FIELD` | Field not in the plugin's schema |
| `PLUGIN.TEST_FAILED` | Config valid, but connectivity check failed |
| `PLUGIN.IN_USE` | Disable refused — running bots depend on it (use `force`) |
| `PLUGIN.RESTART_REQUIRED` | Applied, but a field with `apply: Restart` changed |

### `INTERNAL.*` — uncategorized host failure

The catch-all for a failure that is not a domain condition: an underlying
`std::io::Error` or an `anyhow`-wrapped error with no more specific code. These
carry the `INTERNAL` family-default `Error` severity. Reaching one is not a bug
in itself — it is the honest bucket for "something failed that we did not model
as a typed condition" — but a code path that hits `INTERNAL.*` often is a
candidate for a named code.

| Code | Meaning |
|---|---|
| `INTERNAL.IO` | An I/O error (missing file, permission, disk) with no domain code |
| `INTERNAL.UNEXPECTED` | Any other unclassified error (`anyhow`-wrapped) |

### `RUN.*` — run-artifact reads

| Code | Meaning |
|---|---|
| `RUN.NOT_FOUND` | `GET /runs/:id` (or `quant run show`) for an unknown run id |

### `AUTH.*` — control-plane authentication

| Code | Meaning |
|---|---|
| `AUTH.INVALID_TOKEN` | Missing or invalid bearer token on a protected route (`401`) |

### `STORE.*` — event store

| Code | Meaning |
|---|---|
| `STORE.CORRUPT_PAYLOAD` | A persisted event's JSON is unparseable — named with the sequence number (and field) so the bad record is locatable |

### `STATE.*` — state backend

| Code | Meaning |
|---|---|
| `STATE.BACKEND_UNAVAILABLE` | Config selects a state backend (e.g. postgres) the binary was built without — rebuild with the matching feature |

## Rejection payload

Never a bare string. Always code + message + context:

```json
{
  "code": "RISK.GLOBAL_CONCENTRATION",
  "message": "order would put BTC-USD at 34% of equity, limit 30%",
  "context": {
    "bot": "btc_sma",
    "instrument": "BTC-USD",
    "current": 0.28,
    "would_be": 0.34,
    "limit": 0.30
  }
}
```

The context object is what makes a rejection actionable without opening the
source.

## HTTP status vs domain status

Do not conflate them.

| Situation | HTTP | Body |
|---|---|---|
| Command processed, action refused | `200` | domain code |
| Bot submission refused at validation | `200` | `VALIDATION.*` code |
| Bot name already exists | `409` | `VALIDATION.DUPLICATE_NAME` |
| Bulk command, mixed outcomes | `207` | per-item codes |
| Malformed request, bad JSON, unknown field | `400` | — |
| Missing or invalid auth token | `401` | — |
| Bot or job not found | `404` | — |
| Duplicate idempotency key | `200` | original result, `COMMAND.DUPLICATE` |
| Internal failure | `500` | — |

A correctly processed refusal is a success at the transport layer. The request
worked; the answer was no.

## Why this pays off

- **Alerting is a lookup, not a regex.** `VENUE.UNAVAILABLE` retries silently;
  `RISK.DAILY_LOSS_HALT` pages you; `SCRIPT.RUNTIME_ERROR` waits until morning.
- **The audit log becomes queryable.** "How often did risk reject this bot last
  month, and why?" is a SQL query because codes are structured.
- **Retryability is a property of the code**, declared once rather than
  re-decided at each call site.
- **Enumerating the codes forces you to enumerate the failure modes**, which is
  most of the value before a line is written.
