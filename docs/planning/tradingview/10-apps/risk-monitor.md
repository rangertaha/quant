# Risk Monitor — the `RISK` app

> The risk management UI (your Risk Management screenshot). The backend
> already has the substance — **risk gate, sizer, kill-switch, arming** (M3/M6)
> — but none of it has a face beyond `AccountPanel`'s kill-switch button. This
> app makes risk *visible and governable*: live exposure against limits, the
> gate's decisions, and careful, audited editing of the limits themselves.

![Risk monitor wireframe](risk-monitor.svg)

## Views

| View | Shows | Composed of |
|---|---|---|
| **Overview** | kill-switch + arming state front-and-center; gauge per limit (utilization vs cap, warn ≥ 80%); today's PnL vs daily-loss limit; drawdown | `<StatTile>`/gauges + `useServerHealth` + account state |
| **Exposure** | gross/net by symbol, venue, portfolio (reuses the Portfolio Manager tree); concentration (top-N share); margin when B5 lands | `<DataTable>` hierarchy + `usePositions` + `useQuery` |
| **Gate log** | every risk-gate decision: allowed / **rejected orders with the reason** (limit hit, not armed, kill-switch, slippage bound) — the audit trail that makes paper trading trustworthy | `<DataTable>` streaming + SSE `risk` topic |
| **Limits** | view + edit the gate's configuration (max position size, max order value, per-symbol caps, daily loss limit, slippage bound) via schema-driven forms | `<SchemaForm>` over the server-published risk schema |

## Governance rules (non-negotiable, matching 08 policy)

1. **Limit edits are two-step + audited** — confirm dialog restates old → new,
   every change appends to the gate log with timestamp; no silent edits.
2. **Loosening while armed requires disarm first** — tightening is always
   allowed; raising a cap while the system is armed is rejected by the server,
   not just the UI.
3. **Kill-switch is one click, never behind confirmation** — the asymmetry is
   deliberate: stopping is instant, resuming requires re-arming.
4. **Global, not profile-scoped** — risk config and arming state ignore
   profile switches (07-storage rule); every window shows the same risk truth.
5. Read-only visibility is free; only the Limits tab mutates anything.

## Backend (rows for [backend-contract](../00-architecture/backend-contract.md))

1. `GET /risk` — current config + live utilization per limit (the gate already
   computes this to decide; expose it).
2. `PUT /risk` — audited config mutation honoring rule 2 server-side;
   `GET /risk/schema` for the `<SchemaForm>` (the `/jobs/schema` pattern).
3. `GET /risk/log` + `risk` SSE topic — gate decisions (allow/reject + reason),
   ring-buffered, queryable via B7 for history.
4. Kill-switch/arming already exist via `/commands` — the app reuses them.

## Plan

1. Overview + Exposure read-only over existing account/positions state
   (+ `GET /risk` utilization) — immediate value, zero mutation risk.
2. Gate log + SSE topic — surfaces every rejection with its reason.
3. Limits editor (`/risk/schema` + audited `PUT /risk`, rules 1–2).
4. Proximity alerts (≥80% utilization → notifier path, B2) + a compact
   risk `<StatStrip>` contributed to the shell header (contribution point).

**Done when:** utilization gauges move with live positions; a rejected paper
order shows up in the gate log with its reason within a second; loosening a
limit while armed is refused by the server; the kill switch works from every
window; and the risk strip is visible without opening the app.
