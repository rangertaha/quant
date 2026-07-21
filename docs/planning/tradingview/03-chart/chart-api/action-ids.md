# ActionId catalogue — the complete `executeActionById` id set

> Mirrors TV docs: **API → enums → `ActionId`** — all **174 members** (149
> `Chart.*`, 5 `ObjectsTree.*`, 14 `Trading.*`, 6 `Watchlist.*`). Split out of
> [../chart-api.md](../chart-api.md) per the nesting rule. String values are
> the dotted forms shown; enum member names are the same words un-dotted
> (`Chart.Undo` ↔ `ChartUndo`).

![ActionId families to action registry mapping](action-ids.svg)

Legend for **Ours**: ✅ behavior ships today (needs an addressable id) ·
🟡 partial · ⛔ behavior not built · → specced in that doc · ⛔ext blocked on
external data. Our planned id (`chart.*`/`scale.*`/`pane.*`…) is listed where
the mapping is direct.

## Chart — core, layout, dialogs

| TV id | Ours |
|---|---|
| `Chart.Undo` / `Chart.Redo` | ⛔ `chart.undo` / `chart.redo` → [06-shell](../../06-shell/README.md) undo-redo |
| `Chart.ChangeTimeZone` | ⛔ `chart.setTimezone` → [scales.md](../scales.md) |
| `Chart.SetSession` | ⛔ext (24/7 crypto) → [chart-types.md](../chart-types.md) |
| `Chart.MoveChartInLayout` (+`.Back` / `.Forward`) | ⛔ multi-chart layouts → [06-shell](../../06-shell/README.md) |
| `Chart.OpenTableView` | ⛔ tabular bars view (nice-to-have after `exportData`) |
| `Chart.DataWindow.Show` | ✅ `panel.dataWindow` — RightRail panel |
| `Chart.ObjectTree.Show` | ⛔ `panel.objectTree` → [05-drawings](../../05-drawings/README.md) |
| `Chart.AddSymbolToWatchList` | ✅ `watchlist.add` — RightRail watchlist |
| `Chart.AddIndicatorToAllCharts` / `Chart.ApplyIndicatorsToAllCharts` | ⛔ multi-chart → [06-shell](../../06-shell/README.md) |
| `Chart.Dialogs.ShowChangeSymbol` | ✅ `dialog.symbolSearch` |
| `Chart.Dialogs.ShowChangeInterval` | ✅ `dialog.interval` |
| `Chart.Dialogs.ShowCompareOrAddSymbol` | ⛔ → [06-shell](../../06-shell/README.md) F5 |
| `Chart.Dialogs.ShowGeneralSettings` (+`.LegendTab` / `.ScalesTab` / `.SymbolTab`) | ✅ `dialog.chartSettings` (`ChartSettingsModal`); tab-targeting ⛔ |
| `Chart.Dialogs.ShowGoToDate` | ⛔ `chart.gotoDate` (Alt+G) → [scales.md](../scales.md) |
| `Chart.Dialogs.ShowInsertIndicators` | ✅ `dialog.indicators` |
| `Chart.Dialogs.ShowSymbolInfo` | 🟡 Details panel exists; dialog form ⛔ |
| `Chart.CustomActionId` / `Chart.ExternalActionId` | ✅ by design — every registry entry *is* a custom action |

## Chart — crosshair & clipboard

| TV id | Ours |
|---|---|
| `Chart.Crosshair.LockVerticalCursor` | ⛔ `crosshair.lockVertical` (multi-chart sync cursor) |
| `Chart.Crosshair.PlusButton.DrawHorizontalLine` | ⛔ plus-button → [scales.md](../scales.md) |
| `Chart.Clipboard.CopySource` / `.CopyLineTools` / `.PasteSource` | ⛔ copy/paste drawings+studies → [05-drawings](../../05-drawings/README.md) |
| `Chart.Clipboard.CopyPrice` | ⛔ `chart.copyPrice` — cheap: crosshair price → clipboard |

## Chart — legend (12)

All → the legend row work in [04-indicators](../../04-indicators/README.md) F2;
each is one boolean in `ChartSettings.legend`.

| TV id | Ours |
|---|---|
| `Chart.Legend.ToggleSymbolVisibility` | ✅ symbol shown; toggle ⛔ |
| `Chart.Legend.ToggleOhlcValuesVisibility` | ✅ shown; toggle ⛔ |
| `Chart.Legend.ToggleBarChangeValuesVisibility` | ✅ shown; toggle ⛔ |
| `Chart.Legend.ToggleBarChangeColor` | ⛔ |
| `Chart.Legend.ToggleLastDayChangeValuesVisibility` | ⛔ needs prev-session close → [02-datafeed](../../02-datafeed/README.md) |
| `Chart.Legend.ToggleVolumeVisibility` | 🟡 volume pane exists; legend row ⛔ |
| `Chart.Legend.ToggleIndicatorTitlesVisibility` / `.ToggleIndicatorValuesVisibility` / `.ToggleIndicatorArgumentsVisibility` | ⛔ per-indicator legend rows (F2) |
| `Chart.Legend.TogglePriceSourceVisibility` | ⛔ (needs symbology `price_source`) |
| `Chart.Legend.ToggleOpenMarketStatusVisibility` | ⛔ market-status badge → [README](../README.md) |

## Chart — lines & marks

| TV id | Ours |
|---|---|
| `Chart.Lines` (submenu root) | ⛔ `chart.lines` submenu |
| `Chart.Lines.ToggleSeriesPriceLineVisibility` | ✅ `priceLineVisible` set; toggle ⛔ |
| `Chart.Lines.ToggleSeriesPrevCloseLineVisibility` | ⛔ needs prev close |
| `Chart.Lines.ToggleBidAskLinesVisibility` | ⛔ needs quote stream → [02-datafeed](../../02-datafeed/README.md) |
| `Chart.Lines.ToggleHighLowLinesVisibility` | ⛔ session high/low primitive |
| `Chart.Lines.ToggleAverageLineVisibility` | ⛔ |
| `Chart.Lines.TogglePrePostMarketPriceLineVisibility` | ⛔ext sessions |
| `Chart.Marks.ToggleVisibility` | ⛔ `marks.toggle` → [02-datafeed](../../02-datafeed/README.md) marks |
| `Chart.SessionBreaks.ToggleVisibility` | ⛔ext → [chart-types.md](../chart-types.md) |

## Chart — pane controls (7)

All map 1:1 onto the planned `pane.*` actions (chart-api.md Plan 4).

| TV id | Ours |
|---|---|
| `Chart.PaneControls.CollapsePane` / `.RestorePane` | ⛔ `pane.collapse` / `pane.restore` |
| `Chart.PaneControls.MaximizePane` / `.MinimizePane` | ⛔ `pane.maximize` / `pane.minimize` |
| `Chart.PaneControls.MovePaneUp` / `.MovePaneDown` | ⛔ `pane.moveUp` / `pane.moveDown` |
| `Chart.PaneControls.DeletePane` | 🟡 removing the indicator removes its pane; direct `pane.delete` ⛔ |

## Chart — price scale (15 core + 10 labels + 6 per-series)

Modes/invert/auto are ✅native in lightweight-charts (→ [../chart-api.md](../chart-api.md) mapping table); the ids and menus are the gap → [scales.md](../scales.md).

| TV id | Ours |
|---|---|
| `Chart.PriceScale.ToggleRegular` / `.ToggleLogarithmic` / `.TogglePercentage` | ✅ modes wired; ids ⛔ (`scale.setRegular` / `scale.toggleLog` / `scale.togglePercent`) |
| `Chart.PriceScale.ToggleIndexedTo100` | ⛔ `scale.toggleIndexed` |
| `Chart.PriceScale.ToggleInvertScale` | ⛔ `scale.toggleInvert` |
| `Chart.PriceScale.ToggleAutoScale` / `.ToggleAutoScaleSeriesOnly` | ✅ auto default; toggles ⛔ |
| `Chart.PriceScale.ToggleCountdownToBarCloseVisibility` | ⛔ `scale.toggleCountdown` → [scales.md](../scales.md) |
| `Chart.PriceScale.ToggleAddOrderPlusButtonVisibility` | ⛔ → [08-trading](../../08-trading/README.md) |
| `Chart.PriceScale.Reset` | ✅ context-menu reset; id ⛔ (`scale.reset`) |
| `Chart.PriceScale.MoveToLeft` / `.MoveToRight` | ⛔ → [06-shell](../../06-shell/README.md) F5 |
| `Chart.PriceScale.MergeAllScales` (+`.ToLeft` / `.ToRight`) | ⛔ → F5 |
| `Chart.PriceScale.Labels` (submenu root) | ⛔ Labels ▸ submenu |
| `Chart.PriceScale.Labels.ToggleSymbolNameLabelsVisibility` | ⛔ |
| `Chart.PriceScale.Labels.ToggleSeriesLastValueVisibility` | ✅ `lastValueVisible` set; toggle ⛔ |
| `Chart.PriceScale.Labels.ToggleSymbolPrevCloseValueVisibility` | ⛔ needs prev close |
| `Chart.PriceScale.Labels.ToggleBidAskLabelsVisibility` | ⛔ needs quotes |
| `Chart.PriceScale.Labels.ToggleHighLowPriceLabelsVisibility` | ⛔ |
| `Chart.PriceScale.Labels.ToggleAveragePriceLabelVisibility` | ⛔ |
| `Chart.PriceScale.Labels.ToggleIndicatorsNameLabelsVisibility` / `.ToggleIndicatorsValueLabelsVisibility` | ⛔ |
| `Chart.PriceScale.Labels.ToggleNoOverlappingLabelsVisibility` | ⛔ |
| `Chart.Series.PriceScale.ToggleRegular` / `.ToggleLogarithmic` / `.TogglePercentage` / `.ToggleIndexedTo100` / `.ToggleInvertPriceScale` / `.ToggleAutoScale` | same six, addressed at the *series'* scale (legend/source menu) — ⛔, ride the same `scale.*` handlers with a scale-id argument |

## Chart — scales & time scale

| TV id | Ours |
|---|---|
| `Chart.Scales.Reset` | ✅ reset via context menu; id ⛔ (`scales.reset`) |
| `Chart.Scales.ToggleLockPriceToBarRatio` | ⛔ `scales.toggleLockRatio` → [scales.md](../scales.md) |
| `Chart.TimeScale.Reset` | ✅ (double-click / reset); id ⛔ (`timeScale.reset`) |

## Chart — sources (19: any series/study/drawing on the chart)

| TV id | Ours |
|---|---|
| `Chart.Source.ChangePriceScale` | ⛔ → F5 merge/pin work |
| `Chart.Source.MoveToPane` | 🟡 chosen at indicator-add time; move-later ⛔ |
| `Chart.Source.MoveToNoScale` / `.MoveToOtherScale` | ⛔ → F5 |
| `Chart.Source.MergeUp` / `.MergeDown` / `.UnmergeUp` / `.UnmergeDown` | ⛔ pane merge → F5 |
| `Chart.Source.VisualOrder` (+`.BringForward` / `.BringToFront` / `.SendBackward` / `.SendToBack`) | ⛔ z-order → [05-drawings](../../05-drawings/README.md) object tree |
| `Chart.Source.IntervalsVisibility` (+`.All` / `.Current` / `.CurrentAndAbove` / `.CurrentAndBelow`) | ⛔ per-interval drawing visibility → [05-drawings](../../05-drawings/README.md) |
| `Chart.Source.ResetInputPoints` | ⛔ re-anchor a drawing → [05-drawings](../../05-drawings/README.md) |

## Chart — selected object (10)

| TV id | Ours |
|---|---|
| `Chart.SelectedObject.Show` / `.Hide` / `.Remove` | 🟡 delete ships (Del key + menu); show/hide ⛔ |
| `Chart.SelectedObject.ShowSettingsDialog` | ✅ drawing/indicator settings dialogs; shared id ⛔ |
| `Chart.SelectedObject.ToggleLocked` / `.ToggleAnchored` | ⛔ → [05-drawings](../../05-drawings/README.md) |
| `Chart.SelectedObject.InsertRowTable` / `.InsertColumnTable` / `.RemoveRowTable` / `.RemoveColumnTable` | ⛔ table drawing tool → [05-drawings](../../05-drawings/README.md) |

## Chart — indicators & line tools

| TV id | Ours |
|---|---|
| `Chart.Indicator.ShowSettingsDialog` | ✅ `indicator.settings` |
| `Chart.Indicator.AddFavorites` | ⛔ favorites → [06-shell](../../06-shell/README.md) |
| `Chart.RemoveAllIndicators` / `.RemoveAllIndicatorsAndLineTools` / `.RemoveAllLineTools` | 🟡 per-item remove ships; bulk ids ⛔ |
| `Chart.DrawingToolbar.ToggleVisibility` | ✅ ToolRail toggle |
| `Chart.FavoriteDrawingToolsToolbar.Hide` | ⛔ favorites toolbar → [06-shell](../../06-shell/README.md) |
| `Chart.ScrollToLineTool` | ⛔ object tree "reveal" → [05-drawings](../../05-drawings/README.md) |
| `Chart.LineTool.Clone` / `.NoSync` / `.SyncInLayout` | ⛔ → [05-drawings](../../05-drawings/README.md) |
| `Chart.LineTool.CreateLimitOrderFromState` | ⛔ → [08-trading](../../08-trading/README.md) |
| `Chart.LineTool.Templates` (+`.Apply` / `.ApplyDefaults` / `.SaveAs`) | ⛔ drawing templates → [07-storage](../../07-storage/README.md) |
| `Chart.LineTool.Toolbar.ChangeLineStyleToSolid` / `…Dashed` / `…Dotted` / `.ChangeFontSizeProperty` | 🟡 style edits in settings dialog; floating toolbar ⛔ → [05-drawings](../../05-drawings/README.md) |
| `Chart.LineTool.Pitchfork.ChangeTypeToOriginal` / `…Schiff` / `…ModifiedSchiff` / `…Inside` | ⛔ pitchfork variants → [05-drawings](../../05-drawings/README.md) |
| `Chart.LineTool.BarsPattern.ToggleFlipped` / `.ToggleMirrored` | ⛔ bars-pattern tool → [05-drawings](../../05-drawings/README.md) |
| `Chart.LineTool.Elliot.ChangeDegreeProperty` | ⛔ Elliott tools → [05-drawings](../../05-drawings/README.md) |
| `Chart.LineTool.RiskReward.Reverse` | ⛔ long/short position tool → [05-drawings](../../05-drawings/README.md) |

## ObjectsTree (5) · Trading (14) · Watchlist (6)

| TV id | Ours |
|---|---|
| `ObjectsTree.CreateGroup` · `.RenameItem` · `.RemoveItem` · `.ToggleItemVisibility` · `.ToggleItemLocked` | ⛔ object tree → [05-drawings](../../05-drawings/README.md) |
| `Trading.AddOrder` · `.EditOrder` · `.CancelOrder` · `.ClosePosition` · `.ModifyPosition` · `.ReversePosition` · `.TradeFromChart` · `.SellBuyButtonsToggleVisibility` · `.NoOverlapMode` · `.DOMPlaceLimitOrder` · `.DOMPlaceMarketOrder` · `.DOMPlaceStopOrder` · `.DOMPlaceStopLimitOrder` · `.CustomActionId` | → [08-trading](../../08-trading/README.md) (order ticket, DOM, on-chart trading) |
| `Watchlist.AddSymbol` · `.AddSymbolToSection` · `.AddSymbolToCompare` · `.AddSelectedSymbolsToCompare` · `.RemoveSection` · `.RenameSection` | 🟡 watchlist ships add/remove; sections + compare → [06-shell](../../06-shell/README.md) |

## Plan

The catalogue is the *checklist*, not the work: each ⛔/🟡 row lands with its
owning doc's milestone, registered under our `AppAction` id the moment the
behavior exists ([../chart-api.md](../chart-api.md) Plan 1). Rows marked ✅
are the first registration pass — pure renaming of existing closures to ids,
no new behavior.

**Done when:** every ✅/🟡 row above resolves through `executeAction(id)` with
correct `checked()` state; every ⛔ row is either registered or traceable to
the linked doc's own **Done when**; and adding a new action anywhere in the
app fails review unless it enters this catalogue's registry (one wiring,
three surfaces).
