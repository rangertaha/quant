# TradingView Parity Roadmap

The complete feature plan for making the Quant desktop app (`ui/` + `src-tauri/`)
match TradingView Advanced Charts, plus our own trading/automation features.

Derived from a live analysis of `tradingview.com/chart` (DOM, network capture,
UI walkthrough) — the raw findings live in
[`desktop-app-plan.md`](./desktop-app-plan.md) (§TradingView reverse-engineering
and §TradingView feature catalog). This file is the **forward plan**.

## Architecture principle (non-negotiable)

Everything is **registry-driven and modular**. A feature is data, not wiring:
adding a chart type, indicator, drawing tool, or panel is **one entry in a
registry**, and the components render it with no code changes.

| Registry | Owns | Add a feature by |
|---|---|---|
| `lib/chartTypeRegistry.ts` | chart types + their bar→series transform | one `ChartTypeDef` |
| `lib/indicatorRegistry.ts` | indicators (`compute → NamedSeries[]`) | one `IndicatorDef` |
| `lib/drawToolRegistry.ts` + `lib/drawings.ts` | drawing tools + render/hit-test | one tool entry + one render case |
| `lib/panelRegistry.tsx` | right/bottom panels | one `PanelDef` |
| `server` (Rust) | datafeed, jobs, plugins, indicators (udwf) | hand-written registry entry |

New areas (alerts engine, layouts, screener) each get their **own registry** in
the same shape. No god-components, no hardcoded lists.

Status: ✅ done · 🟡 partial · 🔷 frontend-ready / backend missing · ⛔ backend greenfield

---

## 1. Chart core
| Feature | Status | Notes |
|---|---|---|
| Candles / Bars / Line / Area | ✅ | registry |
| Hollow candles / Heikin Ashi / Baseline | ✅ | Phase 1 |
| Renko / Line Break / Kagi / Point&Figure / Range | ⛔ | need bar-transform + backend agg; registry-ready |
| Columns / High-low / Step line | ✅ | client transforms (`chartTransforms.ts`) — 10 chart types total |
| Timeframes 1m–1d | ✅ | aligned to server (Phase 1) |
| Custom intervals / seconds / ticks / ranges | 🔷 | needs server tf support |
| Multi-pane (indicator sub-panes) | ✅ | lower-pane indicators |
| Log / % / indexed price scale | 🔷 | lightweight-charts options |
| Price-scale adjustments (splits/dividends) | ⛔ | backend `adj` |
| Currency / unit conversion | ⛔ | backend |
| Crosshair modes, magnet | ✅ | Phase 2 |
| On-chart OHLC legend | ✅ | ChartLegend |
| Bottom range bar (1D…All) + go-to-date + timezone | 🟡 | range ✅; go-to-date/timezone TODO |

## 2. Data & datafeed  *(the architectural backbone — see capture)*
| Feature | Status | Notes |
|---|---|---|
| History bars | ✅ | `GET /bars` (poll) |
| **Datafeed adapter** (resolve/getBars/subscribeBars) | ⛔ | the seam TradingView is built on |
| Realtime bar/quote stream | ⛔ | TV uses WS; replace 15s poll (WS or SSE) |
| Symbol catalogue `GET /symbols` | ⛔ | no route today |
| Symbol search / autocomplete `GET /search` | ⛔ | scanner-style |
| Symbol metadata (52w, sector, perf) | ⛔ | scanner `/symbol` → Details panel |
| Compare / add symbol overlay | 🔷 | multi-series |
| Watchlists (server-persisted + colors) | 🟡 | localStorage now |

## 3. Indicators
| Feature | Status | Notes |
|---|---|---|
| SMA/EMA/VWAP/Bollinger/RSI/MACD/Stoch/ATR | ✅ | Phase 1 |
| Built-in library — **25 shipped**, categorized (MA, Oscillators, Trend, Volatility, Volume): +WMA, HMA, Momentum, ROC, CCI, Williams %R, Awesome Osc, Ultimate Osc, OBV, MFI, CMF, ADX/DMI, Supertrend, PSAR, Keltner, Donchian, StdDev | 🟡 | one `IndicatorDef` each; toward the full ~100 (Aroon, Ichimoku, Vortex, …) |
| Server-computed indicators (udwf parity) | 🟡 | `/indicators/{kind}` exists (sma/ema), chart doesn't consume; expand + wire |
| Indicator settings dialog (inputs/style/visibility) | 🟡 | params ✅; style/visibility TODO |
| Indicator templates (save sets) | ⛔ | needs persistence |
| Strategies / Pine editor | ⛔ | our analogue = Rhai/bots |

## 4. Drawing tools
| Feature | Status | Notes |
|---|---|---|
| Lines/rays/hline/vline, rect, fib, text, measure | ✅ | Phase 2 |
| **21 tools** now: +parallel/flat channels, ellipse/circle, arrow/arrow-up/arrow-down, price label, callout, flag, price range | ✅ | grouped rail (cursors/lines/fib/shapes/annotation/tools) |
| Full taxonomy (~70: pitchforks, gann, patterns, elliott, more shapes, long/short position, volume profile, notes…) | 🔷 | registry + render case each (task #5) |
| Drag-move + endpoint edit | ✅ | move whole drawing or drag an anchor handle (`Chart.tsx`) |
| Per-drawing floating style toolbar | ✅ | `DrawStyleBar` — color swatch, line width, delete on the selected drawing |
| Persist drawings (per layout/symbol) | 🟡 | localStorage now → backend charts-storage |
| Object tree (list/select/toggle drawings) | ⛔ | right panel |

## 5. Alerts
| Feature | Status | Notes |
|---|---|---|
| Client price alerts | 🟡 | `useAlerts` (browser only) |
| Chart-anchored "Create alert" (price/indicator/drawing crossing) | ⛔ | needs alerts engine + backend route |
| Alert log / notifications / fire history | ⛔ | backend |

## 6. Workspace shell
| Feature | Status | Notes |
|---|---|---|
| Multi-chart grid layouts (1/2/3/4…) | ⛔ | Phase 3 |
| Save / load / manage layouts | ⛔ | backend charts-storage |
| Quick search / command palette (Cmd+K) | ✅ | `commandRegistry` + `CommandPalette` — list built from the other registries (symbols/intervals/chart types/indicators/tools) |
| Fullscreen | ⛔ | Tauri/browser API |
| Snapshot / image export | ⛔ | canvas export (TV uses chart-token) |
| Undo / redo | ⛔ | drawing+state history |

## 7. Right-side panels
| Feature | Status | Notes |
|---|---|---|
| Watchlist / Details | ✅ | panels |
| Data Window (values under crosshair) | ✅ | `DataWindowPanel` (registered, right slot) — OHLCV + every active indicator's value at the crosshair |
| Object tree | ⛔ | drawings + studies |
| Screener | ⛔ | backend scanner analogue |
| Calendar (economic/earnings) | ⛔ | backend |
| News (per-symbol) | ⛔ | backend news feed |
| Alerts panel | 🟡 | client-side |

## 8. Bar Replay
| Feature | Status | Notes |
|---|---|---|
| Interactive bar-by-bar replay (play/pause/step/speed) | ⛔ | client cursor over loaded bars first; backend replay stream later |
| (We already have batch backtest *runs*) | ✅ | RunsPanel |

## 9. Trading (on-chart)
| Feature | Status | Notes |
|---|---|---|
| **Broker / account selection** (Trading Panel dropdown) | 🔷 | backend has `PluginKind::Broker` + `coinbase_broker.rs`; no UI selection or `GET /brokers` route. NB: top-toolbar venue = *data source*, not broker |
| Trading Panel (bottom) — connect broker, account, balances | ⛔ | new panel |
| Buy/Sell buttons + DOM | 🟡 | OrderPanel exists; fleet-command only |
| Place/modify/cancel orders, positions, fills | ⛔ | backend order API |

## 10. Our differentiators (keep + surface)
| Feature | Status | Notes |
|---|---|---|
| Bots (list/source/hot-reload/actions) | ✅ | panels + API |
| Runs / backtest artifacts + live SSE | ✅ | RunsPanel |
| Jobs (verify/reconcile/backfill/backtest/sweep) | 🟡 | read-only; **wire submitJob** to launch from UI |
| Plugins config + Secrets | ✅ | panels + API |
| Rhai console | ✅ | panel |
| Account / kill-switch / fleet commands | ✅ | AccountPanel |

---

## Phased delivery plan

**✅ Phase 1 — Chart data & indicators parity** *(done)*
Timeframe fix; +Hollow/Heikin/Baseline; +VWAP/Bollinger/MACD/Stoch/ATR; multi-series engine.

**✅ Phase 2 — Drawing engine core** *(done)*
Canvas overlay, 10 tools, flyout groups, magnet/keep/lock/hide, per-symbol persistence.

**🟡 Phase 3 — Workspace shell** *(in progress, mostly frontend)*
Done: **quick-search / command palette (Cmd+K)** (`commandRegistry` + `CommandPalette`);
**Data Window panel** (`DataWindowPanel`). Remaining: multi-chart layouts + save/load;
symbol compare; fullscreen; snapshot export; timezone menu + go-to-date; undo/redo.

**Phase 4 — Backend datafeed (backbone)**
`GET /symbols` + `/search`; datafeed adapter contract; realtime stream (WS/SSE) to
replace polling; expand server indicator registry (udwf) + wire chart to it;
charts-storage-style persistence (drawings + layouts + templates); symbol-metadata
route; wire `submitJob` into the UI.

**🟡 Phase 5 — Drawing tools completion** *(task #5, in progress)*
Done: **drag-move + endpoint edit** (whole-drawing translate or per-anchor drag);
**floating style toolbar** (`DrawStyleBar` — color/width/delete); +11 tools (channels,
shapes, arrows, annotation) for **21 total**. Remaining: pitchforks, gann, patterns,
elliott, more shapes, positions, volume profile, notes; object tree panel.

**🟡 Phase 6 — Indicators completion** *(in progress)*
**25 built-ins** shipped and categorized (MA/Oscillators/Trend/Volatility/Volume).
Remaining: fill toward the full ~100; indicator settings (style/visibility); templates.

**Phase 7 — Alerts engine**
Chart-anchored create-alert (price/indicator/drawing crossing); backend alert routes;
fire log + notifications.

**Phase 8 — Replay & trading**
Interactive bar replay; **broker / account selection + a bottom Trading Panel**
(surfacing the existing Rust `PluginKind::Broker` / `coinbase_broker.rs`); on-chart
order placement/positions (backend order API); screener / calendar / news panels.

## Backend endpoint checklist (new work)
- `GET /symbols`, `GET /search?query=` — catalogue + autocomplete
- `GET /symbol/{sym}/meta` — 52w hi/lo, sector, perf (Details panel)
- datafeed: `GET /history` semantics + `GET /events`-style **quote/bar stream**
- `GET /indicators` expansion (RSI/MACD/BBands/ATR/VWAP/Stoch) via udwf
- `charts-storage`: `GET/PUT /layouts`, `/layouts/{id}/sources` (drawings+studies), templates
- `POST /alerts`, `GET /alerts`, alert fire stream
- `GET /brokers` — connectable brokers/accounts (backend `PluginKind::Broker`), for the Trading Panel's broker selection
- order API: `POST /orders`, `GET /positions`, `GET /fills`
- replay: `GET /replay` bar stream (post-MVP)
- expose existing `POST /jobs` in the UI (backfill/backtest/sweep launcher)

---

## Newly discovered (deep-dive 2026-07-20)
Full details in [`desktop-app-plan.md`](./desktop-app-plan.md) §Deep-dive discovery log.
Net-new UI to build, by phase:
- **Phase 3:** chart **right-click context menu** (`contextMenuRegistry`); **Chart
  Settings dialog** (tabs: Symbol/Status line/Scales/Canvas/Trading/Alerts/Events)
  + style **templates**; symbol-search **data-type filter** (Stocks/Crypto/Forex/…);
  interval menu **Ticks/Seconds/Ranges/custom** (UI now, backend agg later).
- **Phase 7:** alert dialog = Condition(+compound)/Trigger/Expiration/Message/
  Notifications; quick "Add alert" (Alt+A) from context menu.
- **Phase 8:** **Screener** panel (presets + sector/earnings filters + column sets);
  **Calendar** panel (Economic/Earnings/Dividends); on-chart quick **Buy/Sell/Add
  order** (Alt+Shift+B / Shift+T); **Events markers** (splits/divs/earnings on chart).
