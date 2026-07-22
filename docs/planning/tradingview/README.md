# TradingView Charting Library — Replication Plan

Full feature-replication plan for the [TradingView Charting Library / Trading
Platform](https://www.tradingview.com/charting-library-docs/latest/introduction)
in the Quant desktop app (`ui/` React + `src-tauri/`), structured to mirror the
library's own documentation areas. Each folder is one doc area; each file maps
TradingView's feature surface → our current state → the gap → the work.

**We are not embedding their library** (it requires a TradingView license and
ships closed bundles). We replicate its features natively: React +
`lightweight-charts` over `quant serve` as the datafeed, keeping the app's
registry architecture and its **real-data-only** rule. (A SciChart-based 3D
chart view was explored and then removed — the app is 2D-only.)

## Plan tree

| Area | Mirrors TV docs section | Contents |
|---|---|---|
| [`00-architecture/`](00-architecture/README.md) | — (ours: the component model) | six-layer React architecture, component catalogue (props contracts, hooks, stores, providers — TimeRange/LinkGroup/Crosshair — registries), composition matrix, backend contract, tech stack (zustand/TanStack/zod/Monaco…), testing strategy, quality budgets, pro-terminal features, design references (`docs/.imgs`) |
| [`01-widget/`](01-widget/README.md) | Get Started, Configuration, Customization | app shell, AppConfig, ~188-flag featureset catalogue, 56-option/82-method/40-event API surface, product tiers, overrides model, CSS vars, shortcuts, theming, localization |
| [`02-datafeed/`](02-datafeed/README.md) | Connecting Data | 16 datafeed methods field-level, ~50-field symbology, 17-field quotes, DOM contract, 10 datafeed contract rules, UDF ↔ routes, streaming (B1/B4/B6), marks |
| [`03-chart/`](03-chart/README.md) | UI Elements → Chart Area | 15 chart types w/ per-style params, price/time/pane APIs (✅native vs wrapper), nested [`chart-api/action-ids`](03-chart/chart-api/action-ids.md) (174 ActionIds), coordinate converters, legend, context menu |
| [`04-indicators/`](04-indicators/README.md) | UI Elements → Indicators, Custom Indicators | official 107-study catalogue (25 shipped), settings dialog, PineJS contract → renderer gaps |
| [`05-drawings/`](05-drawings/README.md) | UI Elements → Drawings | machinery, 97 verified `SupportedLineTools` names (24 shipped), Drawings API, groups, object tree |
| [`06-shell/`](06-shell/README.md) | UI Elements → Toolbars & Widget Bar | toolbar detail (facets/favorites/snapshots/undo-redo), watchlist/details/news contracts, 10 layout codes + sync, detached OS windows (beyond-TV) |
| [`07-storage/`](07-storage/README.md) | Saving and Loading Charts | layout document, TV REST + 18-method adapter contract, separate drawings, templates, settings |
| [`08-trading/`](08-trading/README.md) | Trading Platform | full `IBrokerTerminal` + host callbacks, BrokerCaps, account manager, order ticket/DOM, on-chart trading, alerts |
| [`09-dashboards/`](09-dashboards/README.md) | — (ours: Grafana model) | custom panels: `vizRegistry` × `QuerySpec` over the per-concern DBs (DataFusion `POST /query`), drag-grid `DashboardDoc`, shared time range + optional shared crosshair, placeable in grid/dock/window |
| [`10-apps/`](10-apps/README.md) | — (ours: workbench model) | app framework: `appRegistry` + `AppHost` (page/panel/cell/window surfaces), command-bar shortcodes, schema-driven apps; Rhai Studio, Entity Viewer/Editor, Backtest Lab, Jobs Runner |

Catalogue-style files stay single files while readable (≤ ~250 lines); a
component splits into its own nested sub-folder (same md + SVG pairing) once it
outgrows that.

**Component-first rule:** area folders 01–09 spec *what* to build (registry
entries, schemas, routes); *how* is always composition from the
[00-architecture](00-architecture/README.md) catalogue — its
[composition map](00-architecture/composition-map.md) is authoritative on
reuse, and its [backend contract](00-architecture/backend-contract.md) is
authoritative on what the server must provide. Nothing in 01–09 may ship a
private copy of a catalogued component.

Not applicable: **Mobile App Development** (we ship a Tauri desktop app) and
**framework tutorials** (we *are* the React implementation).

## Companion docs

- [`../tradingview-parity-roadmap.md`](../tradingview-parity-roadmap.md) — the
  **sequencing**: milestones F1–F6 / B1–B6, dependency order, done-when gates.
  This tree is the *what*; the roadmap is the *when*.
- [`../tradingview-parity.md`](../tradingview-parity.md) — earlier flat gap
  analysis; superseded by this tree for detail, kept for history.
- [`../desktop-app-plan.md`](../desktop-app-plan.md) — raw reverse-engineering
  captures of tradingview.com.

## Architecture principle (applies to every file here)

Everything is **registry-driven**: a feature is one entry in
`chartTypeRegistry` / `indicatorRegistry` / `drawToolRegistry` /
`panelRegistry` / `commandRegistry` / `contextMenuRegistry` (or a new registry
in the same shape), rendered by generic components with no code changes. Every
feature reads **real data from `quant serve`** — nothing hardcoded, nothing
faked. Anything that puts an object on a chart appears in the object tree;
anything persistent goes through the layout document (07-storage).

## Image convention

Every component plan file is accompanied by a **same-named SVG wireframe** next
to it (e.g. `01-widget/widget-shell.svg`), in the same light/dark stylesheet as
`docs/diagrams/`. The wireframe shows the component's layout, its existing vs.
planned parts (planned = dashed amber), and how data flows into it. One
exception: `00-architecture/design-references.md` — its images *are* the
reference screenshots in [`docs/.imgs/`](../../.imgs/).

## Status legend (used throughout)

✅ done · 🟡 partial · 🔷 frontend-ready, backend missing · ⛔ not started · ⛔️ext blocked on external data
