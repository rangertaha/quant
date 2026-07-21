# Alerts — definitions, firing, delivery

> Mirrors TV's **alerts feature** (alert dialog, condition types, triggers,
> notifications) plus the chart-side alert primitives. Note: alerts are a
> tradingview.com product feature — the Charting Library docs do not cover
> them as part of the Broker API — so this file specs the product behavior,
> not a library interface.

Alerts already have a durable half: `src/server/alerts.rs` is the definition
store (`GET`/`POST`/`DELETE /alerts`, persisted to
`<data_dir>/alerts/alerts.json`). Firing is deliberately **not** wired
server-side yet — it is blocked on the quote pipeline (roadmap **B1**); until
then `useAlerts` evaluates price crossings client-side against the prices the
app already streams. **B2** completes the story: a server evaluator over live
quotes, a fire-history log, and delivery through the existing notifier plugins.

![Alerts flow](alerts.svg)

## TV feature surface

- **Alert dialog** — condition (price cross, indicator vs. indicator/value,
  drawing-line cross), trigger mode (*Only once* vs. *Every time*),
  expiration, name/message with placeholders, notification channels.
- **Alert lines** — draggable horizontal lines on the chart; `Alt+A`
  quick-create from the crosshair/context menu.
- **Alert log** — fire history panel; toast/sound on fire.
- **Server-side** — alerts fire with the client closed.

## Our state

| Piece | Status | Where |
|---|---|---|
| Definition store (`Above`/`Below` price, message, `active`) | ✅ | `alerts.rs`, `GET/POST/DELETE /alerts` |
| Client-side price-cross evaluation + notifications | 🟡 | `useAlerts`, `AlertsPanel` |
| Server-side firing | ⛔ blocked on B1 quotes | B2 |
| Fire-history log | ⛔ | B2 |
| Notifier-plugin delivery | ⛔ wiring (plugins ✅ exist) | B2 |
| Indicator-cross / drawing-line conditions | ⛔ | B2+ |
| Full alert dialog + `Alt+A` quick-add | ⛔ (panel has a minimal form) | B2 |

## Plan (B2 — after B1 ships quotes)

1. **Evaluator task** — a background task subscribing to live quotes,
   evaluating each tick against `AlertStore` definitions. Crossing semantics:
   fire when price reaches or passes the level in the armed direction; track
   last-side per alert so a level is not re-fired every tick.
2. **Trigger modes** — extend `Alert` with `trigger: once | every` (+
   per-alert cooldown for `every`) and `expires_at`; `once` flips `active` to
   false after firing (the field already exists for this).
3. **Fire pipeline** — each fire fans out to three sinks:
   - an `alert-fired` event on `/events` SSE (UI toast + panel refresh),
   - an append-only **fire-history log** under `<data_dir>/alerts/fires/`
     (same disk pattern as the store), read by `GET /alerts/fires`,
   - **notifier plugins** for out-of-app delivery, message template rendered
     with `{{symbol}} {{price}} {{op}}` placeholders.
4. **Condition types** — keep price-cross as the only *server* condition
   initially; add **indicator cross** (server-computed via the `/indicators`
   udwf path, B6) and **drawing-line cross** (client computes the line's
   price-at-time each bar and registers/updates it as a plain price alert —
   no drawing knowledge server-side).
5. **Full dialog + quick-add** — dialog with condition / trigger mode /
   expiration / message / notification-channel fields; `Alt+A` and context
   menu "Add alert at 64,120" prefill it from the crosshair; alert lines
   render on-chart (draggable = `DELETE` + re-`POST`) and appear in the
   object tree.
6. **Client fallback** — `useAlerts` stays as the offline evaluator; the UI
   dedupes by alert id + fire timestamp so a client-seen and server-fired
   crossing never double-notifies.

**Done when:** an alert fires with the app closed (visible in fire history on
reopen and delivered via a notifier plugin), `once` alerts disarm themselves,
and `Alt+A` creates a working alert from the chart in two clicks.
