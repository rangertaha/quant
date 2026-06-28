# quant

[![CI](https://github.com/Rangertaha/quant/actions/workflows/ci.yml/badge.svg)](https://github.com/Rangertaha/quant/actions/workflows/ci.yml)

> An AI-driven quantitative trading system in Rust: data analysis, backtesting,
> strategy development, forward (paper) testing, and live trading.

An AI assistant **plans**; two deterministic engines **execute** the plan. The
AI is never in the trading hot path. Every market is reached through **MCP
servers** (typed, structured in/out), data lives in an **embedded SurrealDB**,
and the whole thing is a single Rust workspace.

New here? Read **[docs/DESIGN.md](docs/DESIGN.md)** (plain language) and
**[docs/HOWTO.md](docs/HOWTO.md)** (how the bot works + adding/mixing strategies).
For the technical recap see **[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)**, for
level-by-level docs see **[docs/levels/](docs/levels/README.md)**, and for the full
**[diagram gallery](docs/diagrams.md)** (system, trade loop, MCP backbone, engines,
agent flow).

![architecture](docs/architecture.svg)

## What's inside

A Cargo workspace of small, focused crates (`crates/`):

- **quant-core** — shared types + the mode-parity traits (`MarketData`, `MarketStream`, `Broker`, `Strategy`, `DataStore`).
- **quant-config** — layered config: `/etc/quant/` → user config dir → `-c FILE`, with SurrealDB, MCP, LLM, risk, and API sections.
- **quant-store** — embedded SurrealDB persistence (in-process, no server); stores/queries real candles.
- **quant-data** — venue integration: Coinbase REST client (candles), **websocket `MarketStream`** (live ticks), and a gated `CoinbaseBroker` (HMAC-signed, dry-run by default).
- **quant-handlers** — real DAG task handlers (`backfill`, `backtest`) wired to the store.
- **quant-mcp** — MCP **client** (`rmcp`): spawns venue servers over stdio and exposes a typed `MarketData` adapter. `quant ingest --via-mcp` runs through it.
- **mcp-coinbase** — real `rmcp` **server** with a typed `get_candles` tool (structured in/out). kalshi/polymarket/massive are scaffolds.
- **quant-dag** — batch orchestrator (Terraform-style plan/apply; topological execution, cron, audit).
- **quant-stream** — streaming runtime: spawns a graph of long-lived operators wired by channels (drop-based shutdown), with a **control plane** for **live hot-swap** — `diff` + `apply` push in-place param updates (state-preserving) and removes to a running graph.
- **quant-operators** — production stream operators (websocket **source** → **strategy** → paper **sink**) + an **`OperatorRegistry`** so a `Topology` JSON (config/agent-composed) builds a live graph by name; `quant graph [--topology f.json]`.
- **quant-orchestrator** — one entry point that dispatches a `GraphSpec` to the right engine and runs **many graphs concurrently**.
- **quant-strategy** — `Strategy` implementations + registry (SMA-cross).
- **quant-ta** — technical-analysis indicators (the `yata` catalog) behind one incremental trait.
- **quant-script** — embedded **Lua** scripting (write strategies without recompiling).
- **quant-engine** — deterministic risk checks, sizing, routing (the kill switch); includes a `PaperBroker` for forward testing.
- **quant-llm** — pluggable `LlmProvider`: deterministic offline **heuristic** (default), **Ollama** local-Llama, **Claude** (Anthropic cloud Messages API; key from `$ANTHROPIC_API_KEY`), and an **embedded GGUF Llama** backend via `llama-cpp-2` (build `--features llama`, set `QUANT_LLAMA_MODEL`).
- **quant-agent** — gathers market context, asks the LLM for a structured view, **proposes** a risk-checked trade (never trades directly).
- **quant-api** — HTTP API (axum) under `/api`, with a `/api/events` SSE stream for a real-time monitoring UI.
- **quant-bus** — messaging transport (NATS / RobustMQ-`mq9` substrate): request-reply (agent service) **and** pub/sub (run events streamed for monitoring UIs).
- **quant-cli** — the `quant` binary.

## Getting started

### Prerequisites
- [Rust](https://www.rust-lang.org/tools/install) (stable). A C compiler is
  needed once for vendored Lua (`quant-script`).

### Build, test, run
```bash
cargo build
cargo test

quant strategies          # list strategies
quant indicators          # list TA indicators (incl. yata's EMA/WMA)
quant ingest --symbol BTC-USD   # backfill real Coinbase candles into SurrealDB
quant backtest            # backtest sma-cross on sample data (works offline)
quant forward --iterations 5    # paper-trade a strategy on the live feed
quant agent --symbol BTC-USD    # agent reasons -> proposes a risk-checked trade
quant stream --symbol BTC-USD   # live websocket ticks + incremental RSI per tick
quant graph --symbol BTC-USD    # live streaming operator graph: source->strategy->paper sink
quant live --iterations 5       # gated live trading (defaults to safe dry-run)

# Agent over messaging (needs a NATS-compatible broker, e.g. nats-server or RobustMQ):
quant agent-serve               # run the agent as a NATS request-reply service
quant ask --symbol BTC-USD      # ask the running agent service over NATS
quant events                    # watch run events over NATS (monitoring-UI consumer)
quant config              # show resolved configuration
quant serve               # start the HTTP API (http://127.0.0.1:8088/api ; live SSE at /api/events)
quant agent --prompt "…"  # ask the agent (full reasoning at M4)
```
(Run via `cargo run -p quant-cli -- <args>` or the built `./target/debug/quant`.)

## Development

```bash
cargo fmt        # format
cargo clippy     # lint
cargo test       # tests
```

Each crate's `src/lib.rs` opens with a comment on **what it teaches** — this
project doubles as a guided tour of Rust.

## Planning

See the project plan referenced in this repo for milestones (M0 scaffold → M6
docs). Live trading is **off by default** (`risk.kill_switch = true`).

## License

MIT OR Apache-2.0.
