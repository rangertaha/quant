# quant — Architecture

Technical recap of the system as built: **24 crates, ~7k lines of Rust, 52 tests**,
clippy-clean and formatted. For a plain-language intro see
[DESIGN.md](DESIGN.md); for the high-level picture see
[architecture.svg](architecture.svg).

## 1. Principles

- **The LLM plans; deterministic engines execute.** The agent only *proposes*
  trades or *composes* graphs; plain Rust (engine, risk, brokers) does the work.
  The LLM is never in a runtime hot path.
- **One trait set, many implementations.** The same `Strategy` and `Broker` code
  runs under backtest, paper, live, and the streaming graph — only what sits
  behind the trait changes. This is *parity by construction*.
- **Pluggability via registries.** Strategies, indicators, LLM providers, DAG
  handlers, and stream operators are all chosen by name from a registry, so new
  behavior is added without touching the core.
- **Safe by default.** Live trading is gated behind four independent switches and
  defaults to a dry-run.
- **Single binary, embedded where possible.** Embedded SurrealDB, vendored Lua,
  optional embedded GGUF Llama; external processes only where unavoidable
  (MCP provider subprocesses, a NATS/RobustMQ broker, an Ollama server).

## 2. Crate map (by layer)

| Layer | Crates | Role |
|---|---|---|
| **Foundation** | `quant-core`, `quant-config` | Shared types + mode-parity traits (`MarketData`, `MarketStream`, `Broker`, `Strategy`, `DataStore`); layered config (`/etc` → user dir → `-c`). |
| **Storage** | `quant-store` | Embedded SurrealDB (SurrealKV); candle persistence + `DataStore` + audit. |
| **Integration** | `quant-mcp`, `mcp-coinbase`, `mcp-kalshi`, `mcp-polymarket`, `mcp-massive`, `quant-data` | MCP client + venue servers (typed tools); Coinbase REST + websocket + signed broker. |
| **Compute / logic** | `quant-strategy`, `quant-ta`, `quant-script`, `quant-engine`, `quant-backtest` | Strategies; TA indicators (yata); embedded Lua; risk/sizing/routing + `PaperBroker`; long/short backtester. |
| **Orchestration** | `quant-dag`, `quant-stream`, `quant-orchestrator`, `quant-handlers`, `quant-operators` | Batch DAG (Terraform-style); streaming operator graph (hot-swap); dispatcher; real DAG handlers; production stream operators. |
| **Intelligence** | `quant-llm`, `quant-agent` | Pluggable LLM (heuristic / Ollama / embedded GGUF); propose-only reasoning agent. |
| **Interfaces** | `quant-api`, `quant-bus`, `quant-cli` | HTTP+SSE API; NATS request-reply + event pub/sub; the `quant` binary. |

## 3. The trait spine (`quant-core`)

```
MarketData   :: async candles(symbol, timeframe, range) -> Vec<Candle>
MarketStream :: async subscribe(symbol)               -> Stream<MarketEvent>
Broker       :: async place(OrderRequest) / cancel / positions
Strategy     :: on_event(ctx, &MarketEvent)            -> Vec<Signal>
DataStore    :: async put / get / query               (in-process plugin persistence)
```

`OrderRequest.size` is an explicit `OrderSize::{ Base, Quote }` — *base units vs
quote notional* are never confused (the engine emits quote-notional; brokers
convert at price). Implementations: `quant-store` (MarketData), `quant-data`
(MarketStream + Broker), `quant-mcp` (MarketData over MCP), `quant-engine`
(PaperBroker), `quant-data::CoinbaseBroker` (live, gated).

## 4. Execution models

Four ways the same strategy/broker code runs:

1. **Backtest** (`quant-backtest`) — replay candles → signed target-position model
   (long/short, `position_fraction`, fees, slippage) → P&L, Sharpe, max drawdown,
   win rate.
2. **Forward / live loops** (CLI) — live websocket ticks → `CandleAggregator` →
   strategy → `PaperBroker` (paper) or gated `CoinbaseBroker` (live).
3. **Batch DAG** (`quant-dag`) — Terraform-style: a `TaskGraph` of typed handlers
   (`backfill`, `backtest`) executed in topological order (Kahn's), per-graph
   fail-fast + per-node override, audit via `RunRecorder`, optional cron, runs
   many graphs concurrently behind a semaphore (`quant-orchestrator`).
4. **Streaming operator graph** (`quant-stream`) — long-lived operators as `tokio`
   tasks wired by `mpsc` channels; drop-based shutdown; a **control plane** for
   **live hot-swap** (in-place param updates preserve operator state; removes via
   `Shutdown`). Built from a `Topology` by `quant-operators::OperatorRegistry`.

The LLM agent emits either a batch `GraphSpec` or a streaming `Topology` (JSON) —
both run with no further code.

## 5. Integration

- **MCP** (`rmcp`): `mcp-coinbase` is a real server exposing a typed `get_candles`
  tool (structured in/out); `quant-mcp` spawns it over stdio and exposes a typed
  `MarketData` adapter. `quant ingest --via-mcp` runs through it.
- **NATS** (`quant-bus`, `async-nats`) — the substrate RobustMQ's `mq9` rides on:
  request-reply (`quant agent-serve` / `quant ask`) **and** pub/sub (run events
  bridged onto `quant.events`, consumed by `quant events`).
- **HTTP+SSE** (`quant-api`, `axum`) under `/api`: health/strategies/indicators,
  `POST /api/graphs` runs a spec on the orchestrator, `GET /api/events` streams
  live run events (an `ApiRecorder` bridges the DAG audit hook → SSE → NATS).

## 6. Intelligence

The agent (`quant-agent`) is **propose-only**: market context (indicators) →
`LlmProvider` → structured `{side, confidence, rationale}` → sized into a
`TradeProposal` → deterministic `quant_engine::evaluate` risk gate → routed or
rejected, persisted for audit. Sizing and accept/reject are never the LLM's job.

LLM backends (`quant-llm`, behind one trait):
- **heuristic** — deterministic, offline, no model (default; makes the whole loop
  testable);
- **ollama** — a real local Llama via the Ollama HTTP server;
- **llama** — embedded GGUF via `llama-cpp-2` (build `--features llama`,
  `QUANT_LLAMA_MODEL`).

## 7. Safety (live trading)

A real order requires **all four**: `risk.kill_switch = false` (default true),
`live.enabled = true` (default false), `live.dry_run = false` (default true), and
credentials present (from env). Plus: per-order notional caps, HMAC-signed
requests, a dry-run reconciliation, and the engine's `evaluate` gate on every
proposal. Default `quant live` refuses loudly and sends nothing.

## 8. CLI reference (`quant`)

```
config | strategies | indicators        # introspection
ingest [--via-mcp]                       # backfill candles (REST or MCP) -> SurrealDB
backtest [--fraction f] [--short]        # long/short backtest with metrics
forward                                  # paper-trade on the live websocket
live                                     # gated live trading (dry-run default)
agent --symbol | agent-serve | ask       # reason / serve over NATS / request
events                                   # watch run events over NATS
stream                                   # live ticks + incremental TA
graph [--topology f.json]                # run a streaming operator graph
serve                                    # HTTP API + SSE + NATS event bridge
```

## 9. Verified end-to-end (against live Coinbase / local brokers)

- `ingest` → **350 real candles** into SurrealDB (direct and via MCP).
- `backtest` → real metrics; long-only vs long/short compared.
- `stream` → live websocket ticks with incremental RSI.
- `graph` → `source → strategy → paper sink` on live data (and from a JSON topology).
- `serve` + `POST /api/graphs` → run streamed over **SSE and NATS**.
- `agent-serve` + `ask` → agent request-reply **over NATS**.
- DAG `backfill → backtest` → streamed task events with the backtest report.
- Hot-swap, embedded-Llama build, signing, risk gates — covered by unit tests.

## 10. Known limitations / future

- Streaming **structural** hot-swap (add/rewire while running) needs a central
  router; only in-place updates + removes are live today.
- `PaperBroker`/forward/live sizing is simpler than the backtester (no shorting).
- Kalshi/Polymarket/Massive MCP servers are scaffolds; Coinbase is the proven venue.
- Live order placement is implemented + gated but never exercised (no creds).
- Embedded GGUF inference is compile-verified, not run (no bundled model).
- `mq9`'s richer agent registry/mailbox await RobustMQ maturity; we ride plain NATS.

## 11. Build / test / run

```bash
cargo build                 # default (light) build
cargo test                  # 52 tests
cargo clippy --workspace --all-targets
cargo build --features llama -p quant-cli   # embedded GGUF Llama backend
```
