// Shared chart configuration types, kept out of Chart.tsx so toolbars/menus can
// import them without pulling in the chart component.

export type ChartType = 'candles' | 'line' | 'area' | 'bars'

export interface IndicatorConfig {
  smaPeriods: number[]
  emaPeriods: number[]
  rsiPeriod: number | null
  showVolume: boolean
}

export const DEFAULT_INDICATORS: IndicatorConfig = {
  smaPeriods: [20],
  emaPeriods: [],
  rsiPeriod: null,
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

export type DrawTool = 'cursor' | 'crosshair' | 'hline' | 'trend' | 'clear'
