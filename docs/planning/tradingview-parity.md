# TradingView Charting Library parity — replication plan

**Goal:** replicate the features and components of the [TradingView Charting
Library](https://www.tradingview.com/charting-library-docs/latest/introduction)
in React for the Tauri desktop app (`ui/`), building on what already exists.

**Approach:** the app is *not* starting from zero — it already mirrors a large
part of the TradingView UI with its own registries (`chartTypeRegistry`,
`indicatorRegistry`, `drawToolRegistry`, `panelRegistry`) over `lightweight-charts`
(2D — a SciChart-based 3D view was tried and removed), fed by the `quant serve`
HTTP API (our "datafeed"). This is
a **gap analysis**: each TradingView area is tagged ✅ done / 🟡 partial / ⬜
missing, with the concrete work to close it. Everything must keep the app's
principle: **query real data, never hardcode** (see the UI real-data audit).

---

## 1. Chart types

| TradingView | Status | Plan |
|---|---|---|
| Candles, Hollow candles, Bars, Line, Area, Baseline, Heikin Ashi | ✅ (11 types: + Step, Columns, High-Low, Line-with-markers) | — |
| Renko, Line Break | ✅ | `chartTypeRegistry` entries (`chartTransforms.ts`): ATR-boxed Renko with a per-series frozen box (polling/replay no longer reshuffles bricks) + N-line-break. Both use a `syntheticTime` flag so drawings/volume/indicators are suppressed on the re-timed axis. A box-size/reversal-method params dialog is still open. |
| Kagi, Point-and-Figure | ⬜ | Add as `chartTypeRegistry` entries following the Renko/Line Break pattern — a `toData(bars)` that re-buckets by price/box-size, plus per-type params (box size, reversal, method: ATR/traditional). |
| Symbol comparison (overlay N symbols, session/tz-normalized) | ⬜ | A "compare" overlay: fetch a second symbol's bars, add a normalized (percent or price) line series on the same pane. Needs multi-series-on-one-pane support + a compare menu (mirrors the indicator menu). |
| Extended hours / session shading | ⬜ | Backend must expose session metadata per instrument (we have none today — crypto is 24/7). Defer until a session-bearing venue lands. |

## 2. Drawing / annotation tools

Have **35** tools (cursor/crosshair/dot, trend/ray/extended/h-line/h-ray/v-line,
parallel channel, flat-top/bottom, fib retracement, rect/ellipse/circle,
arrows, text/price-label/callout/flag, measure, price-range, magnet, lock,
hide, remove). TradingView ships **110+**. Gaps, by family:

| Family | Status | Plan (add to `drawToolRegistry`) |
|---|---|---|
| Fibonacci suite | 🟡 (retracement only) | Fib **extension, fan, arc, time zones, channel, wedge, speed-resistance fan/arc, circles**. Each is a geometry over 2–3 anchor points; reuse the anchor/drag machinery. |
| Gann | ⬜ | Gann **box, square, fan, fixed**. |
| Elliott / patterns | ⬜ | Elliott impulse/correction, **XABCD, ABCD, head-and-shoulders, triangle, three-drives, cyclic lines**. Pattern tools = N labelled anchors + a validated shape. |
| Pitchfork | ⬜ | Andrews, Schiff, modified Schiff, inside pitchfork. |
| Position / projection | ⬜ | **Long/short position** (entry/stop/target with R:R), **forecast, bars-pattern, ghost-feed**, price/date-and-price range variants. |
| Brushes / shapes | 🟡 | **Brush/highlighter (freehand), polyline, path, arc, curve**, plus signpost/emoji/sticker annotations. |
| Object tree + templates | 🟡 (tree panel done, templates not started) | A **drawings/studies tree panel** (see §3) — ✅ `ObjectTreePanel.tsx` (select/toggle-visibility/delete; reorder/lock/jump-to not yet) — + save/apply **drawing templates** (style presets) and **line-tool templates** (⬜). |

Machinery to add once, reused by all: multi-anchor drag, per-tool settings
dialogs (the `DrawStyleBar` covers line style; patterns need more), snapping,
and template persistence.

## 3. UI components & panels

| TradingView component | Status | Plan |
|---|---|---|
| Top toolbar (symbol, interval, chart type, indicators, compare, layout, settings, screenshot, fullscreen) | ✅ (`TopToolbar`) | Add **compare**, **screenshot/export**, **fullscreen** buttons. |
| Left drawing toolbar | ✅ (`ToolRail`) | Grow with the new tool families (§2), grouped flyouts. |
| Legend (OHLC + indicators, per-series show/hide/settings) | ✅ (`ChartLegend`) | Add per-indicator legend rows with eye/settings/delete (currently OHLC + change only). |
| Data window (values at crosshair) | ✅ (`DataWindowPanel`) | — (already real-bar-derived). |
| Symbol search / selection | ✅ (`SymbolSearch`) | — (queries `/search`). Add exchange/type facets when the catalogue carries metadata. |
| Interval/timeframe picker + range bar | ✅ (`RangeBar` + toolbar) | — |
| Watchlist | 🟡 (`Watchlist`, client-derived quotes) | `/quote` now serves live L1 bid/ask/mid/spread (§7) — wire the Watchlist onto it instead of client-derived daily-bar quotes; add columns, sorting, groups (flagged colors). |
| Details / symbol info | 🟡 (`DetailsPanel`, client-side aggregates) | Fundamentals/metadata need a backend route; keep client aggregates until then. |
| News feed | ⬜ | Needs an external news source (keyed) — **blocked** on a data source; leave as an honest placeholder (already dimmed in `RightRail`). |
| **Object tree** (studies + drawings hierarchy) | 🟡 | `ObjectTreePanel.tsx`: list active indicators and drawings, select/toggle-visibility/delete. Drives off the existing `IndicatorConfig` + drawings state. Reorder/lock/jump-to not yet implemented. |
| Multi-chart layouts (2/3/4-up) | 🟡 (`LayoutMenu`, `ChartPane`) | Add **crosshair/symbol/interval sync** across panes and a linked-group model. |
| Replay | ✅ (`ReplayBar`) | — |
| Command palette | ✅ (`CommandPalette`) | — |
| Context menu | ✅ (`ChartContextMenu`) | Grow entries as features land. |
| Settings (chart/appearance/scales/theme) | ✅ (`ChartSettingsModal`, `AppearancePanel`, themes) | Add per-scale (log/percent/regular), session/timezone once backend supports. |

## 4. Technical indicators / studies

Have **41** (SMA/EMA/WMA/HMA/DEMA/TEMA, VWAP, BBands + %B/Bandwidth, RSI,
StochRSI, MACD, Stoch, ATR, Momentum, ROC, CCI, WilliamsR, AO, UO, OBV, MFI,
CMF, ADX, SuperTrend, PSAR, Keltner, Donchian, StdDev, CMO, Fisher, Coppock,
Ichimoku, Pivot Points, ZigZag, Aroon, Vortex, TRIX, DPO, Envelopes).
TradingView ships **100+**. Remaining high-value gaps:

- **Volume Profile / VPVR**, **KST**, **Elder-Ray/Force Index**, **Chaikin
  Osc**, **Ease of Movement**, **linear regression channel**,
  **standard-error bands**, **volume-weighted variants**,
  **moving-average ribbons** (multiple MAs — distinct from Envelopes, done).
- **Custom study editor**: TradingView lets users write JS studies. We already
  have the Rhai script host (server-side indicators). Plan: surface a **custom
  indicator** path — either compute client-side from a small DSL, or add a
  `GET /indicators/{kind}` engine study (the route exists) and render it, closing
  the client-vs-engine parity gap the audit flagged.

Each indicator = one `indicatorRegistry` entry (`compute(bars, params)` +
pane/overlay + style). Mechanical to add; prioritize by usage.

## 5. Widget / API surface

| Capability | Status | Plan |
|---|---|---|
| Theming (dark/light, custom) | ✅ (themes + `AppearancePanel`) | — |
| Save/load chart layout | ✅ | A named **layout document** (symbol, interval, chart type, indicators, drawings, panes, tools — `lib/layouts.ts`) — save-as/open/rename/delete, autosaved to localStorage, plus native export/import to a standalone `.json` file (`lib/layoutIO.ts`). A backend `POST/GET /layouts` for cross-device sync is still open (B3). |
| Chart snapshot / export (PNG) | ✅ | Toolbar/palette button; lightweight-charts `takeScreenshot()` composited with the drawings overlay canvas → PNG download. |
| Custom studies | 🟡 | See §4 custom study editor. |
| Multi-chart layouts | 🟡 | See §3. |
| Alerts | 🟡 (`AlertsPanel`, client-side crossing eval) | `/quote` is live now (§7) — the remaining backend gap is server-side alert *firing* off it (today the client evaluates crossings itself); price/indicator/drawing-cross conditions. |
| Trading terminal / order ticket / DOM / account manager | 🟡 (`TradingPanel` disabled, `AccountPanel`, `OrderPanel`) | Order ticket needs a safe execution path (paper via the risk gate) — a real backend feature, tracked separately; DOM needs L2 quote streaming (we now have keyless L2 books for Coinbase-less venues — wire a DOM panel off `MarketData::Book`). Account manager = positions/fills/balances endpoints (backend gap §7). |

## 6. Datafeed

TradingView requires a custom datafeed implementing `onReady`, `resolveSymbol`,
`getBars`, `subscribeBars`, `searchSymbols`, etc. Our equivalent is the
`QuantClient` over `quant serve` (`/bars`, `/symbols`, `/search`, `/indicators`,
SSE `/events`). ✅ for history + search; 🟡 real-time (`subscribeBars` ≈ polling +
SSE; a true streaming bars/quote/book channel is the backend gap in §7).

## 7. Backend dependencies (block several UI features)

Several TradingView features need data the server doesn't serve yet — track with
the UI work, don't fake it:

- ✅ **Live L1 quotes** — `serve` runs a resilient quote feed populating
  `/quote/{symbol}` (bid/ask/mid/spread; 404 only until the first tick).
  Remaining UI wiring: Watchlist and alert-firing still use client-derived
  daily-bar quotes/crossing-eval rather than this live feed.
- **L2 depth over HTTP/WS to the UI** — we now stream `MarketData::Book` for
  Kraken/Binance/Polymarket/Kalshi internally; expose a book endpoint/stream →
  DOM panel.
- **Positions / fills / balances** — for the account manager.
- **Order placement (paper)** — for the order ticket, gated through the risk gate.
- **Instrument metadata / sessions / news** — for Details, session shading, News.

---

## Roadmap (suggested order, each shippable)

1. ✅ **Layout persistence + screenshot export** — pure frontend, high value, no backend.
2. 🟡 **Object tree panel** ✅ done; per-indicator legend rows still open — organizes what already exists.
3. **Indicator pack** (Ichimoku, Pivots, ZigZag ✅ done; Volume Profile, linear-regression still open) — mechanical registry entries.
4. **Drawing-tool packs** (Fibonacci suite → Gann → pitchfork → patterns → position tools) — build the multi-anchor + template machinery once.
5. **Symbol comparison** + multi-chart sync — needs multi-series-on-pane + linked groups.
6. 🟡 **Renko / Line-break** ✅ done; **Kagi / P&F** still open — price-derived transforms.
7. **DOM panel** off the live L2 book (once a book endpoint is exposed).
8. **Backend-gated** (§7): live quotes → Watchlist/alerts; positions/fills → account manager; paper order ticket. Each is a backend feature tracked on its own.

Custom-study-editor and news feed are deferred (the former overlaps the Rhai host;
the latter needs a keyed external source).
