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
(definitions), runs, bars, indicators, symbols/search, SSE events, docs. Two
routes are stubs: `GET /quote/{symbol}` (always 404 — see Phase 3) and
`POST /secrets/{name}/test` (shape-only — see Phase 5).

**Backend** — the money path (feed → aggregate → decide → gate → fill → record)
is built and shared across backtest/paper/serve; the risk gate, sizer,
allocator, portfolio, catalog, and RunStore are wired. What remains is a set of
subsystems that are **built and tested but not connected to a run mode**, plus
config sections parsed but not consumed. That "wire the built thing" set *is*
the backlog below.

## The real backlog: built-but-unwired

Confirmed by zero-production-caller inventory. Ordered by value and dependency.

### Phase 1 — Correctness & safety (contained)

1. **FX-aware gate equity** — `Portfolio::equity_in` + `FxRates` exist but nothing
   calls them; the gate's daily-loss anchor and concentration denominator use
   `equity()` at an implicit 1:1. Latent today (catalogue is all `*-USD`), but a
   non-base-quote instrument (e.g. `ETH-EUR`) would silently misreport. Route
   `marked_equity`/gate equity through `equity_in` and treat `None` (a mark that
   can't be valued) as a **hard halt** — fail-safe, not silent. Owner:
   `src/engine/portfolio.rs`, `src/server/runner.rs`, `src/server/supervisor.rs`.

2. **CLI storage split-brain** — CLI catalogue commands ignore `[storage]` and
   always read/write local, while `serve` honors the configured backend, so an
   `s3` config backfills locally then serves an empty cloud store. Route the CLI
   catalogue through `Catalog::with_storage`. **Blocked on** the `Query::open`
   double-path trap (a local `with_storage` doubles the data-dir segment for
   `bars --sql`) — fix that path construction first. Owner: `src/data/`,
   `src/main.rs`.

### Phase 2 — Observability & operability

3. **Metrics exporter** — six money-path counters exist and are flag-gated by
   `[observability].metrics`, but nothing exposes them; a backend cannot scrape.
   Add a Prometheus text endpoint (e.g. `GET /metrics`) or an OTLP exporter,
   config-gated, zero-cost when disabled. Owner: `src/observability.rs`,
   `src/server/http.rs`. Task #40.

4. **Wire the notifier** — the alert bus + log/webhook notifiers are built and
   tested but have no caller, so a `RISK.DAILY_LOSS_HALT` never pages. Add a
   `--notifier` / `[notifier]` config (webhook URL + severity threshold),
   construct a `NotificationBus` in the supervisor, and feed it the `RISK.*` and
   `LIVE.*` codes the gate and arming gates already emit. Owner:
   `src/plugins/egress/notifier/`, `src/server/supervisor.rs`.

### Phase 3 — Live market-data surface

5. **L1 quote feed** — `stream_quotes` (Coinbase) is built but unwired, so
   `state.latest_quotes` is never populated and `GET /quote/{symbol}` always
   404s. Spawn the quote stream in `serve`, populate the cache, and the quote
   route works — which also unblocks **server-side alert firing** (today the
   desktop client evaluates crossings). Owner:
   `src/plugins/ingress/data_source/mod.rs`, `src/main.rs`, `src/server/http.rs`.

6. **L2 book feeds** — `stream_book` is built for several venues but internal-only
   and unwired; it needs **sequence-gap resync + crossed-book flagging** before
   wiring. (Independent of the L1 route above.)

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
