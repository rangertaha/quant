# 08 · Trading — the Trading Platform surface

> Mirrors TV docs: **Trading Platform** (Broker API core concepts, Account
> Manager, Order Ticket, Depth of Market, trading primitives, alerts).

TradingView's Trading Platform is the Charting Library plus a **Broker API**:
the host implements `IBrokerTerminal` (the adapter the chart calls) and the
library hands back an `IBrokerConnectionAdapterHost` (the callbacks the adapter
pushes into). We map that contract onto our own pieces — `PluginKind::Broker`
plugins behind `quant serve` routes, with the **risk gate** between every UI
action and every broker. Panels are `panelRegistry` entries reading those
routes; push updates ride the `/events` SSE stream.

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

## TV feature surface — `IBrokerTerminal`, method by method

| TV method | Ours (existing → planned) |
|---|---|
| `accountsMetainfo()` / `currentAccount()` / `setCurrentAccount()` | `GET /brokers` (✅) + TradingPanel selector; paper preselected, live = read-only |
| `connectionStatus()` | `connected` / `credentials_resolved` fields on `GET /brokers` (✅) |
| `accountManagerInfo()` | panelRegistry table config for the Trading tab → [account-manager.md](account-manager.md) |
| `orders()` / `ordersHistory()` | `GET /orders?status=open\|all` (B5) — history = same route, terminal statuses |
| `positions()` | `GET /positions` (B5) |
| `individualPositions()` | not planned — paper ledger nets per symbol |
| `executions()` | `GET /fills` (B5) |
| `placeOrder()` | paper `POST /orders` → risk gate → kill-switch → paper broker (B5) |
| `previewOrder()` | `POST /orders/preview` = dry-run through the risk gate (post-B5) → [order-ticket-dom.md](order-ticket-dom.md) |
| `modifyOrder()` | `DELETE` + re-`POST` under one idempotency key (B5) |
| `cancelOrder()` / `cancelOrders()` | `DELETE /orders/{id}` (B5); bulk = loop client-side |
| `closePosition()` / `closeIndividualPosition()` | paper counter-order via `POST /orders` (B5) |
| `reversePosition()` / `editPositionBrackets()` | post-B5, with brackets; individual-position variants never |
| `leverageInfo()` / `setLeverage()` | never — no margin in the paper broker |
| `chartContextMenuActions()` | `contextMenuRegistry` entries → [chart-trading.md](chart-trading.md) |
| `isTradable()` / `symbolInfo()` | symbol metadata from the datafeed area (02); returns TV's `IsTradableResult` shape: `{ tradable, shortReason?, reason? }` — `shortReason` shown in the legend, `reason` in the ticket ("kill-switch tripped", "no paper pricing for venue"). TV's `solutions: TradableSolutions` (`changeAccount` / `changeSymbol` / `openUrl`): only the `changeSymbol` analog planned — suggest the paper-priced equivalent symbol; never `changeAccount`/`openUrl` |
| `formatter()` / `spreadFormatter()` / `quantityFormatter()` | formatter names in panel column config → [account-manager.md](account-manager.md) |
| `subscribeEquity` / `subscribeMarginAvailable` / `subscribePipValue` | account snapshot on `/events` SSE (equity yes; margin/pip never) |
| `subscribeDOM()` | B4 book stream → [order-ticket-dom.md](order-ticket-dom.md) |
| `getOrderDialogOptions()` / `getPositionDialogOptions()` | ticket dialog config in `commandRegistry` (B5) |

## Host callbacks — `IBrokerConnectionAdapterHost` → our push channel

| TV host callback | Ours |
|---|---|
| `orderUpdate` / `orderPartialUpdate` | `order` event on `/events` SSE (B5) |
| `positionUpdate` / `positionPartialUpdate` / `individualPositionUpdate` | `position` event (B5; no individual variant) |
| `executionUpdate` | `fill` event (B5) |
| `equityUpdate` / `plUpdate` / `cryptoBalanceUpdate` | `account` event with balances + P/L snapshot (B5) |
| `marginAvailableUpdate` / `pipValueUpdate` | n/a — no margin/forex model |
| `currentAccountUpdate` | panel refetch on broker-selector change |
| `connectionStatusUpdate` | `GET /brokers` poll (existing) → `broker-status` SSE event later |
| `realtimeUpdate` / `domUpdate` | datafeed streams (02) / B4 book stream — not broker concerns here |
| `showOrderDialog` / `showPositionDialog` / `showCancelOrderDialog` / `showConfirmDialog` | ticket + confirm dialogs registered in `commandRegistry` |
| `showNotification(title, text, NotificationType)` (`Error = 0`, `Success = 1`) | SSE `notification` event → toast (level maps to severity) + Notifications tab → [account-manager.md](account-manager.md) |
| `factory` / `defaultFormatter` / `quantityFormatter` / `numericFormatter` | shared formatter helpers used by panel columns |
| `setDurations` / `patchConfig` / `setButtonDropdownActions` | **BrokerCaps** served inside `GET /brokers` (below) |
| `sellBuyButtonsVisibility` / `silentOrdersPlacement` / `domPanelVisibility` / `showPricesWithZeroVolume` | user settings (07-storage), read by chart-trading + DOM |

## `BrokerConfigFlags` → our `BrokerCaps`

TV brokers declare capabilities via ~50 config flags; ours is a `BrokerCaps`
JSON object each broker returns inside `GET /brokers`, and the UI renders only
what a broker declares. For the **paper broker**:

- **true at B5**: `supportMarketOrders`, `supportLimitOrders`,
  `supportStopOrders`, `supportPositions`, `supportExecutions`,
  `supportBalances`, `supportClosePosition`, `supportOrdersHistory`,
  `supportPLUpdate`, `supportEditAmount`, `supportModifyOrderPrice`,
  `supportModifyDuration`, `showQuantityInsteadOfAmount`
- **true later (post-B5)**: `supportStopLimitOrders`, `supportOrderBrackets`,
  `supportPositionBrackets`, `supportMarketBrackets`,
  `supportAddBracketsToExistingOrder`, `supportPartialClosePosition`,
  `supportReversePosition`, `supportPlaceOrderPreview`,
  `supportModifyOrderPreview`
- **true via B4** (data, not broker): `supportLevel2Data` (DOM)
- **false, deliberately**: `supportTrailingStop`, `supportLeverage`,
  `supportLeverageButton`, `supportMargin`, `supportGuaranteedStop`,
  `supportDemoLiveSwitcher`, `supportMultiposition`, `supportPositionNetting`
  (beyond simple per-symbol netting), `supportIndividualPositionBrackets`,
  `supportCryptoExchangeOrderTicket`, `requiresFIFOCloseIndividualPositions`

Live broker entries (e.g. Coinbase) declare **all order flags false** — their
caps object is status-only, which is how "live submission unbuilt" is expressed
in data, not just policy.

## Trading quote dependencies (`TradingQuotes` ← 02-datafeed)

TV's trading UIs read a `TradingQuotes` object off the datafeed's quote
stream (all fields optional): `bid` / `ask` (+ `bid_size` / `ask_size`),
`spread`, `trade` (last price) + `lastSize`, `size`, and flags `isDelayed`,
`isHalted`, `isHardToBorrow`, `isNotShortable`. What each of our trading
pieces needs from the B1 quote stream (02-datafeed):

| Consumer | Quote fields |
|---|---|
| Legend Buy/Sell buttons + bid/ask price lines | `bid`, `ask` |
| Order ticket prefill + `seen_price` slippage baseline | `bid`, `ask`, `trade` |
| Position-line / Account Manager P/L re-marking | `trade` (last) |
| DOM spread row (ladder depth itself is the B4 book, not quotes) | `bid`, `ask`, `spread` |
| Halt/delay badges on trade affordances | `isHalted`, `isDelayed` (later, if venues expose them) |
| `isHardToBorrow` / `isNotShortable` | never — no margin/shorting model |

## Our state

| Piece | Status | Where |
|---|---|---|
| Broker/account enumeration (`GET /brokers`: paper always; live plugins with `connected`/`paper`/`credentials_resolved`) | ✅ | `src/server/brokers.rs` |
| Broker plugin kind + a concrete live impl | ✅ | `PluginKind::Broker`, `coinbase_broker.rs` |
| Risk gate + kill-switch + arming | ✅ | engine risk gate, `/account` |
| Fleet commands with idempotency keys | ✅ | `/commands` |
| `BrokerCaps` in `GET /brokers` | ⛔ | B5 step 0 |
| `/positions`, `/fills`, `/balances`, `/orders` reads | ⛔ | B5 |
| Paper `POST /orders` (through the risk gate) | ⛔ | B5 |
| **Live** order submission | ⛔ **by policy — stays unbuilt** | — |
| `AccountPanel` (account, kill-switch) | ✅ | `ui/` |
| `TradingPanel` (broker/account selector) | 🔷 exists, disabled | `TradingPanel.tsx` |
| `OrderPanel` | 🟡 fleet-command only | `OrderPanel.tsx` |
| Order ticket / on-chart trading | ⛔ | B5 |
| Depth of Market | ⛔ blocked on book endpoint | B4 |
| Alerts (definitions ✅ / firing ⛔) | 🟡 | `src/server/alerts.rs`, `useAlerts` |

## Plan (sequenced by the roadmap: B2 alerts, B4 DOM, **B5 trading last**)

1. **Read-only account surface** — `BrokerCaps` + `GET /orders` `/positions`
   `/fills` `/balances`; enable `TradingPanel`.
   → [account-manager.md](account-manager.md)
2. **Paper order ticket** — `POST /orders` (market/limit/stop, TIF), risk gate →
   kill-switch → paper broker; idempotency keys as `/commands`; order/fill
   events on `/events` SSE. → [order-ticket-dom.md](order-ticket-dom.md)
3. **On-chart trading** — order/position lines, execution arrows, quick ticket.
   → [chart-trading.md](chart-trading.md)
4. **Depth of Market** — ladder off the B4 book endpoint.
   → [order-ticket-dom.md](order-ticket-dom.md)
5. **Alerts end-to-end** — server-side firing (B2). → [alerts.md](alerts.md)

**Done when:** a paper order round-trips order ticket → risk gate → paper
broker → fill → position → Account Manager **and chart line** with the
kill-switch honored at every step, every UI affordance is driven by
`BrokerCaps`, and live submission remains unbuilt.
