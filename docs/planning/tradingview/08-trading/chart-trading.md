# Chart Trading — order, position, and execution primitives

> Mirrors TV docs: **Trading Platform → Trading Primitives** + on-chart
> trading (buy/sell buttons, order/position lines, context-menu actions).

TradingView draws the trading state *on the chart*: working orders and open
positions as horizontal lines with buttons, executions as arrows, and quick
Buy/Sell buttons beside the legend. With a Broker API connected this happens
automatically; the same visuals are also exposed as a low-level primitives API
(`createOrderLine` / `createPositionLine` / `createExecutionShape`). Ours is an
**order-line overlay in the drawings layer** (05) fed by the B5 `/events` SSE
state — paper-only, risk-gated, kill-switch honored ([README](README.md)).

![Chart trading wireframe](chart-trading.svg)

## TV feature surface

- **Quick trade** — Buy/Sell buttons next to the legend at bid/ask
  (`sellBuyButtonsVisibility` watched value; instant-ticket shortcut
  `Alt+Shift+B`); bid/ask price lines on the chart;
  `silentOrdersPlacement` places without opening the ticket.
- **Order lines** (`createOrderLine` → `IOrderLineAdapter`) — horizontal line
  at the order price with price/qty/text pills and **modify + cancel buttons**;
  draggable to re-price. Full setter surface below.
- **Position lines** (`createPositionLine` → `IPositionLineAdapter`) — entry
  price line with qty + live P/L pill and **close / reverse buttons**;
  bracket (TP/SL) editing from the line when brackets are supported.
- **Execution shapes** (`createExecutionShape` → `IExecutionLineAdapter`) —
  buy/sell arrows at fill time/price.
- **Context menu** — broker adds items via `chartContextMenuActions`
  (host supplies `defaultContextMenuActions`: buy/sell at price under cursor).
- **Styling** — `trading_customization` block in the widget constructor
  (colors, fonts, line styles per primitive kind).

## TV adapter setter surface → our overlay props

Every TV setter chains (returns the adapter), pairs 1:1 with a getter, and
`remove()` destroys the primitive. Ours inverts control: lines are *derived
from SSE state*, so most TV setters become props computed by the overlay, and
per-line cosmetics collapse into theme tokens (our `trading_customization`).

### `IOrderLineAdapter` → `orderLine`

| TV setter / callback | Ours (`orderLine` overlay object) |
|---|---|
| `setPrice(number)` | `price` — set by drag; snaps back on risk-gate reject |
| `setQuantity(string)` | `qty` pill (TV takes a pre-formatted string; ours is numeric + the `formatQuantity` formatter) |
| `setText(string)` | label pill — "Limit Buy 0.25 @ 63,900" |
| `setTooltip` / `setModifyTooltip` / `setCancelTooltip` | hover titles on body / ✎ / ✕ (cancel tooltip carries "paper order") |
| `setEditable(bool)` / `setCancellable(bool)` | derived, never set by hand: status `working` ∧ `BrokerCaps.supportModifyOrderPrice` ∧ kill-switch clear |
| `setExtendLeft(bool)`, `setLineLength(n)`, `setLineLengthUnit('percentage'\|'pixel')`, `setLineStyle(n)`, `setLineWidth(n)` | fixed overlay geometry tokens (right-anchored, dashed = stop, solid = limit) |
| `setLineColor`, body trio `setBodyBackgroundColor`/`-BorderColor`/`-TextColor` + `setBodyFont` | theme tokens keyed by side (buy/sell), not per-line |
| quantity trio `setQuantityBackgroundColor`/`-BorderColor`/`-TextColor` + `setQuantityFont` | same theme tokens |
| cancel-button trio `setCancelButtonBackgroundColor`/`-BorderColor`/`-IconColor` | same theme tokens |
| `onMove([data,] cb)` | drag-end → `DELETE` + re-`POST` under one idempotency key |
| `onModify([data,] cb)` | ✎ → ticket prefilled |
| `onCancel([data,] cb)` | ✕ → `DELETE /orders/{id}` (confirm dialog = TV's host `showCancelOrderDialog`; there is no `onCancelWithModal` in TV) |
| `remove()` | unmount on terminal-status SSE event (`filled`/`cancelled`/`rejected`) |

### `IPositionLineAdapter` → `positionLine`

Same geometry/color/font setters as the order line (body + quantity trios),
plus close- and reverse-button color trios
(`setCloseButtonBackgroundColor`/`-BorderColor`/`-IconColor`,
`setReverseButton…`). The differences:

| TV setter / callback | Ours (`positionLine` overlay object) |
|---|---|
| `setPrice(number)` | `avgPrice` — never draggable (entry is a fact) |
| `setQuantity(string)` | net `qty` from the position event |
| `setText(string)` | live P/L pill, recomputed client-side per tick (TV's `plUpdate`) |
| `setTooltip` / `setProtectTooltip` / `setCloseTooltip` / `setReverseTooltip` | hover titles; protect = bracket editing, shown only when `supportPositionBrackets` lands (post-B5) |
| `onClose([data,] cb)` | **Close** → paper counter-order |
| `onReverse([data,] cb)` | **⇄** → counter-order at 2× qty (post-B5) |
| `onModify([data,] cb)` | edit brackets from the line (post-B5) |
| `remove()` | unmount when the position event nets to zero |

### `IExecutionLineAdapter` → `executionMark`

| TV setter | Ours (`executionMark` overlay object) |
|---|---|
| `setDirection(Direction)` (buy/sell) | `side` from the fill event |
| `setTime(number)` / `setPrice(number)` | fill coordinates |
| `setText(string)` / `setTooltip(string)` | "0.25 @ 64,410" (no `setQuantity` exists — qty rides the text) |
| `setArrowColor(string)` | side color from the theme |
| `setArrowHeight(number)` / `setArrowSpacing(number)` | fixed tokens |
| `setFont(string)` / `setTextColor(string)` | theme tokens |
| `remove()` | marks kept for the session; cleared on symbol switch |

## Our state

| Piece | Status | Where |
|---|---|---|
| Drawings layer + object tree (lines render, persist, list) | ✅ | 05-drawings, `drawToolRegistry` |
| Price-line rendering (used by alert lines plan, B2) | 🟡 mechanism exists | lightweight-charts price lines |
| Context-menu registry | ✅ | `contextMenuRegistry` |
| Order/position/fill state to draw from | ⛔ | B5 routes + `/events` SSE |
| Order-line overlay, quick-trade buttons, drag-to-modify | ⛔ | B5 step 3 |
| Live trading from the chart | ⛔ **by policy — stays unbuilt** | — |

## Plan (B5 step 3 — after the ticket and SSE events exist)

1. **`orderLineRegistry` overlay** — a drawings-layer overlay with three
   primitive kinds mirroring TV's adapters: `orderLine {price, qty, side,
   type, status}`, `positionLine {avgPrice, qty, side, pl}`,
   `executionMark {time, price, side, qty}`. Rendered with the same price-line
   machinery as alert lines; every object appears in the object tree under a
   "Trading" group. Internal API is setter-shaped (TV's `setPrice`/`setText`)
   so alerts, orders, and positions share one line component.
2. **Fed by state, not by hand** — the overlay subscribes to `/events` SSE
   order/fill/position events (same feed as the Account Manager): a working
   paper order materializes its line, a cancel removes it, a fill draws an
   execution arrow and updates/creates the position line. Position-line P/L
   re-computes client-side from the last streamed price (TV's `plUpdate`).
3. **Interactions — every one risk-gated paper**:
   - drag an order line = `DELETE` + re-`POST` at the new price under one
     idempotency key (our `onMove`); reject restores the line + shows reason;
   - **✕** button on the line = `DELETE /orders/{id}` (`onCancel`); pencil
     opens the ticket prefilled (`onModify`);
   - position-line **Close** = paper counter-order; **Reverse** = counter-order
     at 2× qty (post-B5, with `supportReversePosition` in `BrokerCaps`).
4. **Quick trade** — Buy/Sell buttons beside the legend showing bid/ask,
   opening the paper ticket prefilled (`Alt+Shift+B` = same quick ticket,
   already specced in [order-ticket-dom.md](order-ticket-dom.md)); a
   "silent placement" setting skips the ticket for one-click paper orders —
   still through preview-less `POST /orders`, so still risk-gated. Buttons
   carry the **PAPER** badge and are disabled (with reason) when the
   kill-switch is tripped or the symbol's venue has no paper pricing.
5. **Context menu** — `contextMenuRegistry` entries at the cursor price:
   "Buy … limit at 64,120", "Sell … limit at 64,120", "Add alert at 64,120"
   (ties into [alerts.md](alerts.md)) — our `chartContextMenuActions`.
6. **Settings + styling** — show/hide buy-sell buttons, show/hide
   order/position lines, silent placement: user settings persisted via
   07-storage (TV's watched values); line colors follow the app theme the way
   `trading_customization` would.

Live brokers never reach this overlay: with all order flags false in
`BrokerCaps`, no line, button, or menu item is ever created for them.

**Done when:** placing a paper order paints a draggable order line whose drag
re-prices through the risk gate (a rejection snaps it back with the reason),
its fill draws an execution arrow plus a position line with live P/L and a
working Close button, all three object kinds are listed in the object tree,
and a tripped kill-switch disables every on-chart trade affordance with its
reason shown.
