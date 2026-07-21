# Testing — per-layer strategy

The `ui/` tree currently ships with **zero tests** (oxlint + tsc only) — a
known backlog item this plan closes. The layered architecture makes the
strategy mechanical: **each layer has one dominant test kind**, and registries
make completeness *checkable* — a registry entry that lacks its counterpart
fails a meta-test, not a code review.

![Testing pyramid](testing.svg)

Tooling ([tech-stack.md](tech-stack.md)): **vitest** + **@testing-library/
react** + **msw** (HTTP mock) + a fake `EventSource`/`BroadcastChannel` +
**Playwright** (visual + e2e) + **Storybook** stories as fixtures.

## By layer

| Layer | Test kind | What's asserted |
|---|---|---|
| L0 hooks | integration vs **msw** + fake SSE | hydrate-from-HTTP then live-from-SSE with identical shapes (the backend-contract rule); reconnect resnapshots; `noData` vs empty handling |
| L1 stores | pure unit (zustand vanilla) | contract methods (`IWatchListApi`-shape…), persistence round-trip, `commandStack` undo/redo laws (`undo∘do = id`), broadcast middleware fan-out via fake `BroadcastChannel` |
| L2 registries | **meta-tests (invariants)** | unique ids; every `drawTool` has a render + hit-test case; every `indicator` has compute + golden vector; every `chartType` transform emits monotonic time; every `command` id resolves; every `viz` renders its sample config; zod schemas parse every registry `Def` |
| L3 primitives | RTL + Storybook stories + Playwright **visual regression** | `<SchemaForm>` renders all 9 input types + styleSchema blocks; `<DataTable>` sort/tree/virtual window; stories are the screenshot corpus, light **and** dark theme |
| L4/L5 | thin — covered by e2e | surfaces are glue; don't unit-test glue |

## Domain suites (the high-value ones)

- **Indicator golden vectors** — every `compute()` checked against fixture
  outputs from a reference implementation (TA-Lib/pandas-ta generated once,
  committed under `ui/test/golden/indicators/`). Adding one of the 82
  remaining indicators = compute + one golden file; the meta-test enforces it.
- **Drawing geometry properties** — property-based (fast-check): hit-test hits
  a point on the geometry, misses far points; drag-move then drag-back is
  identity; anchor edits preserve invariants (fib levels sorted, channel
  parallel); serialize→deserialize round-trips.
- **LayoutDoc/DashboardDoc migrations** — frozen fixtures per schema version
  `v`; migration chain always reaches head (already specced in 07; the suite
  lives here).
- **Datafeed contract suite** — runs the 10 rules from
  [backend-contract.md](backend-contract.md) against a **real `quant serve`**
  with a seeded catalog (bars ascending/unique, seam-bar rule, countBack) —
  doubles as the server's conformance test.
- **e2e smoke (Playwright)** — boot against seeded `quant serve`: chart
  renders real bars, indicator add/remove, drawing create/drag/persist,
  layout save/restore, palette commands. One `tauri-driver` run for the
  window-manager path (detach/reattach).

## Gates

CI = `tsc` + oxlint + vitest + registry meta-tests + visual diff (PR-blocking
on primitives) + e2e smoke on merge. **A registry entry without its
counterpart artifacts fails CI** — that's the completeness mechanism for the
82-indicator / 76-tool backfill.

**Done when:** the harness runs in CI; meta-tests cover all six registries;
golden/property suites exist with the first migrated features; e2e smoke runs
against seeded real data.
