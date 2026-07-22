# Backend / API / CLI — forward plan

> A current, actionable plan for the three operator-facing surfaces: the **CLI**
> (`src/main.rs`), the **HTTP API** (`src/server/http.rs`), and the **backend**
> that sits behind them (supervisor, jobs, plugins, storage, observability).
> This is the "what next" companion to the milestone view in
> [roadmap.md](roadmap.md); the architecture invariants live in
> [PLAN.md](../../PLAN.md).

## Where the surfaces stand

**CLI** — complete for the current scope: `backfill run/status/verify/bars`,
`test` (alias `backtest`), `paper`, `serve`, `tui`, `verify-parity`, `compare`,
`docs`, `completions`. There is no `live` verb — live trading is `serve` with a
real broker registered, which is deliberately not done yet (see Phase 5).

**HTTP API** — the control plane is built: bots, account, commands
(pause/resume/flatten/kill, idempotency-keyed), jobs, secrets, plugins, alerts
(definitions), runs, bars, indicators, symbols/search, SSE events, an
authenticated `GET /metrics` (Prometheus), the live L1 `GET /quote/{symbol}`
(Phase 3 item 5), and docs. One route remains a stub:
`POST /secrets/{name}/test` (shape-only — see Phase 5).

**Backend** — the money path (feed → aggregate → decide → gate → fill → record)
is built and shared across backtest/paper/serve; the risk gate, sizer,
allocator, portfolio, catalog, and RunStore are wired. What remains is a set of
subsystems that are **built and tested but not connected to a run mode**, plus
config sections parsed but not consumed. That "wire the built thing" set *is*
the backlog below.

## The real backlog: built-but-unwired

Confirmed by zero-production-caller inventory. Ordered by value and dependency.

### Phase 1 — Correctness & safety (contained) — ✅ DONE

1. ✅ **FX-aware gate equity** — the gate's daily-loss anchor and concentration
   denominator now value the account via `Portfolio::equity_in`; a mark that
   cannot be valued (missing FX rate) is a hard halt (`RISK.UNVALUABLE_MARK` —
   kill switch live, session-stop in `paper`) rather than a silent 1:1
   misreport. Byte-identical for the all-`*-USD` present; the halt is reachable
   only for a cross-currency deploy without a rate.

2. ✅ **CLI storage split-brain** — the CLI commands and `serve`'s background
   jobs now build their catalogue via `Catalog::with_storage`, so a cloud
   backend reads and writes one store. The `Query::open` double-path trap was
   fixed by delegating a local `with_storage` to `Catalog::new` (one local
   layout). Local behaviour is byte-identical; only a cloud config changes.

### Phase 2 — Observability & operability — ✅ DONE

3. ✅ **Metrics exporter** — `serve` installs a Prometheus recorder when
   `[observability].metrics` is enabled and exposes the money-path counters at an
   authenticated `GET /metrics` on the existing router. 404 when disabled.

4. ✅ **Wire the notifier** — `[notifier].enabled` builds a `NotificationBus`
   (log always, webhook from `QUANT_NOTIFIER_WEBHOOK`) attached to the
   supervisor, which pushes every gate rejection onto it; the bus routes by
   severity, so Critical halts page while routine Warn rejects stay quiet.
   Follow-ups: notifier-from-`PluginKind::Notifier` config, and a direct
   `RISK.UNVALUABLE_MARK` alert.

### Phase 3 — Live market-data surface

5. ✅ **L1 quote feed** — `serve` now runs a resilient Coinbase quote feed
   (`stream_quotes_resilient`) that populates `state.latest_quotes`, so
   `GET /quote/{symbol}` serves live bid/ask/mid/spread (404 until the first
   quote). This is the cache **server-side alert firing** will read.

6. **L2 book feeds** — `stream_book` is built for several venues but internal-only
   and unwired; it needs **sequence-gap resync + crossed-book flagging** before
   wiring. (Independent of the L1 route above.) *Remaining.*

   Also remaining from Phase 3: **server-side alert crossing evaluation** over
   the now-populated quote cache (fires `list_alerts` server-side instead of only
   the client).

### Phase 4 — Durability

7. **Wire the event store** — `src/store/` (event log + projection, SQLite/PG) is
   built and tested but the live path uses `RunStore`; there is no
   replay-on-boot. Wiring it is the M3 "log is not wired in" gap: append the
   engine's events, and reconstruct state on restart by replaying then
   reconciling against the venue. Larger, and touches the append-before-dispatch
   durability invariant. Owner: `src/store/`, `src/server/runner.rs`.

### Phase 5 — Live execution (deliberately gated, safety-critical)

8. **Register a real broker** — `CoinbaseBroker`/`PolymarketBroker` are built
   (HMAC/L2 signing, balances) but never registered; `serve` runs `PaperBroker`.
   Arming is intentionally hard: `kill_switch` engaged, `live_enabled` off,
   `dry_run` on, `credentials_tested` false by default. Registering a real
   broker behind those gates — and only then — is the last step. Do this last,
   with the notifier (Phase 2) and event store (Phase 4) in place. Owner:
   `src/plugins/egress/broker/`, `src/server/runner.rs`.

9. **`POST /secrets/{name}/test` real probe** — currently shape-only; a real
   authenticated venue probe pairs with Phase 5 arming (`credentials_tested`).

## Out of scope

**Dropped** (removed from the backlog): the NATS agent transport and the DAG
bot-orchestration / visual-workflow engine. The control transport is HTTP; see
[PLAN.md](../../PLAN.md) ("HTTP/axum … not nng/NATS").

**Deferred, large** (tracked, not scheduled here): the SurrealDB complementary
store, the Parquet Decimal128 migration (breaking schema change — task #36),
multi-instance/cluster config, multi-plugin concurrency (task #35), and
cross-venue arbitrage. These are their own planning docs / memories.
