# quant — documentation

- **[DESIGN.md](DESIGN.md)** — how the whole system works, explained simply (start here).
- **[HOWTO.md](HOWTO.md)** — how the bot works + adding & **mixing** strategies (with code).
- **[ARCHITECTURE.md](ARCHITECTURE.md)** — technical recap: crate map, execution models, verified flows.
- **[levels/](levels/README.md)** — **telescoping docs**: System → Layer → Crate → Module.
- **[diagrams.md](diagrams.md)** — the diagram gallery: system overview, trade loop, MCP backbone, engines, agent flow.
- **Project plan & milestones** — see the plan referenced from the top-level `README.md`.

## Quick map

- **Frontends:** `quant-cli` (terminal), `quant-api` (HTTP under `/api`, live SSE at `/api/events`).
- **Thinker:** `quant-agent` (+ `quant-llm`, offline Llama) — plans only, never trades.
- **Engines:** `quant-dag` (batch) and `quant-stream` (streaming), behind `quant-orchestrator`.
- **Logic:** `quant-strategy`, `quant-ta` (yata), `quant-script` (Lua), `quant-engine` (risk).
- **World & memory:** `quant-mcp` (+ `mcp-*` providers), `quant-store` (embedded SurrealDB).
- **Foundation:** `quant-core`, `quant-config`.
