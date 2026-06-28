# Layer · Orchestration

[↑ system](../ARCHITECTURE.md) · [telescope index](README.md)

> Two deterministic engines (no LLM at runtime) and the dispatcher between them.

📊 Diagram: [orchestration.svg](../orchestration.svg) — batch DAG vs streaming graph.

## Where it sits
```
   GraphSpec ──► quant-orchestrator ──┬─ Batch ─► quant-dag   (+ quant-handlers tasks)
                  (concurrency, cron)  └─ Stream ─► quant-stream (+ quant-operators)
```

## Crates
| Crate | Role | Key public API |
|---|---|---|
| **quant-dag** [src](../../crates/quant-dag/src/lib.rs) | **Batch** engine: a `TaskGraph` run in topological order (Kahn's), fail-fast + per-node override, audit via `RunRecorder`, optional cron. | `TaskGraph`, `TaskHandler`, `Executor`, `RunRecorder`, `FailurePolicy` |
| **quant-stream** [src](../../crates/quant-stream/src/lib.rs) | **Streaming** engine: long-lived operators wired by channels; drop-based shutdown; **live hot-swap** control plane. | `Operator`, `OperatorControl`, `Topology`, `StreamRuntime`, `RunningGraph::apply`, `diff` |
| **quant-orchestrator** [src](../../crates/quant-orchestrator/src/lib.rs) | Dispatch a `GraphSpec` to the right engine; run many concurrently (semaphore). | `Orchestrator`, `GraphSpec`, `GraphBody`, `Outcome` |
| **quant-handlers** [src](../../crates/quant-handlers/src/lib.rs) | Real DAG task handlers wired to store + data. | `register_builtins` (`backfill`, `backtest`) |
| **quant-operators** [src](../../crates/quant-operators/src/lib.rs) | Production stream operators + registry. | `OperatorRegistry`, `build_trading_graph`, `Source/Strategy/PaperSink` operators |

## Terraform analogy (batch)
MCP servers ≈ providers; a `TaskGraph` ≈ HCL config; `plan` previews; `run` =
apply; SurrealDB = state. The **LLM authors the graph; execution is pure Rust.**

## Hot-swap (stream)
`diff` computes add/remove/update-in-place/replace; `RunningGraph::apply` pushes
`UpdateParams` (state-preserving) and `Shutdown` to live operators.

## Data in / out
- **in:** `GraphSpec` / `Topology` (from agent or config).
- **out:** `RunOutcome` (batch) or update actions (stream) + run events.

## Zoom in
`cargo doc -p quant-dag -p quant-stream -p quant-orchestrator -p quant-handlers -p quant-operators --open`.
