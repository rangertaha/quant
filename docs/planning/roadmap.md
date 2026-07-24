# Roadmap

> Status: current through M7 (signals, jobs); post-M7 shipped work (SurrealDB
> stores, auth + 2FA, Polymarket paper + gated signing, smart routing, metrics,
> the dataflow engine) is tracked in docs/index.md and
> [dataflow-engine/plan.md](dataflow-engine/plan.md). M4 met; M8–M9 (desktop app) in
> progress. See [index.md](../index.md).

Deliberately front-loads the end-to-end path. **M1 is the milestone v1 never
reached**, and it comes before any server, plugin registry, or scripting layer.

## Where things stand

| | Milestone | State |
|---|---|---|
| M0 | Data | ● done |
| M1 | Honest backtest | ● done |
| M2 | Rhai | ● done |
| M3 | Risk, sleeves, sizer, log | ◐ risk and sizer done; the log is **not wired in** |
| M4 | Live feed + paper | ● paper, `compare`, `verify-parity`, and official-candle reconciliation all done |
| M5 | Server | ◐ supervisor, commands, secrets, **jobs** done; no watched directory, no `POST /bots` |
| M6 | Live | ◐ signing and arming done; **submission deliberately unbuilt** |
| M7 | Signals & plugins | ● sources, point-in-time history, second venue, jobs, bot-to-bot signals, and the **notifier** (severity-routed alerts to log/webhook, wired into `serve`) all done |
| M8–M9 | UI / desktop | ◐ desktop app (Tauri) in progress; the built-in HTML dashboard was retired in favour of it |

Each milestone below carries the same marker, with the specific gaps named. A
milestone is not "done" because the code exists — it is done when its stated
criterion is checkable, and several below are not yet.

## Milestones

### M0 — Data ●
Coinbase REST → Parquet. Idempotent, incremental, gap detection. DataFusion
queries it.

```bash
quant backfill run BTC-USD --tf 1h --from 2020-01-01 --to 2024-01-01
quant backfill status
quant backfill verify
```

**Done when:** real BTC candles are on disk, `verify` reports no gaps or bad
OHLC, and a DataFusion query returns them. — **Met.** `Catalog::verify`,
`catalog.series()`, and the DataFusion `Query` layer are in `src/data/`.
Fetching requires the `run` subcommand; the bare `quant backfill BTC-USD` form
shown in [cli.md](../interfaces/cli/index.md) does not parse.

---

### M1 — Honest backtest ●
Event loop, `TestClock`, one **hardcoded Rust** strategy, `SimulatedBroker`,
real fees and slippage, metrics and tearsheet.

**Done when:** results come from real BTC data. Not sample data, not generated
data, not a sine wave. This gate is the entire point of the milestone ordering.
— **Met**, via `src/backtest/`, `TestClock`, `sma_cross`, and `SimulatedBroker`
at 60bps fee / 5bps slippage. Output is a plain-text summary block; there is no
tearsheet artifact.

---

### M2 — Rhai ●
The same backtest, strategy now a script. Proves the host API and `target()`
semantics.

**Done when:** a `.rhai` bot produces identical results to the M1 hardcoded
strategy, and a test asserts the DataFusion UDWF output equals the incremental
indicator output over real bars. — **Met.** `src/script/host.rs` hosts the bot;
`src/data/udwf.rs` registers `sma` and `ema` as window functions, and the
parity test asserts *bit-equality* (not a tolerance) between the SQL and live
paths across periods 5/14/20/50.

---

### M3 — Risk, sleeves, sizer, log ◐
Allocator, the **sizer** (net → delta → buying power → rounding → deadband →
min-notional), both risk tiers, SQLite event log, snapshots + archival, state
as a projection.

**Done when:** `kill -9` mid-run, restart, and the replayed state matches
exactly what was there before — *and* a snapshot verified against
replay-from-genesis agrees.

**Not met.** The allocator, sizer, and both risk tiers are real
(`src/engine/`). `EventLog` and `Projection` exist in `src/store/` and
`tests/recovery.rs` exercises the replay property — but **nothing outside
`src/store/` references them.** The log is not wired into `main.rs`, the
backtest, the server, or the engine, so the criterion holds inside a unit test
and for no runnable command. There is no restart-replay path.

Also: `SleeveCap` is exported but **not** in the mandatory risk prelude, which
is `KillSwitch, DailyLoss, GlobalConcentration, OrderRate`.

---

### M4 — Live feed + paper ◐
Websocket, `LiveClock`, `PaperBroker`, tick→bar aggregation as a **pure
function in the core**, raw tick recording, official-candle reconciliation.

**Done when:** the *same script from M2* runs under `quant paper` unchanged;
`quant compare <paper> <backtest>` shows slippage within tolerance; and
`quant run verify-parity <paper-run>` reports an **identical target sequence**
after replaying the recorded ticks. The last one is the gate — outcome
similarity is not decision equality.

**Partly met.** `quant paper` runs an M2 script on the live feed, `--record`
captures ticks, and `src/data/aggregate.rs` does tick→bar. Gaps:

- **`quant compare <run-a> <run-b>` now exists** — the run registry (`RunStore`,
  `src/server/runs.rs`) records every backtest, paper, and live session, and
  `compare` measures B's execution slippage against A over paired fills, diffs
  the metrics, and exits non-zero past a `--tolerance-bps` budget. The outcome
  gate the promotion path needs; `verify-parity` remains the decision gate.
- `verify-parity` is a **top-level** command taking a tick file, not
  `quant run verify-parity <run-id>`.
- The top-level `verify-parity` still replays the recorded ticks against a
  fresh run of the *same* script (a nondeterminism check). The stronger form the
  gate calls for — diffing a replay against a **recorded run's** decision trace —
  now exists as `RunArtifact::verify_replay`, exposed over the API as the
  `parity` job.
- Official-candle reconciliation (`DATA.BAR_MISMATCH`) is now built: the
  `reconcile` engine (`src/data/reconcile.rs`) and the `reconcile` job compare
  stored bars against the venue's official candles, and a paper session
  reconciles its aggregated bars against them at the end of the run.

---

### M5 — Server ◐
axum control plane, supervisor, multiple bots, `/commands`, jobs, `/secrets`.

Bots load from a watched directory first; `POST /bots` after. A file drop is
submission — it just uses the filesystem as transport, and works over `scp` and
`git pull` on day one.

**Authentication ships with this milestone, not after it.** `/secrets` makes
the API a credential endpoint, so it cannot be exposed unauthenticated. Also:
refuse to bind `0.0.0.0` without TLS, never log `/secrets` bodies.

**Done when:** three bots run concurrently with distinct sleeves, share one
websocket subscription, `quant cmd flatten --all` closes everything atomically,
and a venue key can be rotated via `POST /secrets` without a restart —
verified with `POST /secrets/:name/test` before arming.

**Mostly met.** `quant serve` runs axum with the supervisor; three bots on
distinct sleeves sharing one subscription is covered by `tests/supervisor.rs`,
including flatten-all and flatten-while-killed. Token auth and the
bind-`0.0.0.0`-without-TLS refusal both ship. Gaps:

- **No watched directory and no `POST /bots`.** Bots load only from
  `--bot name=script.rhai:sleeve` at startup; `/bots` is GET-only.
- **Jobs shipped in M7**, not here — a runner plus `POST /jobs` / `GET
  /jobs/:id`, with `backfill`, `verify`, `reconcile`, `backtest`, `sweep`,
  `compare`, and `parity` types.
- **No `quant cmd` client.** Flatten is reachable only by `POST /commands`, so
  the done-criterion's exact invocation does not exist.

Routes that do exist: `GET /bots`, `GET /account`, `POST /commands`,
`GET|POST /secrets`, `DELETE /secrets/{name}`, `POST /secrets/{name}/test`,
`GET /health`.

---

### M6 — Live ◐ (dry-run)
Coinbase broker (HMAC), reconciliation on startup, all gates in place.

**Done when:** one real order executes at minimum size, reconciliation matches
the venue, and `quant compare <live> <backtest>` runs.

**Not met, deliberately.** `src/plugins/egress/broker/coinbase.rs` implements HMAC
signing, the four [arming gates](../operate/security.md#arming-gates), balance and
open-order reads, and `test_credentials()`. Everything up to the last step is
testable now.

The last step is absent on purpose: with all four gates passed, `submit`
returns `LIVE.NOT_IMPLEMENTED` carrying the JSON body it *would* have sent.
**No code path in this repository can place a real order**, and the broker is
not reachable from the CLI at all.

Remaining for M6: wire the broker into a `quant live` command behind config,
implement armed submission, and add startup reconciliation. The run registry
`compare` needs now exists (`RunStore`), and `quant compare` with it — so the
done-criterion's `quant compare <live> <backtest>` is reachable the moment a
live run is recorded.

---

### M7 — Signals & plugins ●
`SignalSource`, signal history recording, a second venue, notifiers.

Delivered, and now **wired into the live loop**: the supervisor stages each
bot's subscribed signals through the one-bar visibility lag and freshness check
before `on_bar`, drains publications afterward (deferred to the end of the bar
so a value one bot publishes cannot overwrite the previous-bar value another is
about to read), and records both external and bot-published values forward into
the same `SignalStore` a backtest reads point-in-time. `runner::ingest_signals`
polls external sources; `serve` persists live publications. See
`tests/supervisor.rs` for the end-to-end lag, freshness, and bot-to-bot tests.

Delivered:

- **Signals** (`src/core/signal.rs`, `src/plugins/ingress/signal_source/`). `SignalValue` carries
  `ts_event` and `ts_available`; the constructor refuses a value knowable
  before it happened, so lookahead cannot be built. `SignalStore`
  (`src/data/signals.rs`) records history to Parquet and serves point-in-time
  reads keyed on `ts_available` — a backtest cannot see a figure, or a later
  revision of it, before it was published. `SignalSource`/`SignalRegistry`/
  `SignalBook` are the port, the what-exists check, and the decision-time view.
- **Bot access.** `config()` declares `subscribe: [...]` and `publish: #{…}`;
  `ctx.signal(name)` reads, `ctx.publish(name, value)` writes. The one-bar lag
  lives in `SignalBook::visible_at` (a `<`), and cycles are rejected at
  submission by `SignalGraph`.
- **Second venue.** Kraken (`src/plugins/ingress/data_source/kraken.rs`), against the extracted
  `DataSource` port (`src/plugins/ingress/data_source/source.rs`). It stresses the port where
  Coinbase could not: `BTC`↔`XBT`, no 6-hour candle, and errors delivered as
  HTTP 200 with an `error` array. `quant backfill run --venue kraken` reaches it.
- **Third venue.** Binance (`src/plugins/ingress/data_source/binance.rs`, `src/plugins/ingress/data_source/binance_ws.rs`),
  the **first pure `DataSource`** — a data provider with no broker, wired for
  backfill and a live trade feed only. It is keyless and geo-unrestricted: the
  `api.binance.com` order host returns HTTP 451 from restricted regions, but the
  market-data hosts `data-api.binance.vision` (batch klines) and
  `data-stream.binance.vision` (live trades) do not. It offers a 6-hour candle
  like Coinbase, translates `BTC-USD` → `BTCUSDT`, and is reached with
  `quant backfill run --venue binance` and `quant paper --venue binance`. The
  live feed is dispatched by `data_source::stream_trades` (`src/plugins/ingress/data_source/mod.rs`), the
  one place a venue maps to its websocket (Coinbase, Binance; Kraken has none yet).
- **Notifiers** (`src/plugins/egress/notifier/`). `Notifier` routes by `Severity`
  (`src/core/status.rs`), derived from the status code — never string matching.
  `NotificationBus` drops on a full bounded queue rather than blocking the loop.
- **External sources from deploy config.** A TOML file per source
  (`SignalSourceConfig`, `deny_unknown_fields`) declares a generic HTTP feed;
  `HttpSignalSource` polls it on its own task and hands values to a
  `ChannelSignalSource` (`src/plugins/ingress/signal_source/channel.rs`) — the sync/async bridge the
  design calls for, mirroring `coinbase_ws`. `quant serve --signal-source
  <file.toml>` registers the spec, spawns the producer, and the runner ingests
  it each loop. Example: `strategies/signals/funding_rate.toml`.

- **`on_signal`** (`src/script/host.rs`, `src/server/supervisor.rs`). A bot's
  optional `on_signal(ctx, sig)` fires the instant a subscribed signal arrives,
  sizing and risk-gating any target exactly as a bar would — the immediate path,
  which deliberately bypasses the one-bar lag that governs `ctx.signal` in
  `on_bar`.
- **Jobs** (`src/server/jobs/`). A `Job` trait with progress reporting and a
  registry that runs each on its own task; `verify`, `backfill`, `backtest`, and
  `sweep` implemented, reachable at `POST /jobs` / `GET /jobs/:id`. `PARTIAL` is
  distinct from `SUCCEEDED`, so a backfill that could not fill a gap says so. The
  compute jobs (`src/server/jobs/backtest.rs`) drive the same `backtest::run` the
  CLI does — `sweep` grid-searches the built-in strategy's periods and ranks the
  results by Sharpe, one catalogue read and one cost model so only the parameter
  pair varies between rows.
- **Websocket signal source** (`src/plugins/ingress/signal_source/ws.rs`). The push counterpart to
  `HttpSignalSource`: a config-declared `WsSignalSource` holds a socket open,
  optionally sends a subscribe frame, filters by a message discriminator, and
  pulls each value out at a dot path — reusing the one `extract` the HTTP source
  walks. `stream_loop` reconnects with capped backoff and produces onto the same
  channel a `ChannelSignalSource` drains, so the async stream never touches the
  sync decision path. The message parser is pure and fully tested offline, and
  `quant serve --ws-signal-source <file.toml>` registers it exactly as
  `--signal-source` does the HTTP variant. Example:
  `strategies/signals/mark_price.toml`.
- **Backtest runs are recorded.** The `backtest` job writes a `RunArtifact`
  (`src/server/runs.rs`) under `<data_dir>/runs/<id>/` and returns its id, so a
  run submitted over `POST /jobs` is then renderable at the dashboard's
  `GET /runs/:id` — the same artifact shape a paper or live run produces.
- **Webhook signal source** (`src/plugins/ingress/signal_source/webhook.rs`). The third transport:
  values arrive by authenticated `POST /signals/:name` rather than being pulled.
  The handler parses a `{value, ts_event?}` body into a signal value — a wrong
  type or a future `ts_event` is a reported `DATA.BAD_SIGNAL`, not a silent drop,
  since a POST is an explicit push of one figure — and `try_send`s it onto the
  same `ChannelSignalSource` bridge the runner drains, so a full or closed queue
  is a `503` rather than a hung request. `quant serve --webhook-signal
  <file.toml>` registers it. Example: `strategies/signals/tv_alert.toml`.

All three signal transports now exist — the HTTP poller and websocket the engine
pulls, the webhook it receives — and every one lands on the same point-in-time
store, staged through the one-bar lag, so none can smuggle in lookahead.

The second venue defined the real `DataSource` shape — written from two
concrete cases rather than guessed from one — and the third (Binance) confirmed
it, exercising the port's pure-provider path: a data source that is not an
execution venue.

---

### M8 — Dashboard ○
Not started — there is no UI code in the repository. Single-page web UI served as static files by the same axum process. Charts via
[Lightweight Charts](https://www.tradingview.com/lightweight-charts/)
(Apache-2.0): candles, fill markers, position lines, equity, drawdown.

Uses only the public API — no privileged endpoints, no direct database access.
Adds `GET /bars` and `GET /runs/*`.

**Done when:** the *same screen* renders a completed backtest run and a live
session, differing only by run id — and the reconciliation panel shows internal
vs venue position with sync age.

See [ui.md](ui.md).

---

### M9 — Desktop app (Tauri) ○
Not started. The same Lightweight Charts frontend packaged natively. **The app is always a
client; the engine is never inside it** — a trading engine must outlive the
window.

- **Remote mode** — attaches to a `quant-server` on a VPS
- **Local mode** — supervises a bundled `quant` sidecar for research/backtests

Adds native notifications (`RISK.DAILY_LOSS_HALT`, `VENUE.RECONCILE_MISMATCH`,
bot `FAILED`), a system tray with flatten-all always one click away, and OS
keyring backing for `SecretStore`.

**Done when:** closing the window never abandons a position, every app action
has a `quant cmd` equivalent, and the engine runs fully with the app never
installed.

Tauri v2 mobile is a follow-up: monitoring and the kill switch, not bot
authoring.

---

### M10 — Trading Terminal in the desktop app *(later)*
TradingView Trading Terminal hosted inside the Tauri app, implementing
`IBrokerTerminal` against quant's HTTP API — chart-driven discretionary order
entry, which is the one capability Lightweight Charts does not cover.

Cheaper than it looks: the [`Broker` conformance suite](../operate/testing.md#the-broker-conformance-suite)
is already derived from that spec, so the port satisfies the contract before the
adapter is written.

`placeOrder` routes through the `manual` operator bot — allocator, sizer, risk
gate — so the chart is a client of the risk gate, not a direct line to the
exchange. Accepting that the gate can reject a hand-placed order is the design
decision to make consciously.

Gates: Trading Terminal is **licensed** (application required), a datafeed
implementation is needed separately, and it depends on M5 + M8. Sequence it
read-only first — datafeed, then positions/orders/executions — which gives a
live chart with **no new order paths**. `placeOrder` last.

See [ui.md](ui.md#later-trading-terminal-inside-the-tauri-app-m10).

---

### M11 — Model-driven bots (training) ○
Classic ML models fit over catalogue features, saved as versioned artifacts, and
served back into the live loop as signals. No new engine surface — training is a
`train` **job**, the model is a **`ModelStore`** artifact in the Parquet
catalogue, and inference is a **`ModelSignalSource`** a normal bot reads with
`ctx.signal`. The full design, and the four invariants it must not break
(no-lookahead training, deterministic inference, version-pinned results, sandbox
intact), are in **[training.md](training.md)**.

Depends only on what M7 shipped (jobs, the signal port, the DataFusion catalogue),
so it can start any time — but not before the four rails are accepted, since
retrofitting them is how ML-in-trading goes silently wrong.

**Done when:** a `train` job fits a `logistic` model on real BTC features, the
artifact round-trips through `ModelStore` (save → load → identical predictions),
a `ModelSignalSource` drives a bot end-to-end in a backtest, and `verify-parity`
shows that bot makes identical decisions in replay — i.e. inference is
deterministic. Walk-forward evaluation, not in-sample scoring.

## Promotion path

Per strategy, not per milestone:

```mermaid
flowchart TB
    R["<b>1. RESEARCH</b><br/>vectorized sweep → shortlist<br/><i>hypotheses, not findings</i>"]
    B["<b>2. BACKTEST</b><br/>event-driven, real costs, walk-forward"]
    P["<b>3. PAPER</b><br/>live feed, simulated fills"]
    L["<b>4. LIVE SMALL</b><br/>real money, minimum size"]
    S["<b>5. LIVE SCALED</b><br/>size up"]

    R --> B
    B -->|"gate: Sharpe · max DD · PBO"| P
    P -->|"gate: slippage matches backtest?"| L
    L -->|"gate: 30+ days on expectation"| S

    B -.->|fail| R
    P -.->|"diverges → find out why"| B
    L -.->|fail| P
```

Steps 3 and 5 are the ones people skip, and the reason live results surprise
them. Encode the thresholds in config so promotion is a decision the data
makes, not one made while excited about a chart.

## Workflow infrastructure

Not milestones, but what keeps iteration fast as strategy count grows:

- **A run registry.** `quant runs --strategy sma_cross --sort sharpe`. By month
  three you will not remember what you tested; without this you re-test it.
  It is a table over `runs/`, not a system.
- **Config snapshot + git SHA in every run.** Reproducibility is worthless if
  you cannot reconstruct what ran.
- **Automated promotion gates**, so `quant live` refuses a config that has not
  cleared them.
- **One tearsheet format** for every mode, so your eye learns one layout.

## Deferred

Second venue beyond M7, execution algos (TWAP/VWAP), the LLM agent as a
`SignalSource` (never as an order path — the same seam M11 uses for classic
models, see [training.md](training.md)), nng/gRPC transports, WASM bots,
prediction markets, futures/perps.

## Explicitly not doing

- Multi-venue at launch — the second venue defines the trait, so it comes after
  one works
- Sub-millisecond latency — bar-based strategies, ~100ms tolerance
- Distributed anything — one process, one box
- Splitting into many crates before compile time or reuse demands it
