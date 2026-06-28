# Layer · Interfaces

[↑ system](../ARCHITECTURE.md) · [telescope index](README.md)

> How you (and other apps) drive the system: terminal, HTTP, and messaging.

## Where it sits
```
   you ─► quant-cli ─┐
   web ─► quant-api  ─┼─► orchestrator / agent / engines
   svc ─► quant-bus  ─┘        │ run events ─► SSE  (/api/events)
                               └ run events ─► NATS (quant.events)
```

## Crates
| Crate | Role | Key public API |
|---|---|---|
| **quant-cli** [src](../../crates/quant-cli/src/main.rs) | The `quant` binary; wires every crate behind subcommands. | `config`, `strategies`, `indicators`, `ingest`, `backtest`, `forward`, `live`, `agent`, `agent-serve`, `ask`, `events`, `stream`, `graph`, `serve` |
| **quant-api** [src](../../crates/quant-api/src/lib.rs) | `axum` HTTP API under `/api` + SSE event stream; the server composition root. | `serve`, `build_state`, `router`, `EventBus`, `ApiRecorder`, `GraphEvent` |
| **quant-bus** [src](../../crates/quant-bus/src/lib.rs) | NATS transport: request-reply (agent) + pub/sub (events) — the `mq9` substrate. | `MessageTransport`, `NatsTransport::{request, serve, publish, subscribe}` |

## Endpoints (`/api`)
`GET /api/health · /version · /strategies · /indicators` · `POST /api/graphs`
(runs a spec on the orchestrator) · `GET /api/events` (SSE). The `ApiRecorder`
bridges the DAG audit hook → `EventBus` → **both** SSE and NATS.

## Messaging (NATS)
`quant agent-serve` registers the agent on `quant.agent.propose`; `quant ask`
is the request-reply client; `quant events` watches `quant.events`. Point the
broker URL at RobustMQ to ride `mq9`.

## Data in / out
- **in:** CLI args, HTTP requests, NATS requests.
- **out:** printed results, JSON responses, SSE/NATS event streams.

## Zoom in
`cargo doc -p quant-api -p quant-bus --open`; the CLI is `quant-cli/src/main.rs`.
