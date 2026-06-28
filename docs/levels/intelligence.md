# Layer · Intelligence

[↑ system](../ARCHITECTURE.md) · [telescope index](README.md)

> The LLM that **plans** — and never trades. Propose-only by construction.

📊 Diagram: [agent-flow.svg](../agent-flow.svg) — propose → deterministic risk gate.

## Where it sits
```
   candles ─► indicators ─► prompt+context ─► LLM ─► {side, confidence, rationale}
                                                       │  size + build TradeProposal
                                                       ▼
                                          quant-engine::evaluate ─► Decision (route/reject)
```

## Crates
| Crate | Role | Key public API |
|---|---|---|
| **quant-agent** [src](../../crates/quant-agent/src/lib.rs) | Gathers context, asks the LLM for a structured view, sizes it, runs the deterministic risk gate. | `Agent::propose(symbol, candles, limits)`, `Agent::answer`, `AgentInput`, `ProposalOutcome` |
| **quant-llm** [src](../../crates/quant-llm/src/lib.rs) | Pluggable `LlmProvider` + registry. | `LlmProvider`, `Registry`; providers: `heuristic` (default), `ollama`, `llama` (GGUF, `--features llama`), `echo` |

## Why propose-only
The LLM decides **direction + conviction + rationale** only. Sizing and the final
accept/reject are deterministic Rust (`quant-engine::evaluate`), so the creative
part is structurally kept away from the dangerous part. Output is JSON-parsed
defensively (tolerates chatty models).

## Backends (one trait)
- **heuristic** — deterministic, offline, no model (default; makes the loop testable).
- **ollama** — a real local Llama via the Ollama HTTP server.
- **llama** — embedded GGUF via `llama-cpp-2` (single binary; `QUANT_LLAMA_MODEL`).

## Data in / out
- **in:** symbol + recent candles (or a prompt).
- **out:** `TradeProposal` + risk `Decision` (persisted for audit), or a text answer.

## Zoom in
`cargo doc -p quant-agent -p quant-llm --open`.
