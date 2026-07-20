// Shared chart configuration types, kept out of Chart.tsx so toolbars/menus can
// import them without pulling in the chart component.

import type { DrawToolId } from './drawToolRegistry'

// The chart-type set is defined by the chartTypeRegistry; re-exported here so
// toolbars/menus keep importing it from one place.
export type { ChartType } from './chartTypeRegistry'

/** One indicator instance placed on the chart (a registry def + its params). */
export interface ActiveIndicator {
  instanceId: string
  defId: string
  params: Record<string, number>
}

export interface IndicatorConfig {
  items: ActiveIndicator[]
  showVolume: boolean
}

export const DEFAULT_INDICATORS: IndicatorConfig = {
  items: [{ instanceId: 'sma-default', defId: 'sma', params: { period: 20 } }],
  showVolume: true,
}

/** OHLC readout under the crosshair, for the Details panel / chart legend. */
export interface Crosshair {
  time?: number
  open?: number
  high?: number
  low?: number
  close?: number
  volume?: number
}

/** A drawing tool id — the tool set is defined by the drawToolRegistry. */
export type DrawTool = DrawToolId
