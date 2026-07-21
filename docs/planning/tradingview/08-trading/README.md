# 08 · Trading — the Trading Platform surface

> Mirrors TV docs: **Trading Platform** (Broker API core concepts, Account
> Manager, Order Ticket, Depth of Market, trading primitives, alerts).

TradingView's Trading Platform is the Charting Library plus a **Broker API**: an
adapter object the host implements so the chart can show accounts, orders,
positions, and an order ticket. We map that contract onto our own pieces —
`PluginKind::Broker` plugins behind `quant serve` routes, with the **risk gate**
between every UI action and every broker. The panels are just `panelRegistry`
entries reading those routes.

![Trading area flow](trading.svg)

## Safety policy (non-negotiable, applies to every file in this folder)

- **Paper only.** Order placement, when built (roadmap **B5**, deliberately
  last), is simulated fills through the built-in paper broker. **Live order
  submission stays deliberately unbuilt** (M6 policy); no plan item in this
  folder proposes it, and `coinbase_broker.rs` intentionally does not submit.
- **Risk-gated.** Every order-shaped request passes the existing risk gate
  (limits, arming state) before anything else sees it.
- **Kill-switch honored.** A tripped kill-switch (`/account`) rejects all
  order-shaped requests, paper included.

## TV feature surface (the Broker API contract)

| TV concept | What it does |
|---|---|
| `accountsMetainfo` / `accountManagerInfo` | Enumerate accounts; declare Account Manager pages/columns |
| `orders()` / `positions()` / `executions()` | CRUD-style reads the panels poll or subscribe to |
| `placeOrder` / `modifyOrder` / `cancelOrder` / `previewOrder` | Order ticket verbs |
| `connectionStatus()` + realtime callbacks (`orderUpdate`, `positionUpdate`, …) | Broker health + push updates |
| Trading primitives | On-chart order/position lines, quick Buy/Sell buttons, DOM |

## Our state

| Piece | Status | Where |
|---|---|---|
| Broker/account enumeration (`GET /brokers`: paper always; live plugins with `connected`/`paper`/`credentials_resolved`) | ✅ | `src/server/brokers.rs` |
| Broker plugin kind + a concrete live impl | ✅ | `PluginKind::Broker`, `coinbase_broker.rs` |
| Risk gate + kill-switch + arming | ✅ | engine risk gate, `/account` |
| Fleet commands with idempotency keys | ✅ | `/commands` |
| `/positions`, `/fills`, `/balances` reads | ⛔ | B5 |
| Paper `POST /orders` (through the risk gate) | ⛔ | B5 |
| **Live** order submission | ⛔ **by policy — stays unbuilt** | — |
| `AccountPanel` (account, kill-switch) | ✅ | `ui/` |
| `TradingPanel` (broker/account selector) | 🔷 exists, disabled | `TradingPanel.tsx` |
| `OrderPanel` | 🟡 fleet-command only | `OrderPanel.tsx` |
| Order ticket / on-chart trading | ⛔ | B5 |
| Depth of Market | ⛔ blocked on book endpoint | B4 |
| Alerts (definitions ✅ / firing ⛔) | 🟡 | `src/server/alerts.rs`, `useAlerts` |

## Plan (sequenced by the roadmap: B2 alerts, B4 DOM, **B5 trading last**)

1. **Read-only account surface** — `GET /positions`, `/fills`, `/balances`
   served by the broker plugin interface (paper broker answers from the sim
   ledger); enable `TradingPanel` on top of `GET /brokers`.
   → [account-manager.md](account-manager.md)
2. **Paper order ticket** — `POST /orders` accepting market/limit/stop, routed
   *only* through risk gate → kill-switch check → paper broker; idempotency
   keys as `/commands` already does; order/fill events on `/events` SSE.
   → [order-ticket-dom.md](order-ticket-dom.md)
3. **Depth of Market** — ladder panel off the B4 book endpoint.
   → [order-ticket-dom.md](order-ticket-dom.md)
4. **Alerts end-to-end** — server-side firing (B2) over the existing definition
   store. → [alerts.md](alerts.md)

**Done when:** a paper order round-trips order ticket → risk gate → paper
broker → fill → position → Account Manager with the kill-switch honored at
every step, and live submission remains unbuilt.
