# Pro-terminal features — borrowed from the best frameworks

Cross-cutting catalogue of features professional platforms (Bloomberg, TT,
Sierra Chart, Bookmap, thinkorswim/tastyworks, institutional crypto terminals)
have and TradingView's library doesn't. Each row names its source, what it's
**composed from** (catalogue components — nothing here adds bespoke
machinery), where it lands, and its data dependency.

![Pro features map](pro-features.svg)

## Command & navigation (Bloomberg)

| Feature | From | Composed of | Lands in |
|---|---|---|---|
| **Command bar** — `SYMBOL FUNC` codes (`BTC-USD DES` → details, `BTC-USD GIP` → chart, `RHAI` → script editor); every app/panel registers a shortcode | Bloomberg command line | `<CommandBar>` = `<PaletteList>` + a tiny parser over `commandRegistry` + `appRegistry` shortcodes | [10-apps](../10-apps/README.md) |
| **Universal link groups** — color groups (A/B/C/D) link *every* surface, not just charts: watchlist click retargets group-A chart, DOM, details, tape, apps — across detached windows | Bloomberg group linking | `appEvents` scoped by `groupId` over `BroadcastChannel`; a group-badge control in `<PanelFrame>` | extends F5 (06) |
| **Workspace replay clock** — bar replay drives *all* group-linked panels (blotter, tape, dashboards render as-of the replay cursor) | NinjaTrader market replay | replay time on the event bus; hooks accept `asOf` | extends replay (03/08) |

## Order flow & microstructure (Bookmap / Sierra / crypto terminals)

| Feature | From | Composed of | Data dep |
|---|---|---|---|
| **Time & Sales tape** panel/viz — colored prints, size buckets, block highlight | every pro terminal | `<DataTable>` streaming mode + `useTrades` | trades SSE (with **B4**) |
| **Depth chart** — cumulative bid/ask curve beside the DOM | crypto exchanges | `vizRegistry` type over `useBook` | **B4** |
| **Order-flow heatmap** — book-depth history as a time × price heatmap behind price | Bookmap | `heatmap` viz + `<OverlayCanvas>` layer | book-history capture → analysis DB (post-B4, [[data-platform]]) |
| **Volume profile / footprint per bar** | Sierra Chart | `<SeriesRenderer>` custom-series block | server trade aggregation (deferred with interval agg) |

## Trading ergonomics (TT / tastyworks — your `Order+Chains` gif)

| Feature | From | Composed of | Lands in |
|---|---|---|---|
| **Order chains / OCO / brackets as a sequence** — "if filled → place next / cancel sibling" chains, **paper-only through the risk gate** | TT order chains (the gif) | chain builder = `<SchemaForm>` steps + a small DAG view; engine = paper order `parentType:'chain'` state machine server-side; ties to the [[dag-bot-orchestration]] backlog | 08 (extends B5) |
| **Hotkey trading presets** — per-instrument qty/offset presets on keys, armed-mode guard | TT ladder ergonomics | `commandRegistry` bindings + `AppConfig` presets + risk-gate arming | 08 |
| **Basket / multi-leg tickets** | institutional | deferred to the [[arbitrage-support]] multi-leg work — noted, not scheduled | ⏸ |
| **Audio/squawk alerts** — sound + TTS on alert fire | thinkorswim squawk | notifier plugin + `appEvents` sound hook | 08 alerts (B2) |

## Crypto-native analytics (Coinglass / exchange pro UIs)

| Feature | Composed of | Data dep |
|---|---|---|
| **Funding-rate monitor** — per-venue funding table + history series (your position-detail screenshot's Funding rail); cross-venue funding spread view feeds the [[arbitrage-support]] backlog | `<DataTable>` + `timeseries` viz + `useQuery` | funding data from venue plugins → analysis DB (⛔ backend row) |
| **Open-interest / basis panels** — OI series, perp-spot basis | `vizRegistry` types over `useQuery` | same ingestion row |
| **Event-contract payoff curves** — probability/payoff diagrams for Kalshi/Polymarket binaries (our analogue of the tastyworks options curve screenshots) | `<SeriesRenderer>` payoff block + `<StatStrip>` | ✅ existing venue books/quotes |

## Desk analytics apps (TT / prop-desk journals — as 10-apps entries)

| Feature | From | Composed of |
|---|---|---|
| **Trade Journal / execution analytics** — slippage vs `seen_price`, fill quality by venue/hour, per-bot attribution | prop-desk journals | an app over `useQuery` (fills × bars) + `<DataTable>` + viz — pure **B7** consumer, zero new backend |
| **Risk Monitor** — live exposure/concentration/margin view, kill-switch front-and-center (your Risk Management screenshot) | institutional risk dashboards | app over `usePositions` + account state + risk-gate config; surfaces the gate's own limits as gauges |
| **Market clock** — session countdowns, funding timestamps, venue status | every desk | `<StatStrip>` + symbology sessions (⏸ until session data) |

## Desk utilities (everywhere)

| Feature | Composed of | Lands in |
|---|---|---|
| **CSV / clipboard export on every table** | `<DataTable>` built-in action (all consumers inherit) | components.md contract |
| **Saved table views** — grouping/column sets as named chips (your fund-dashboard screenshots) | `<DataTable>` config persisted in layout doc | 06/08/09 |
| **Sub-account aggregate views** | `<DataTable>` hierarchy mode over `usePositions` grouping | 08 |
| **Quote tile boards** (your terminal screenshot) | `quote-tiles` viz | 09 |

Rule unchanged: every row is **composition** — if a row seems to need a new
primitive, amend [components.md](components.md) first.

**Done when:** each row is either shipped under its named area/milestone or
explicitly ⏸ with its dependency named — none silently dropped.
