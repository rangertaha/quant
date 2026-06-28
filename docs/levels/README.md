# Telescoping documentation

Zoom from the whole system down to a single function. Each level links to the
next — pick your altitude.

```
   Level 0  SYSTEM      the whole platform .............. docs/ARCHITECTURE.md  (+ architecture.svg)
                                                          docs/DESIGN.md (plain language)
   Level 1  LAYER       a band of related crates ........ docs/levels/<layer>.md   (you are here)
   Level 2  CRATE       one crate's public API .......... crates/<crate>/src/lib.rs   //! header
   Level 3  MODULE/FN   the implementation .............. cargo doc -p <crate> --open
```

## Level 0 — System
- **[ARCHITECTURE.md](../ARCHITECTURE.md)** — crate map, execution models, verified flows.
- **[architecture.svg](../architecture.svg)** — the 24-crate diagram.
- **[execution-models.svg](../execution-models.svg)** — the four ways code runs.
- **[DESIGN.md](../DESIGN.md)** — plain-language intro to every part.

## Level 1 — Layers
Data flows top → bottom; the LLM only plans.

| Layer | Crates | Doc |
|---|---|---|
| **Interfaces** | quant-cli · quant-api · quant-bus | [interfaces.md](interfaces.md) |
| **Intelligence** | quant-agent · quant-llm | [intelligence.md](intelligence.md) |
| **Orchestration** | quant-dag · quant-stream · quant-orchestrator · quant-handlers · quant-operators | [orchestration.md](orchestration.md) |
| **Compute / logic** | quant-strategy · quant-ta · quant-script · quant-engine · quant-backtest | [compute.md](compute.md) |
| **Integration** | quant-mcp · mcp-* · quant-data | [integration.md](integration.md) |
| **Storage** | quant-store | [storage.md](storage.md) |
| **Foundation** | quant-core · quant-config | [foundation.md](foundation.md) |

## Level 2 — Crates
Every crate's `src/lib.rs` (or `main.rs`) opens with a `//!` header explaining
what it is **and what it teaches** (this project doubles as a Rust tour). That
header is the canonical crate-level doc.

## Level 3 — Modules / functions
```bash
cargo doc --workspace --no-deps --open   # rendered API docs, all levels
```
