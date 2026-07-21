# Order Ticket + Depth of Market

> Mirrors TV docs: **Trading Platform → Order Ticket, Depth of Market**
> (order types, durations, brackets, preview, DOM widget).

The order ticket is the dialog that builds an order; the DOM is the price
ladder beside the chart. Both are **paper-only** here: the ticket's single
target is the paper broker, every submission goes through the risk gate and
kill-switch, and live submission stays unbuilt by policy
([README](README.md)). The DOM is display-first — it needs the B4 book
endpoint before it can render anything real.

![Order ticket and DOM wireframe](order-ticket-dom.svg)

## TV feature surface

- **Order types** — `OrderType` enum: `Limit=1`, `Market=2`, `Stop=3`,
  `StopLimit=4`; availability gated per-broker by `supportMarketOrders` /
  `supportLimitOrders` / `supportStopOrders` / `supportStopLimitOrders`.
  `Side`: `Buy=1`, `Sell=-1`. `OrderStatus`: `Canceled=1`, `Filled=2`,
  `Inactive=3`, `Placing=4`, `Rejected=5`, `Working=6`.
- **Durations (TIF)** — broker declares a `durations` array of
  `OrderDurationMetaInfo` (`name`, `value`, `default`, `hasDatePicker`,
  `hasTimePicker`, `supportedOrderTypes`); standard values `DAY`, `GTC`,
  `GTT`, `IOC`, `FOK`, `DTC`. Shown for limit/stop/stop-limit by default;
  `supportModifyDuration` allows editing on a working order.
- **Quantity** — presets + step from `InstrumentInfo` (`minTick`, `lotSize`,
  `units` label); `showQuantityInsteadOfAmount`, `supportEditAmount`.
- **Brackets** — take-profit/stop-loss (`supportOrderBrackets`), entered as
  **price, % or money** (ellipsis-menu setting; `supportCryptoBrackets` adds
  money/% inside TP/SL sections), pips for forex; `supportMultipleExitLevels`
  for laddered exits, `supportAddBracketsToExistingOrder` for working orders.
  Trailing stop is its own flag (`supportTrailingStop`).
- **Preview step** — `supportPlaceOrderPreview` / `supportModifyOrderPreview`
  insert a confirm page: `previewOrder(order)` returns `OrderPreviewResult`
  (sections of label/value rows — est. cost, fees, margin — plus `warnings`,
  `errors`, and a `confirmId` that must accompany the real `placeOrder`).
- **Customization** — `getOrderDialogOptions(symbol)` returns
  `OrderDialogOptions { customFields?: TradingDialogCustomField[], showTotal?,
  maxExitLevelsCount? }`; custom fields are checkbox / combobox /
  text-with-checkbox metainfos (`inputType`, `id`, `title`, `items` /
  `placeHolder`, initial `value`, `saveToSettings?`) whose values round-trip
  as `customFields: CustomInputFieldsValues` on `PreOrder` → `PlacedOrder`.
  `customUI.showOrderDialog` replaces the dialog wholesale; the host's
  `defaultDropdownMenuActions` feeds `setButtonDropdownActions` (toolbar
  dropdown next to the buy/sell buttons).
- **Depth of Market** — `dom_widget` featureset + `supportLevel2Data`; data
  via `subscribeDepth`/`unsubscribeDepth` (`DOMData` = bid/ask
  `DOMLevel {price, volume}` arrays + `snapshot` flag). Ladder is
  price-static (price moves through a fixed scale), with buy/sell buttons,
  a qty control, **group/regroup prices** (aggregate adjacent levels),
  cumulative totals, click-a-level to place, drag working orders between
  levels (`cancelOrders` required), `showPricesWithZeroVolume`.

## TV order types → our wire format

`PreOrder` is the ticket's output and `placeOrder`'s input; `PlacedOrder` is
what `orders()` returns and `orderUpdate` pushes. Mapped onto our paper model:

### `PreOrder` → `POST /orders` body

| TV `PreOrder` field | Ours |
|---|---|
| `symbol` | `symbol` |
| `type: OrderType` | `type`: `market` / `limit` / `stop` (`stop_limit` post-B5) |
| `side: Side` | `side`: `buy` / `sell` |
| `qty: number` | `qty` |
| `limitPrice?` / `stopPrice?` | `limit_price` / `stop_price` |
| `duration?: OrderDuration` | `tif`: `gtc` / `ioc` / `day` (no date/time picker until `gtt`) |
| `takeProfit?` / `stopLoss?` | bracket child prices (post-B5) |
| `trailingStopPips?` / `stopType?` / `guaranteedStop?` | never — the caps stay false |
| `exitLevels?: ExitLevel[]` | not planned (`supportMultipleExitLevels` false) |
| `isClose?` | implied by position Close/Reverse counter-orders |
| `customFields?: CustomInputFieldsValues` | `custom` — risk-gate ticket fields (below) |
| `currentQuotes?: Required<Pick<TradingQuotes, "ask"\|"bid">>` | `seen_price` — the quote shown at submit, so the risk gate can enforce max slippage against it |

### `PlacedOrder` → paper order row (`GET /orders` + SSE `order` event)

`PlacedOrder` extends `PlacedOrderBase` + `CustomFields`; enums as above.

| TV `PlacedOrder` field | Ours |
|---|---|
| `id` | `id` (server-assigned; submit idempotency key echoed alongside) |
| `symbol` / `qty` / `type` / `side` | same names, string enums |
| `status: OrderStatus` | `working` / `filled` / `partially_filled` / `cancelled` / `rejected` |
| `filledQty?` / `avgPrice?` | `filled_qty` / `avg_price` |
| `limitPrice?` / `stopPrice?` | `limit_price` / `stop_price` |
| `parentId?` / `parentType?` | `parent_id` / `parent_type` once brackets land (post-B5) — a bracket child points at its parent order or position |
| `duration?` | `tif` |
| `takeProfit?` / `stopLoss?` | bracket prices on the parent row (post-B5) |
| `trailingStopPips?` / `stopType?` / `guaranteedStop?` / `exitLevels?` | never |
| `message?: OrderOrPositionMessage` | `reason` — risk-gate / kill-switch verdict verbatim on `rejected` rows |
| `updateTime?` (unix ms) | `updated_at` |
| `customFields?` | `custom` echoed back |

The SSE `order` event carries this whole row (README's `orderUpdate`
semantics); no partial-patch variant until row volume demands it.

## Our state

| Piece | Status | Where |
|---|---|---|
| `OrderPanel` (fleet commands with idempotency keys) | 🟡 commands, not orders | `OrderPanel.tsx`, `POST /commands` |
| Risk gate + kill-switch in front of execution | ✅ | engine, `/account` |
| Paper `POST /orders` + preview | ⛔ | B5 |
| Order ticket dialog / quick ticket | ⛔ | B5 |
| Internal L2 books (Kraken/Binance/Polymarket/Kalshi) | ✅ internal only | `MarketData::Book` streams |
| Book endpoint (`GET /book/{symbol}` snapshot + stream) | ⛔ | B4 |
| DOM panel | ⛔ blocked on B4 | — |

## Plan — Order Ticket (B5, paper only)

1. **`POST /orders`** — body: symbol, side (`buy`/`sell`), type
   (`market`/`limit`/`stop`), qty, `limit_price`/`stop_price`, TIF
   (`gtc`/`ioc`/`day` — the subset of TV's durations the paper broker can
   honor; `gtt`/`fok` later if the sim gains them), client idempotency key
   (same scheme as `/commands`). Pipeline is fixed: **risk gate → kill-switch
   check → paper broker**; rejection returns the reason and the order lands
   as `rejected`. `DELETE /orders/{id}` cancels a working order. Status
   vocabulary mirrors TV's: `working` / `filled` / `partially_filled` /
   `cancelled` / `rejected` (no `placing` — paper acks synchronously).
   No live path exists.
2. **`POST /orders/preview`** — the same body through the **risk gate as a
   dry run**: returns est. cost/fees, resulting position, and the exact
   accept/reject verdict (with reason) *without* reaching the broker — our
   `previewOrder`, and a natural fit since the gate already computes the
   verdict. Ticket shows it as the confirm step; a `preview_id` echoes back
   on submit (TV's `confirmId`).
3. **Ticket dialog** — opened from the Trading tab, chart context menu, and
   `Alt+Shift+B` (quick ticket prefilled at bid/ask). Fields render from
   `BrokerCaps` (order types, TIFs) exactly as TV renders from config flags;
   footer always shows a **PAPER** badge + the preview verdict; disabled with
   the kill-switch reason when tripped. Registered in `commandRegistry`;
   quantity presets per symbol from `/symbols` metadata.
4. **Custom ticket fields = risk-gate knobs** — a declarative `ticketFields`
   list in the same registry entry, shaped like TV's
   `TradingDialogCustomField` (`id`, `inputType`, `title`, `items` /
   `placeHolder`, `saveToSettings`). First two concrete fields:
   `max_slippage` **combobox** (bps; the gate rejects when the simulated fill
   deviates from `seen_price` beyond it) and `reduce_only` **checkbox** (the
   gate rejects any size-increasing order). Values ride `custom` on
   `POST /orders`, are echoed on the order row, and are read *only* by the
   risk gate — TV's `customFields` round-trip with teeth. No wholesale dialog
   replacement (`customUI`): one ticket, always showing the PAPER badge.
5. **Later (post-B5)** — stop-limit; **brackets** as TP/SL child orders,
   entered as price or % (money/pips later), `supportOrderBrackets` +
   `supportPositionBrackets` flipped true in `BrokerCaps` when they land.
   Trailing stop stays `false` — deliberate non-goal. Each addition still
   paper-only and risk-gated.

**Done when:** `Alt+Shift+B` places a paper market order whose preview showed
the risk-gate verdict first, it appears as a chart line and an Account Manager
row, a tripped kill-switch blocks the ticket with its reason shown, and no
code path can reach a live venue.

## Plan — Depth of Market (blocked on B4)

1. **B4 first** — expose the internal `MarketData::Book` stream as
   `GET /book/{symbol}` (snapshot) + SSE/WS stream (deltas), i.e. TV's
   `subscribeDepth` with its `snapshot` flag. Owned by the datafeed area;
   this file only consumes it.
2. **DOM panel** — a `panelRegistry` entry: centered price-static ladder,
   asks above / bids below a spread row, size bars scaled to max level,
   cumulative totals column, recenter-on-last button, and a **group-levels
   control** (aggregate N ticks per row, client-side — TV's regroup button).
   Works read-only for any keyless venue (Kraken/Binance) with no broker
   configured; zero-volume rows shown (price-static scale needs them).
3. **Click-to-place (later, after the ticket ships)** — clicking a price
   level opens the paper ticket prefilled with that limit price; working
   paper orders show as markers on their ladder row; dragging a marker =
   cancel + re-place at the new level under one idempotency key. Same
   risk-gated paper pipeline, nothing DOM-specific about execution.

**Done when:** the DOM shows live depth for a keyless venue off the B4
endpoint with level grouping working, and clicking a level opens the
prefilled paper ticket.
