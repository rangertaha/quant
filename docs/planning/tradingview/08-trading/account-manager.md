# Account Manager — the bottom trading panel

> Mirrors TV docs: **Trading Platform → Account Manager** (pages, columns,
> custom fields, account switcher).

TradingView's Account Manager is the dockable bottom panel showing account
summary, orders, positions, and executions, with a broker/account switcher in
its header. Ours is the (currently disabled) `TradingPanel` grown into a tabbed
bottom panel — one `panelRegistry` entry — reading `GET /brokers` plus the
planned read-only account routes. Paper broker first; a live broker only ever
appears as read-only status, never as an order target.

![Account Manager wireframe](account-manager.svg)

## TV feature surface

- **Account switcher** — dropdown of accounts from `accountsMetainfo`, with
  connection status per account.
- **Pages** — Orders, Positions, Account Summary (+ broker-defined custom
  pages); each a column-configurable table.
- **Standard columns** — orders: symbol, side, type, qty, price, status, time;
  positions: symbol, side, qty, avg price, P/L; executions: symbol, side, qty,
  price, time.
- **Row actions** — cancel/modify order, close/protect position.
- **Realtime** — rows update from `orderUpdate` / `positionUpdate` /
  `executionUpdate` callbacks.

## Our state

| Piece | Status | Where |
|---|---|---|
| Broker/account list with `connected` / `paper` / `credentials_resolved` | ✅ | `GET /brokers`, `src/server/brokers.rs` |
| Account snapshot + kill-switch state | ✅ | `GET /account`, `AccountPanel` |
| `TradingPanel` component (broker selector shell) | 🔷 exists, disabled | `ui/src/.../TradingPanel.tsx` |
| Balances / positions / fills routes | ⛔ | B5 step 1 |
| Orders table (open paper orders) | ⛔ | needs paper `POST /orders`, B5 step 2 |
| Realtime row updates | ⛔ | order/fill events on `/events` SSE, B5 |

## Plan (B5, read-only surface first)

1. **Routes** — `GET /balances`, `GET /positions`, `GET /fills` answered by the
   broker plugin interface; the paper broker serves them from its simulated
   ledger. Shapes mirror `BrokerView`'s style: plain JSON rows, no pagination
   until needed.
2. **Enable `TradingPanel`** as the bottom **Trading** tab: header = broker
   selector (`GET /brokers`, paper preselected; live brokers shown with status
   badges but not selectable as order targets) + kill-switch indicator reusing
   `AccountPanel` state.
3. **Tabs and columns** (each tab one generic table component):
   - **Balances** — currency, total, available, hold.
   - **Positions** — symbol, side, qty, avg entry, mark, unrealized P/L,
     realized P/L; row action *Close* = paper counter-order (after step 4).
   - **Orders** — id, symbol, side, type, qty, limit/stop price, TIF, status
     (`working` / `filled` / `partially_filled` / `cancelled` / `rejected`),
     placed-at; row action *Cancel* (paper).
   - **Fills** — fill id, order id, symbol, side, qty, price, fee, time.
4. **Realtime** — subscribe the panel to `/events` SSE order/fill/position
   events (B5 step 2) instead of polling; poll fallback at 5s.
5. **Statuses everywhere** — the `rejected` status carries the risk-gate or
   kill-switch reason verbatim, so a blocked order is visible, not silent.

Live brokers stay read-only: the panel may show a live venue's `connected`
state from `GET /brokers`, and nothing more — live submission is unbuilt by
policy (see [README](README.md)).

**Done when:** the Trading tab lists paper balances, positions, open orders,
and fills from the new routes; a paper fill moves a row within a second via
SSE; a kill-switch trip shows every subsequent order as `rejected` with the
reason.
