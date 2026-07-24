# Completion plan — from here to done

> **Status: active roadmap (2026-07-23).** "Done" means: the dataflow engine
> ([dataflow-engine/plan.md](dataflow-engine/plan.md)) IS the system — trading
> paper end-to-end from database records, operable from a UI, with real-money
> execution behind the operator's explicit arm. Money stays gated throughout;
> the assistant never arms or trades.

## Phase 1 — Converge & consolidate *(short; in progress)*

The engine is feature-complete for the no-money scope, fresh off an 11-fix
adversarial hunt (`0c18602`).

- Repeat the adversarial pass over the fixed code until a full pass surfaces
  nothing real.
- Refactor cleanup: extract the duplicated round-processing in
  `Runtime::run_to_completion` (main loop vs post-shutdown), factor the
  watcher's three reconcile phases, tidy seams.
- **Exit:** a clean hunt + no known debt in `src/dataflow/`.

## Phase 2 — The control surface

The DB drives everything; this makes editing it a product instead of raw
records.

- Entity DB **stage 2**: RBAC-gated `/entity/*` HTTP API (types, records,
  relationships) on the existing auth + 2FA.
- Entity DB **stage 3**: the auto-generated CRUD UI from schemas — which
  doubles as the dataflow **plugin config UI** for free (plugin schemas are the
  same meta-schema). Wiring a strategy or feed becomes filling in a form.
- **Exit:** define, wire, enable/disable and live-edit the running DAG entirely
  from the UI.

## Phase 3 — Stage E: the cutover

Migrate real workloads onto the engine; retire the old spine one path at a
time. Starts with a design doc for operator sign-off.

1. `quant paper` runs on the engine (live_feed → strategy → risk →
   paper broker); legacy runner kept as fallback.
2. `serve` hosts the engine runtime + watcher.
3. Parity-check old vs new on identical recordings; retire the legacy loop.

- **Exit:** one engine, one code path, old spine deleted.

## Phase 4 — The money boundary *(operator-gated; independent after Phase 1)*

Everything is built and gated (`LIVE.SANDBOX_VALIDATION_REQUIRED`); completion
is procedural.

- Assistant: write the **operator runbook** — sandbox-validate a signed order,
  confirm `chainId`/`verifyingContract` against Polymarket's authoritative
  spec, set the env names, arm.
- **Operator only:** execute it — validate → wire the POST (post-validation) →
  `quant bot live --i_understand_real_money`.
- **Exit:** real orders flow only after the operator's explicit act.

## Phase 5 — Hardening & polish *(interleaved/trailing)*

In rough priority: gross-exposure cap · serve DoS limits · Kraken CRC32 book
checksum · latency side-snapshot + InfluxDB exporter node · WASM plugin tier
(optional) · desktop-app integration of the CRUD UI.

## Sequencing

```
1 Converge ──▶ 2 Control surface ──▶ 3 Cutover ──▶ done (paper, complete system)
                                          │
                4 Money boundary (operator-gated, any time after 1)
                5 Hardening (interleaved)
```
