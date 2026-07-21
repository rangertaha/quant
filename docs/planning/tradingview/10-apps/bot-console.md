# Bot Console — the `BOT` app

> The bot management section: every running bot's status at a glance, common
> and custom actions, live logs, and drill-down detail. Upgrades the existing
> `BotsPanel` (list/source/hot-reload/actions ✅) into a full fleet console —
> the workbench app our differentiators deserve.

![Bot console wireframe](bot-console.svg)

## Views

| View | Shows | Composed of |
|---|---|---|
| **Fleet table** | every bot: state chip (running/paused/stopped/error), venue/symbols, uptime, today's PnL + equity spark, last action, error badge | `<DataTable>` (cell renderers: state chip, sparkline) + `useBots` (SSE-fed) |
| **Bot detail** | tabs per bot: **Status** (config, params, attached script, positions via B5), **Logs** (below), **Source** (read + hot-reload — exists today, absorbed), **Actions** | `<TabbedDialog>`-style tabs inside the app surface |
| **Logs** | live per-bot log tail with level filter, search, follow-toggle, copy/export; ring-buffered history | `<DataTable>` streaming mode + `useBotLogs` (SSE) — backend row below, ties the [[observability]] backlog (task #40) |
| **Actions** | **common actions** as buttons (pause · resume · flatten · restart · hot-reload — the existing `/bots/{name}/actions` + `/commands` fleet commands with idempotency keys) and **custom actions**: whatever `/commands/schema` + the bot's own declared action schema publish, rendered by `<SchemaForm>` — the Jobs-Runner pattern, zero bespoke UI per action | `<SchemaForm>` over server-declared schemas |

Fleet-wide versions of the common actions (pause all, flatten all — the
existing kill-switch adjacent commands) sit in a header row, risk-gate
guarded exactly as today.

## Contributions & context

- `BOT` shortcode + palette commands ("Pause bot…", "Tail logs for…").
- Blotter/chart context menus gain "Open in Bot Console" via
  `openApp('bot', {botName})` — a fill or an order line jumps to its bot.
- The fleet table's state chips feed the Notification Center (`NOTIF`) on
  transitions (bot error → notification).
- Trade Journal cross-ref: per-bot attribution links back to the bot detail.

## Backend (rows for [backend-contract](../00-architecture/backend-contract.md))

Existing ✅: `/bots`, `/bots/{name}/source` (+hot-reload), `/bots/{name}/actions`,
`/commands` (+schema, idempotency). Needed:
1. **`GET /bots/{name}/logs`** (ring buffer, `?level=&limit=`) + a `bot-log`
   SSE topic — the UI face of the [[observability]] backlog (task #40); logs
   are config-gated there, honored here.
2. **Bot status enrichment** — uptime, last-error, per-bot equity/PnL series
   (runs artifacts live-extended; queryable via B7 for the spark cells).
3. **Declared action schemas** — each bot/plugin publishes its custom actions
   as JSON schema (the `/commands/schema` pattern, per-bot).

## Plan

1. Fleet table over existing `/bots` + `/commands` (status chips, common
   actions) — absorbs `BotsPanel`; app registers `page` + `panel` surfaces.
2. Logs tab once the logs route lands (observability task #40 pairs with it).
3. Custom actions via per-bot schema + `<SchemaForm>`.
4. PnL/equity sparks via B7; `openApp` context jumps; NOTIF transitions.

**Done when:** every running bot is visible with live state; pause/resume/
flatten work per-bot and fleet-wide through the risk gate; a custom action
declared by a bot renders and executes with no UI code; logs tail live with
filtering; and a bot error reaches the Notification Center within a second.
