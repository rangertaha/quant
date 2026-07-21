# Quality — performance budgets & resilience

Terminals live or die on feel under load. This file sets the **numeric
budgets** the components must meet and the **resilience contract** every
surface inherits — both enforced by the suites in [testing.md](testing.md).

![Performance and resilience](quality.svg)

## Performance budgets

| Path | Budget | Mechanism |
|---|---|---|
| Chart pan/zoom | 60 fps sustained | lightweight-charts native; overlay layers only repaint on `dirty` |
| Overlay redraw (drawings + trade lines) | < 8 ms typical frame | per-layer dirty flags; static layers cached to offscreen canvas; hit-test on spatial index, not linear scan, past ~200 objects |
| Quote tick → painted cell | < 100 ms | SSE applied in rAF-coalesced batches; `<DataTable>` cell-level memo; no per-tick React re-render of whole tables |
| Table scroll (blotters, watchlist, catalogue) | 60 fps at 10k rows | TanStack Virtual always-on past ~100 rows |
| Dashboard query (`POST /query`) | p95 < 500 ms | server-enforced row/time limits; `useQuery` refresh ≥ 1 s, dedup identical specs |
| Cold boot to first candle | < 1.5 s | lazy-load apps/dialogs/Storybook-only deps; critical path = shell + chart + first `useBars` |
| Detached window open | < 500 ms to content | `PanelHost` route skips shell chrome; theme read synchronously from `AppConfig` (no flash) |

SSE fan-out rule: one `useEventStream` connection per window, topic-filtered
(backend-contract); every consumer subscribes in-process. `BroadcastChannel`
messages are throttled leading+trailing — sync feel without cross-window storms.

## Resilience contract

- **Reconnect** — SSE auto-reconnects with exponential backoff + jitter; on
  reconnect every hook **re-snapshots over HTTP then resumes streaming**
  (possible because snapshot and stream share payload shapes — the
  backend-contract rule exists for this).
- **Connection status** — `useServerHealth` (polls `/health`, watches stream
  liveness) drives a shell status chip + per-panel stale badges; broker
  connection state (08 `connectionStatus`) rides the same UI.
- **Panel isolation** — every `<PanelFrame>`/`<VizPanel>`/app mounts inside an
  **error boundary**: a crashing panel renders a retry card, never takes the
  shell down. Detached windows likewise; a dead window reports back over the
  lifecycle channel.
- **Stale data honesty** — delayed/end-of-day feeds (symbology `delay`,
  `data_status`) and last-known-before-disconnect values are *labeled*, per
  the real-data principle; no silently frozen numbers.
- **Teardown** — every hook/layer/window unsubscribes on unmount (TV's own
  memory guidance, 01-widget); meta-test: mount+unmount every registry entry
  leaks no listeners.

**Done when:** budgets are asserted where automatable (Playwright traces for
fps paths, vitest timers for batching), the reconnect path passes the fake-SSE
kill test, and a thrown render in any registered panel leaves the shell alive.
