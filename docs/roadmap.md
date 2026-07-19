# Roadmap

> Status: design. See [index.md](index.md).

Deliberately front-loads the end-to-end path. **M1 is the milestone v1 never
reached**, and it comes before any server, plugin registry, or scripting layer.

## Milestones

### M0 — Data
Coinbase REST → Parquet. Idempotent, incremental, gap detection. DataFusion
queries it.

```bash
quant backfill BTC-USD --tf 1h --from 2020-01-01 --to 2024-01-01
quant backfill status
quant backfill verify
```

**Done when:** real BTC candles are on disk, `verify` reports no gaps or bad
OHLC, and a DataFusion query returns them.

---

### M1 — Honest backtest
Event loop, `TestClock`, one **hardcoded Rust** strategy, `SimulatedBroker`,
real fees and slippage, metrics and tearsheet.

**Done when:** results come from real BTC data. Not sample data, not generated
data, not a sine wave. This gate is the entire point of the milestone ordering.

---

### M2 — Rhai
The same backtest, strategy now a script. Proves the host API and `target()`
semantics.

**Done when:** a `.rhai` bot produces identical results to the M1 hardcoded
strategy, and a test asserts the DataFusion UDWF output equals the incremental
indicator output over real bars.

---

### M3 — Risk, sleeves, sizer, log
Allocator, the **sizer** (net → delta → buying power → rounding → deadband →
min-notional), both risk tiers, SQLite event log, snapshots + archival, state
as a projection.

**Done when:** `kill -9` mid-run, restart, and the replayed state matches
exactly what was there before — *and* a snapshot verified against
replay-from-genesis agrees.

---

### M4 — Live feed + paper
Websocket, `LiveClock`, `PaperBroker`, tick→bar aggregation as a **pure
function in the core**, raw tick recording, official-candle reconciliation.

**Done when:** the *same script from M2* runs under `quant paper` unchanged;
`quant compare <paper> <backtest>` shows slippage within tolerance; and
`quant run verify-parity <paper-run>` reports an **identical target sequence**
after replaying the recorded ticks. The last one is the gate — outcome
similarity is not decision equality.

---

### M5 — Server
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

---

### M6 — Live
Coinbase broker (HMAC), reconciliation on startup, all gates in place.

**Done when:** one real order executes at minimum size, reconciliation matches
the venue, and `quant compare <live> <backtest>` runs.

---

### M7 — Signals & plugins
`SignalSource`, signal history recording, a second venue, notifiers.

The second venue is what defines the real `DataSource` trait shape — written
from two concrete cases rather than guessed from one.

---

### M8 — Dashboard
Single-page web UI served as static files by the same axum process. Charts via
[Lightweight Charts](https://www.tradingview.com/lightweight-charts/)
(Apache-2.0): candles, fill markers, position lines, equity, drawdown.

Uses only the public API — no privileged endpoints, no direct database access.
Adds `GET /bars` and `GET /runs/*`.

**Done when:** the *same screen* renders a completed backtest run and a live
session, differing only by run id — and the reconciliation panel shows internal
vs venue position with sync age.

See [ui.md](ui.md).

---

### M9 — Desktop app (Tauri)
The same Lightweight Charts frontend packaged natively. **The app is always a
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

Cheaper than it looks: the [`Broker` conformance suite](testing.md#the-broker-conformance-suite)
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
`SignalSource` (never as an order path), nng/gRPC transports, WASM
bots, prediction markets, futures/perps.

## Explicitly not doing

- Multi-venue at launch — the second venue defines the trait, so it comes after
  one works
- Sub-millisecond latency — bar-based strategies, ~100ms tolerance
- Distributed anything — one process, one box
- Splitting into many crates before compile time or reuse demands it
