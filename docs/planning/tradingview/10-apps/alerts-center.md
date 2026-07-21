# Alerts Center — the `AL` app + the alerting framework

> Grafana's alerting model married to TV's chart alerts: **any graphic is
> alertable via right-click** — a price series, an indicator line, a drawing,
> or any dashboard panel's query — with server-side evaluation, Grafana-style
> states, and routed notifications. Generalizes the B2 price-alert engine
> ([08-trading/alerts.md](../08-trading/alerts.md) stays the market-alert
> deep-dive; this file is the framework).

![Alerting framework wireframe](alerts-center.svg)

## The rule model

```ts
AlertRule = {
  id, name, enabled,
  source:                       // what is being watched
    | {kind:'price',    symbol}                          // B2 today
    | {kind:'series',   symbol, indicatorId, params, output} // any indicator line
    | {kind:'drawing',  drawingId}                       // line/level cross (05)
    | {kind:'query',    spec: QuerySpec, everySecs}      // Grafana-style: any B7 SQL
  condition: {op:'crosses'|'above'|'below'|'enters'|'exits', value|band, forSecs?}, // forSecs: pending→firing
  policy: {notifiers: string[], cooldownSecs, message}   // routing + dedupe + template
}
```

- **States, Grafana's three:** `ok → pending (condition true, `forSecs` not yet
  met) → firing`, back to `ok` on clear; every transition lands in the fire
  history and the `alert` SSE topic.
- **`query` rules are the Grafana superpower:** "portfolio drawdown > 5%",
  "funding spread across venues > 30bps", "no fills in 4h while armed" — any
  `POST /query` result, evaluated on a schedule server-side. Ties Portfolio
  Manager, Funding Monitor, and Trade Journal into alerting for free.
- Message templates interpolate `$symbol`, `$value`, `$rule` — delivered
  through **notifier plugins** (existing), with squawk/audio as a notifier
  ([pro-features](../00-architecture/pro-features.md)).

## Right-click creation — the contribution that makes it feel native

One `contextMenuRegistry` contribution, context-aware everywhere:

| Right-click on… | Prefills |
|---|---|
| chart price area | `price` rule at the cursor's price (TV's Alt+A, kept) |
| an indicator line | `series` rule: that indicator id + params + output, cursor value |
| a drawing (trend line, level) | `drawing` rule — fires on line cross, price computed from geometry (05 already specs price-at-time) |
| any dashboard viz / panel | `query` rule seeded with the panel's own `QuerySpec` — **Grafana's "create alert from panel", exactly** |
| a watchlist / table row | `price` rule for that symbol |

The dialog is one `<SchemaForm>` over the rule schema; created rules show a
chart badge (bell on the level/line) rendered as an `<OverlayCanvas>` layer.

## The app (`AL`)

Rules table (enable/disable/edit/duplicate; state column live via SSE) ·
fire-history log (filter by rule/symbol/state) · notification-policy editor ·
a "test fire" button per rule. The shell header gains a firing-count badge
(contribution point); alerts panel in the rail remains the compact view.

## Backend (extends B2 in [backend-contract](../00-architecture/backend-contract.md))

1. `alerts.rs` definitions grow into the full `AlertRule` union (zod/serde
   mirror); CRUD stays on `/alerts`.
2. Evaluator: **streaming** rules ride the B1 quote/series pipeline (B2 as
   planned); **query** rules run on the B7 route on their `everySecs`
   schedule; both emit state transitions → fire history + `alert` SSE +
   notifier dispatch with cooldown dedupe.
3. `GET /alerts/history` + `alert` SSE topic; history queryable via B7.

## Plan

1. Rule-model upgrade of `alerts.rs` + CRUD + fire history (states, no eval yet
   for new kinds — price rules keep working).
2. Right-click contributions + `<SchemaForm>` dialog + chart bell badges.
3. B2 evaluator for `price`/`series`/`drawing` (needs B1 quotes).
4. `query` rule scheduler (needs B7) — dashboard-panel right-click lands here.
5. Alerts Center app + notification policies + header badge.

**Done when:** right-clicking any of the five surfaces opens a prefilled rule
dialog; a `query` rule created from a dashboard panel fires on schedule with
the app closed and shows in history on reopen; `forSecs` produces
`pending → firing`; cooldown prevents notification storms; disabling a rule
stops evaluation server-side.
