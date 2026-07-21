# Product tiers — Advanced Charts vs Trading Platform vs us

> Mirrors TV docs: **Product comparison** (top-nav) — TV ships two licensed
> tiers of the same widget. Sources:
> [product-comparison](https://www.tradingview.com/charting-library-docs/latest/getting_started/product-comparison/) ·
> [Compare libraries matrix](https://www.tradingview.com/free-charting-libraries/).

![Product tiers](product-tiers.svg)

## TV feature surface

Three products share one codebase lineage:

| Product | What it is | Size |
|---|---|---|
| **Lightweight Charts** | Free, Apache-2.0, client-side series renderer; no indicators, no toolbars; you push data in | 35 KB |
| **Advanced Charts** | Licensed widget: full chart UI, 15 chart types, 100+ indicators, 110+ drawings, datafeed-pull model | 670 KB |
| **Trading Platform** | Advanced Charts **plus** trading, multi-chart layouts, watchlist/details/news widgets, DOM, account manager; licensed to brokers | 900 KB |

**We effectively build the Trading Platform tier** — on top of Lightweight
Charts as our renderer (the same base TV grew from). The matrix below is TV's
own comparison with a third column for us.

### Feature matrix (TV rows verbatim, grouped as on the page)

Us column: status + owning folder. Legend as in [README](../README.md).

| Feature | Adv. Charts | Trading Platform | Us |
|---|:-:|:-:|---|
| **Interactivity** | | | |
| Zoom / scroll / mouse-wheel | ✓ | ✓ | ✅ lightweight-charts |
| Right-click menu | ✓ | ✓ | ✅ `contextMenuRegistry` |
| **Chart types** | | | |
| Candles · bars · area · line · baseline · columns | ✓ | ✓ | ✅ ([03-chart](../03-chart/README.md)) |
| Hollow candles · line w/ markers · step line · HLC area · high-low | ✓ | ✓ | 🟡 03-chart per-style plan |
| Heikin Ashi · Renko · line break · Kagi · point & figure · volume candles | ✓ | ✓ | ⛔ 03-chart (client-side transforms) |
| **Technical analysis** | | | |
| Symbol comparison / multi-series overlay | ✓ | ✓ | ⛔ 03-chart compare |
| 110+ drawing tools | ✓ | ✓ | 🟡 24/97 ([05-drawings](../05-drawings/README.md)) |
| 100+ technical indicators | ✓ | ✓ | 🟡 25/107 ([04-indicators](../04-indicators/README.md)) |
| Indicator templates | ✓ | ✓ | ⛔ [07-storage](../07-storage/README.md) |
| Custom indicators | ✓ | ✓ | ✅ `indicatorRegistry` |
| **Price scaling** | | | |
| Up to 8 price scales | ✓ | ✓ | 🟡 left+right today (03-chart) |
| Log · percent · inverted · auto · manual · indexed-100 · locked | ✓ | ✓ | 🟡 log/auto ✅, rest 03-chart |
| Bar countdown | ✓ | ✓ | ⛔ 03-chart |
| **Time intervals & ranges** | | | |
| Custom intervals S/M/H/D/W/Mo/Y (incl. seconds) | ✓ | ✓ | 🟡 minutes+ ✅; seconds 02-datafeed |
| Date range / go-to-date | ✓ | ✓ | ✅ `RangeBar` + go-to-date |
| **Events on chart** | | | |
| Marks on bars / events on time scale | ✓ | ✓ | ⛔ marks ([02-datafeed](../02-datafeed/README.md)) |
| **Styling** | | | |
| Color themes · custom chart/drawing/indicator/toolbar colors · font | ✓ | ✓ | ✅ theme tokens ([customization.md](customization.md)) |
| **Multi-chart layouts (sync)** | | | |
| Cursor · symbol · interval · time · drawings sync | ✓* | ✓ | ⛔ 10 layout codes + sync ([06-shell](../06-shell/README.md)) |
| **Trading** — *Trading Platform only* | | | |
| Orders/positions on chart · trading history on chart | ✗ | ✓ | ⛔ [08-trading](../08-trading/README.md) |
| Order ticket · custom order dialogs · buy/sell widget | ✗ | ✓ | ⛔ 08-trading |
| Order types · brackets · account & position tracking | ✗ | ✓ | 🔷 engine has orders; UI 08-trading |
| Depth of market (DOM) | ✗ | ✓ | ⛔ 08-trading |
| **Widget bar** — *Trading Platform only* | | | |
| Watchlist (sorting, multiple lists) | ✗ | ✓ | 🟡 `WatchlistPanel`; multi-list 06-shell |
| Details / Data window | ✗ | ✓ | ✅ RightRail panels |
| News (RSS, API, by symbol/exchange/type) | ✗ | ✓ | ⛔️ext 06-shell |

\* Advanced Charts syncs only within its single-widget scope; the
multiple-chart layout module is Trading Platform.

## Our state

We already sit *between* the tiers: the Advanced-Charts core (chart, types,
indicators, drawings, theming) is the 🟡 bulk of this plan tree, and the
Trading-Platform additions (trading UI, widget bar, multi-chart, news) are
whole planned folders (06, 08). Licensing rows are moot — we reimplement
natively, no TV license, no closed bundle.

## Plan

1. **Track tier labels in the plan tree** — each folder README already carries
   the feature rows above; this file is the cross-tier index. Update the Us
   column as statuses change (same legend, no new machinery).
2. **Tier gate as feature flags** — TV sells the trading tier as a separate
   SKU; for us it is just `featureRegistry` flags (`trading`, `widget-bar`,
   `multi-chart`) so a "charts-only" profile remains one config away
   ([configuration.md](configuration.md)).
3. **Renderer honesty** — rows where lightweight-charts (our base) lacks the
   TV feature natively (Japanese chart types, 8 scales, marks) are called out
   in their owning folders as overlay/transform work, not renderer options.

**Done when:** every ✓ row in the Trading Platform column has an Us status
other than ⛔ with an owning folder, and switching the `trading` +
`widget-bar` + `multi-chart` flags off yields a working Advanced-Charts-tier
profile.
