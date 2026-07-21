# Design references — look & feel targets

Curated screenshots live in [`docs/.imgs/`](../../../.imgs/) (this file's
"images" are those screenshots — no wireframe needed). They set the visual
bar: **dense, dark, professional terminal** — information-forward, no
consumer-app whitespace. What each reference teaches us:

## Institutional crypto terminal (`screenshots/…Trading Platform MAIN.webp`)

Multi-venue L1 grid (per-symbol bid/RFQ/offer tiles with spread-depth bars),
left watchlist with sparklines + % chips, bottom blotter (Orders/Trades/
Positions/Balances tabs, per-venue rows, strategy column, fill-progress bars).
Borrow:
- **Tile boards** — a grid of per-symbol quote tiles is a dashboard panel type
  ([09-dashboards](../09-dashboards/README.md)), fed by `useQuotes`/`useBook`.
- **Blotter pattern** — our Account Manager tables (08) should read like this:
  compact rows, colored side chips, inline progress, per-venue accounts.
- **Spread-depth heat bars** inside tables — a `<DataTable>` cell renderer.

## Fund portfolio dashboards (`portfolio-hierarchy…`, `portfolio-position-detail…`)

Stat header (Net Assets / Accum / MTD / YTD / Today PnL with signed colors),
three synced time-series panels with range brushes, hierarchical
portfolio→sub-portfolio tree table with per-row PnL/AROR columns; position
detail view with grouping chips ("By Venue", "By Underlying", custom saved
views), exposure/margin tables, side rail of trades/funding events. Borrow:
- This *is* the target for our **Runs/Bots/Account dashboards** — stat tiles +
  `<SeriesRenderer>` panels + `<DataTable>` tree mode, all in 09-dashboards.
- **Saved grouping chips** = saved table views (a `<DataTable>` config the
  layout document persists).
- Tree tables need a `<DataTable>` **hierarchy mode** (expand/collapse rows) —
  added to its contract.

## tastyworks (`OrderEntry1.png`, `window.jpg`, `lvxY1iB.png`)

Options chain/curve/analysis modes, on-curve BUY/SELL badge markers
(drag-to-restrike), strategy pills (LONG/PUT/CALENDAR), bottom order builder
with strikes/width/qty steppers and a hot REVIEW & SEND action, POP/Delta/
Theta/Max-P&L stat strip. Borrow:
- **On-chart interactive badges** — validates the `<OverlayCanvas>`
  order-line layer design (08): draggable, labeled, colored by side.
- **Stat strip under the chart** — a compact horizontal stat-tile row
  component (09 viz type), reused above the blotter.
- **Order builder ergonomics** — stepper-heavy, keyboard-first ticket (08).
- Options-specific views are ⏸ until an options venue lands (Kalshi/Polymarket
  binaries are the near analogue).

## TradingView article shots (`ZqzW…avif`, `AAPL-….png`, `image-28.png`, `eeac…png`)

Canonical TV chart chrome — already fully covered by folders 01–07; keep as
side-by-side comparison material when polishing `Chart.tsx` visuals.

## Rules extracted (bind the theme, 01-widget)

1. Dark is the primary theme; every reference is dark. Light stays supported
   but dark is the design target.
2. Signed values are always colored (green/red) **and** signed (+/-) — color
   never carries meaning alone.
3. Density: compact row heights, 10–11px metadata type, information over
   chrome; whitespace is not a feature in a terminal.
4. Sparklines and micro-bars belong inside tables (`<DataTable>` cell
   renderers), not beside them.
5. Action colors (BUY/SELL, REVIEW & SEND) are reserved — nothing else may use
   them (`--side-buy`, `--side-sell`, `--action-hot` theme tokens).

**Done when:** the theme tokens encode rules 1–5 and each borrowed pattern
above is either in a component contract ([components.md](components.md)) or an
area plan.
