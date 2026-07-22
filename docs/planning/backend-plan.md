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
(definitions, now fired server-side on a live crossing), runs, bars, indicators,
symbols/search, SSE events, an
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

6. ✅ **Server-side alert crossing evaluation** — `serve` evaluates stored alerts
   against the live quote cache and fires on a crossing (the first quote only
   sets a per-symbol baseline, so a rule never fires on the stale price it was
   created at). A fired alert is disarmed once and stamped `triggered_at`, and an
   `events` refresh is pushed. Decoupled from the notifier bus on purpose: its
   per-code cooldown is for repeating system codes and would collapse distinct
   price alerts. Owner: `src/server/alerts.rs`, `src/main.rs`.

7. **L2 book feeds** — `stream_book` is built for several venues but internal-only
   and unwired. **Crossed-book flagging is now done** (`BookSnapshot::is_crossed`,
   with per-venue recovery: resync on the crypto delta books, skip on Binance's
   full snapshots, log-and-emit on Kalshi's real derived-book cross). What
   *remains* before wiring to a consumer: **sequence-gap / checksum resync** to
   catch desyncs that do not manifest as a cross — Kraken publishes a CRC32 book
   checksum, Kalshi a per-message `seq`; both need venue-specific parsing and
   live validation data, so they are deferred (no consumer yet). (Independent of
   the L1 route above.)

### Phase 4 — Durability

8. **Wire the event store** — 🟡 PARTIAL. Behind `[state].enabled`, `serve` now
   opens the event log, **replays + integrity-verifies it on boot**, records a
   **boot reconciliation** (paper resets each recovered position to flat via a
   `PositionAdjusted`, keeping the log coherent across restarts), and **appends
   every fill + gate rejection** forward. What *remains* — deliberately with the
   real broker (Phase 5), because it only matters then: the **append happens
   after the paper fill, not before dispatch** (crash-safety ordering matters
   only for a network order that can outlive a crash); **recovered state is
   not seeded back into the running engine** (the `Projection` is per-symbol, the
   supervisor per-bot; a real recovery resumes the venue-held position rather
   than resetting to flat); **boot recovery is O(log length)** (nothing writes
   snapshots yet — bounding it needs a live projection + snapshot cadence +
   trusting the snapshot on boot, a money-path safety/speed policy); and the
   **submit + fill appends are not atomic** (a mid-pair failure self-heals for
   paper at the next boot reconciliation, but needs a batched append once the log
   is the reconciliation truth). Owner: `src/store/`, `src/server/runner.rs`.

### Phase 5 — Live execution (deliberately gated, safety-critical)

9. **Register a real broker** — `CoinbaseBroker`/`PolymarketBroker` are built
   (HMAC/L2 signing, balances) but never registered; `serve` runs `PaperBroker`.
   Arming is intentionally hard: `kill_switch` engaged, `live_enabled` off,
   `dry_run` on, `credentials_tested` false by default. **Coinbase live order
   placement is now built as the opt-in, tested `place_order` (signs + POSTs a
   market order, parses the executed fill), but the engine's `submit` dispatch
   still does NOT call it — arming the gates alone cannot trade.** What *remains*:
   (a) wire `submit` → `place_order` (needs the async dispatch path, since `submit`
   is sync) — and `place_order` must first **poll `GET /orders/{id}` to settlement**,
   because Coinbase Exchange fills a market order asynchronously (the immediate
   POST response is usually `pending`/`filled_size: 0`), so parsing the immediate
   response reads an accepted order back as `LIVE.NOT_FILLED`; (b) register the
   broker in `serve`; (c) **Polymarket EIP-712 signing**
   — needs secp256k1/EIP-712 crypto deps (none in the workspace) + the CLOB order
   hash to spec + sandbox validation, deliberately not implemented blind; and
   (d) seed recovered state + append-before-dispatch (Phase 4 item 8). Do this
   last, deliberately. Owner: `src/plugins/egress/broker/`, `src/server/runner.rs`.

10. **`POST /secrets/{name}/test` real probe** — currently shape-only; a real
   authenticated venue probe pairs with Phase 5 arming (`credentials_tested`).

## Out of scope

**Dropped** (removed from the backlog): the NATS agent transport and the DAG
bot-orchestration / visual-workflow engine. The control transport is HTTP; see
[PLAN.md](../../PLAN.md) ("HTTP/axum … not nng/NATS").

**Deferred, large** (tracked, not scheduled here): the SurrealDB complementary
store, the Parquet Decimal128 migration (breaking schema change — task #36),
multi-instance/cluster config, multi-plugin concurrency (task #35 — the
data-source ingress and live loop are single-instrument today; concrete staged
plan in [multi-feed-concurrency.md](multi-feed-concurrency.md)), and cross-venue
arbitrage. These are their own planning docs / memories.
