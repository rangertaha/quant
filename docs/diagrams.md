# Diagrams

A focused set instead of one dense picture — start at the top, zoom into whichever
part you care about. All are hand-written SVG (diff-friendly, render anywhere).

## System overview — [architecture.svg](architecture.svg)
The whole platform as layered bands: interfaces → intelligence (plans only) →
orchestration → the two engines → plug-in logic → integration/storage → MCP
providers → real venues, with `quant-core`/`quant-config` as the foundation rail.
Start here.

![system architecture](architecture.svg)

## The trading loop & modes — [execution-models.svg](execution-models.svg)
The one loop (data → strategy → engine → broker) and the four ways it runs:
backtest, forward (paper), live, and the streaming graph — all converging on the
same `quant-core` traits. See also [HOWTO.md](HOWTO.md).

![execution models](execution-models.svg)

## MCP backbone — [mcp-backbone.svg](mcp-backbone.svg)
How the engine *and* the agent reach every venue through one typed integration
layer: the `quant-mcp` client spawns the `mcp-*` servers (separate processes,
structured JSON-RPC) and maps their tools onto `quant-core` traits.

![mcp backbone](mcp-backbone.svg)

## Execution engines — [orchestration.svg](orchestration.svg)
The two LLM-free engines side by side: the batch **`quant-dag`** (Terraform-style
plan/apply over a task graph) and the **`quant-stream`** operator graph (live
hot-swap via the control plane), both backed by SurrealDB.

![orchestration](orchestration.svg)

## Agent decision flow — [agent-flow.svg](agent-flow.svg)
How a proposal becomes (or doesn't become) an order: gather context → `LlmProvider`
(heuristic/ollama/claude/llama) → `TradeProposal` → the deterministic `quant-engine`
risk gate → accept/reject, every step audited.

![agent flow](agent-flow.svg)

---
Regenerate a PNG preview with `rsvg-convert -w 1000 docs/<name>.svg -o out.png`.
