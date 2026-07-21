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
  /** Hidden from the chart (Object Tree eye toggle) without losing its config. */
  hidden?: boolean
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

/** The chart's drawing model lives in drawings.ts; re-exported for one import site. */
export type { Drawing } from './drawings'

/** Sticky, chart-wide drawing toggles (the left rail's control strip). */
export interface DrawToggles {
  /** Snap new/edited anchors to the nearest OHLC. */
  magnet: boolean
  /** Stay on the active tool after placing (don't revert to cursor). */
  keepDrawing: boolean
  /** Ignore clicks on drawings (no select/edit). */
  locked: boolean
  /** Hide all drawings without deleting them. */
  hidden: boolean
}

export const DEFAULT_TOGGLES: DrawToggles = {
  magnet: false,
  keepDrawing: false,
  locked: false,
  hidden: false,
}

/** Per-chart display settings (the "Chart settings" dialog). */
export interface ChartSettings {
  /** Price axis mode. */
  scaleMode: 'normal' | 'log' | 'percent'
  /** Price precision (decimals); 0 = auto. */
  precision: number
  /** Show the background grid. */
  grid: boolean
}

export const DEFAULT_CHART_SETTINGS: ChartSettings = {
  scaleMode: 'normal',
  precision: 0,
  grid: true,
}
