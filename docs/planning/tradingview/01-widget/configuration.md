# Configuration — widget constructor parity

> Mirrors TV docs: **Configuration** (widget constructor, featuresets, overrides).

![Configuration surface wireframe](configuration.svg)

## TV feature surface

- **Constructor options** — `symbol`, `interval`, `container`, `datafeed`,
  `locale`, `timezone`, `theme`, `autosize`, `saved_data`, `load_last_chart`,
  `auto_save_delay`, `studies_overrides`, `overrides`.
- **Featuresets** — ~200 named flags in `enabled_features` /
  `disabled_features` (`header_widget`, `left_toolbar`, `use_localstorage_for_settings`, …).
- **Overrides** — dot-path style overrides (`mainSeriesProperties.candleStyle.upColor`).

## Our state

- `lib/settings.ts` + `lib/chartConfig.ts` persist symbol/interval/type/theme —
  ✅ but scattered keys, not one document.
- Style options live in `ChartSettingsModal` + `AppearancePanel` + themes — ✅.
- No feature-flag surface, no override paths — ⛔.

## Plan

1. **`AppConfig` document** (one typed object):
   ```ts
   interface AppConfig {
     symbol: string; interval: string; chartType: string;
     theme: string; timezone: string; locale: string;
     features: Record<FeatureId, boolean>;   // featureRegistry
     panels: { right: PanelId[]; bottom: PanelId[] };
     autoSaveDelaySec: number; loadLastLayout: boolean;
   }
   ```
   Single source at boot; every scattered localStorage key migrates into it.
2. **`featureRegistry`** — flags we honor, each with an owner component:
   `top-toolbar`, `tool-rail`, `right-rail`, `bottom-tabs`, `legend`,
   `context-menu`, `trading`, `replay`, `command-palette`, `autosave`.
   Consumed via one `useFeature(id)` hook.
3. **Style overrides** — keep our approach (themes + settings modal) instead of
   TV's dot-paths; expose the same knobs (candle colors, wick, grid, background,
   scale text) as theme fields so a theme fully determines chart style.
4. **Defaults + reset** — "reset to defaults" in settings; config document
   versioned (`v` field) with migration on load.

**Done when:** deleting all localStorage yields a working default boot; every
shell region honors its flag; the config document round-trips through the
layout store (07-storage) unchanged.
