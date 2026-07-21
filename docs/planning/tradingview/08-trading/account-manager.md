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

## TV feature surface — the `AccountManagerInfo` model

The broker's `accountManagerInfo()` returns one declarative object and the
library renders the whole panel from it:

- **`accountTitle`** + account switcher — accounts from `accountsMetainfo`,
  connection status per account, `setCurrentAccount` on change.
- **`summary`** — header row of `AccountManagerSummaryField`s, each
  `{ text, wValue: IWatchedValueReadonly<any>, formatter?:
  StandardFormatterName, informerMessage?, isDefault? }` — the watched value
  is pushed via `equityUpdate`/`plUpdate`; balance, equity, P/L.
- **Pages** — Orders (`orders()`), Positions (`positions()`), History
  (`ordersHistory()`, terminal statuses only), auto **Notifications log** tab
  (`BrokerConfigFlags.showNotificationsLog`, default `true`), plus **custom
  pages**: `pages: AccountManagerPage[]` → `{ id, title, tables:
  AccountManagerTable[] }`, each table `{ id, title, columns,
  initialSorting?: SortingParameters, getData(), changeDelegate,
  flags?: { changesHighlighting } }`.
- **Column model** (`orderColumns` / `positionColumns` / `historyColumns`):
  each `AccountManagerColumn` = `{ id, label, dataFields, formatter?,
  alignment?, sortProp?, notSortable?, notHideable?, help?, highlightDiff?,
  tooltipProperty? }`. `dataFields` names the object properties whose change
  re-renders the cell; `highlightDiff` flashes on change (P/L columns);
  `orderColumnsSorting: SortingParameters` sets the default sort.
- **Formatters** — `StandardFormatterName`, all 29: `symbol`, `side`,
  `positionSide`, `type`, `status`, `date`, `dateOrDateTime`, `localDate`,
  `localDateOrDateTime`, `fixed`, `fixedInCurrency`, `formatPrice`,
  `formatPriceForexSup`, `formatPriceInCurrency`, `formatQuantity`,
  `formatExitLevels`, `profit`, `profitInPercent`,
  `profitInInstrumentCurrency`, `profitInInstrumentCurrencyFloored`,
  `percentage`, `coloredPercentage`, `pips`, `marginPercent`,
  `integerSeparated`, `variablePrecision`, `text`, `empty`, `default` — plus
  broker-registered `customFormatters` (`name` + `formatText` +
  `formatElement?`).
- **Row actions** — cancel/modify order and close/protect position columns;
  `possibleOrderStatuses` narrows the status filter; `contextMenuActions`
  adds broker-defined right-click items.
- **Realtime** — rows update from `orderUpdate` / `positionUpdate` /
  `executionUpdate`; partial updates patch only the changed `dataFields`.

## TV row types → our route rows

The tables render TV's `Position` and `Execution` objects (order rows are
mapped in [order-ticket-dom.md](order-ticket-dom.md)):

| TV `Position` field (extends `PositionBase` + `CustomFields`) | Ours (`GET /positions` row) |
|---|---|
| `id` ("usually equal to brokerSymbol") / `symbol` | `symbol` doubles as id — paper ledger nets per symbol |
| `qty` (positive) + `side: Side` | `qty`, `side` (`long`/`short`) |
| `avgPrice` (weighted average) | `avg_price` |
| `longQty?` / `shortQty?` | never — no hedged/multiposition mode |
| `exitLevels?` | never |
| `message?` | `reason` (e.g. why Close was rejected) |
| `updateTime?` (unix ms) | `updated_at` |
| — (TV computes P/L via `plUpdate`) | `unrealized_pl` + `realized_pl` served on the row, re-marked client-side per tick |

| TV `Execution` field (extends `CustomFields`) | Ours (`GET /fills` row) |
|---|---|
| `symbol` / `price` / `qty` / `side` / `time` | same, plus `id` and `order_id` (TV has no ids on executions; we need them for dedupe + drill-down) |
| `commission?` / `fee?` | `fee` (one simulated fee field) |
| `netAmount?` / `currencyRate?` | not planned — single-currency paper ledger |

## Notifications — `showNotification` + the Notifications log

TV's host exposes `showNotification(title, text, NotificationType)`
(`Error = 0`, `Success = 1`) for transient toasts, and the Account Manager
grows a **Notifications log** tab when `showNotificationsLog` is on. Ours: a
`notification` event on `/events` SSE (`{ level: error|success|info, title,
text, time, source }`) renders as a toast **and** appends to a Notifications
tab in this panel — same generic table, sources = risk-gate rejections,
kill-switch trips, paper fills, and alert fires
([alerts.md](alerts.md)); out-of-app delivery stays with the notifier
plugins on the same event.

## Our state

| Piece | Status | Where |
|---|---|---|
| Broker/account list with `connected` / `paper` / `credentials_resolved` | ✅ | `GET /brokers`, `src/server/brokers.rs` |
| Account snapshot + kill-switch state | ✅ | `GET /account`, `AccountPanel` |
| `TradingPanel` component (broker selector shell) | 🔷 exists, disabled | `ui/src/.../TradingPanel.tsx` |
| Balances / positions / fills / orders routes | ⛔ | B5 step 1 |
| Declarative table config in `panelRegistry` | ⛔ (tables are bespoke today) | B5 |
| Realtime row updates | ⛔ | order/fill events on `/events` SSE, B5 |

## Plan (B5, read-only surface first)

1. **Routes** — `GET /balances`, `GET /positions`, `GET /fills`,
   `GET /orders?status=open|all` answered by the broker plugin interface; the
   paper broker serves them from its simulated ledger. Plain JSON rows, no
   pagination until needed.
2. **Enable `TradingPanel`** as the bottom **Trading** tab: header = broker
   selector (`GET /brokers`, paper preselected; live brokers shown with status
   badges but not selectable as order targets) + a **summary row**
   (equity, cash, day P/L — our `AccountManagerSummaryField`) + kill-switch
   indicator reusing `AccountPanel` state.
3. **Declarative column config** — one generic `<AccountTable>` driven by a
   TV-shaped column list `{ id, label, dataFields, formatter, sortable?,
   highlightDiff? }` in the panel's registry entry, with a small formatter
   registry using TV's names (`formatPrice`, `formatQuantity`, `profit`,
   `side`, `status`, `dateOrDateTime`, `fixed`, `percentage`). Tabs:
   - **Balances** — currency, total, available, hold (`fixed`).
   - **Positions** — symbol, side (`positionSide`), qty, avg entry, mark,
     unrealized P/L (`profit`, `highlightDiff`), realized P/L; row action
     *Close* = paper counter-order (after the ticket ships).
   - **Orders** — id, symbol, side, type, qty, limit/stop price, TIF, status
     (`working` / `filled` / `partially_filled` / `cancelled` / `rejected`),
     placed-at; row action *Cancel* (paper) — our del-action column.
   - **Fills** — fill id, order id, symbol, side, qty, price, fee, time.
   - **Notifications** — level, title, text, time, source; appended from SSE
     `notification` events (TV's auto `showNotificationsLog` tab).
   - **Custom pages analogy** — our existing Bots/Runs tabs are TV's `pages`:
     same generic table, different route; new tabs are registry entries, not
     components.
4. **Realtime** — subscribe the panel to `/events` SSE order/fill/position
   events (B5 step 2) instead of polling; poll fallback at 5s. SSE events
   carry whole rows (TV `orderUpdate` semantics); partial patching only if
   row volume ever demands it.
5. **Row context menu** — cancel / modify / copy-id via
   `contextMenuRegistry`, mirroring TV's `contextMenuActions`.
6. **Statuses everywhere** — the `rejected` status carries the risk-gate or
   kill-switch reason verbatim, so a blocked order is visible, not silent.

Live brokers stay read-only: the panel may show a live venue's `connected`
state from `GET /brokers`, and nothing more — live submission is unbuilt by
policy (see [README](README.md)).

**Done when:** the Trading tab lists paper balances, positions, open orders,
and fills from the new routes through one declarative column config; a paper
fill moves a row within a second via SSE with the P/L cell flashing; a
kill-switch trip shows every subsequent order as `rejected` with the reason.
