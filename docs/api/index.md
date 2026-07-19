# Control plane

> **Status: mixed.** Implemented routes: `GET /bots`, `GET /account`,
> `POST /commands`, `GET|POST /jobs`, `GET /jobs/{id}`, `POST /signals/{name}`,
> `GET|POST /secrets`, `DELETE /secrets/{name}`, `POST /secrets/{name}/test`,
> `GET /health`, plus the M8 dashboard reads `GET /`, `GET /runs`,
> `GET /runs/{id}`, `GET /bars` — with token auth on mutations and a refusal to
> bind `0.0.0.0` without TLS. Jobs (M7) run `backfill`, `verify`, `backtest`, and
> `sweep` on their own tasks with progress, and report `PARTIAL` distinctly from
> `SUCCEEDED`. **Not implemented:** `POST /bots` (bots load only from `--bot` at
> startup). See [index.md](index.md).

HTTP via [axum](https://github.com/tokio-rs/axum). Reads are REST; mutations are
commands.

Transport is a plugin (`ControlTransport`) over a transport-agnostic envelope,
so nng, gRPC, or a Unix socket can be added later without touching handlers.
HTTP is the default because a monitoring UI eventually needs it, `curl` matters
most when something is wrong, it is pure Rust with no C toolchain, and the
control plane is low-throughput — the hot path never touches a socket.

## Contents

- [Routes](routes.md) — the HTTP route surface, plus jobs, signals, venue
  reconciliation, and the CLI mapping.
- [Commands](commands.md) — the `/commands` envelope, selectors, per-item
  responses, `flatten` as a durable goal, and manual trading.
- [Plugin configuration](plugins.md) — schema-driven settings and secret fields.
