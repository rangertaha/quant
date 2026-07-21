# Order Ticket + Depth of Market

> Mirrors TV docs: **Trading Platform → Order Ticket, Depth of Market,
> trading primitives** (on-chart Buy/Sell, order/position lines).

The order ticket is the dialog that builds an order; the DOM is the price
ladder beside the chart. Both are **paper-only** here: the ticket's single
target is the paper broker, every submission goes through the risk gate and
kill-switch, and live submission stays unbuilt by policy
([README](README.md)). The DOM is display-first — it needs the B4 book
endpoint before it can render anything real.

![Order ticket and DOM wireframe](order-ticket-dom.svg)

## TV feature surface

- **Order ticket** — side, order type (market/limit/stop/stop-limit), qty,
  limit/stop price, TIF (GTC/IOC/FOK/day), brackets (take-profit/stop-loss),
  `previewOrder` cost/margin preview, confirm step.
- **On-chart trading** — quick Buy/Sell buttons at the bid/ask
  (`Alt+Shift+B`), draggable order/position lines, context-menu trade actions.
- **Depth of Market** — bid/ask ladder with sizes, click-to-place at a level,
  drag orders on the ladder, spread row, totals.

## Our state

| Piece | Status | Where |
|---|---|---|
| `OrderPanel` (fleet commands with idempotency keys) | 🟡 commands, not orders | `OrderPanel.tsx`, `POST /commands` |
| Risk gate + kill-switch in front of execution | ✅ | engine, `/account` |
| Paper `POST /orders` | ⛔ | B5 |
| Order ticket dialog / on-chart Buy-Sell | ⛔ | B5 |
| Internal L2 books (Kraken/Binance/Polymarket/Kalshi) | ✅ internal only | `MarketData::Book` streams |
| Book endpoint (`GET /book/{symbol}` snapshot + stream) | ⛔ | B4 |
| DOM panel | ⛔ blocked on B4 | — |

## Plan — Order Ticket (B5, paper only)

1. **`POST /orders`** — body: symbol, side, type (`market`/`limit`/`stop`),
   qty, price fields, TIF (`gtc`/`ioc`/`day`), client idempotency key (same
   scheme as `/commands`). Pipeline is fixed: **risk gate → kill-switch check
   → paper broker**; rejection returns the reason. `DELETE /orders/{id}`
   cancels a working paper order. No live path exists.
2. **Ticket dialog** — opened from the Trading tab, chart context menu, and
   `Alt+Shift+B` (quick ticket prefilled at bid/ask). Fields mirror the route;
   footer always shows a **PAPER** badge + estimated cost; disabled with the
   kill-switch reason when tripped. Registered in `commandRegistry`.
3. **On-chart primitives** — working paper orders and open positions drawn as
   horizontal lines with qty tags (drag-to-modify = `DELETE` + re-`POST` under
   one idempotency key); rendered like alert lines, listed in the object tree.
4. **Later (post-B5)** — bracket orders (SL/TP children), stop-limit, and an
   order preview endpoint; each still paper-only and risk-gated.

**Done when:** `Alt+Shift+B` places a paper market order that appears as a
chart line and an Account Manager row, a tripped kill-switch blocks the ticket
with its reason shown, and no code path can reach a live venue.

## Plan — Depth of Market (blocked on B4)

1. **B4 first** — expose the internal `MarketData::Book` stream as
   `GET /book/{symbol}` (snapshot) + SSE/WS stream (deltas). Owned by the
   datafeed area; this file only consumes it.
2. **DOM panel** — a `panelRegistry` entry: centered ladder, asks above /
   bids below a spread row, size bars scaled to max level, cumulative totals
   column, recenter-on-last button. Works read-only for any keyless venue
   (Kraken/Binance) with no broker configured.
3. **Click-to-place (later, after the ticket ships)** — clicking a price level
   opens the paper ticket prefilled with that limit price; working paper
   orders show as markers on their ladder row. Same risk-gated paper pipeline,
   nothing DOM-specific about execution.

**Done when:** the DOM shows live depth for a keyless venue off the B4
endpoint, and clicking a level opens the prefilled paper ticket.
