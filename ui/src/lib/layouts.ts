// Multi-chart layout registry — the grid options the workspace offers. Like the
// other registries, a layout is data: id, label, cell count, and the CSS grid
// template. Adding a layout is one entry here; the LayoutMenu and the grid both
// read it, so nothing else changes.

import type { ChartType, IndicatorConfig } from './chartConfig'
import { DEFAULT_INDICATORS } from './chartConfig'
import type { Range } from '../components/tv/RangeBar'
import type { Timeframe, Venue } from '../types'

export type LayoutId = '1' | '2h' | '2v' | '3' | '4'

export interface LayoutDef {
  id: LayoutId
  label: string
  /** How many chart panes this layout shows. */
  cells: number
  /** CSS grid-template-columns / -rows for the grid container. */
  cols: string
  rows: string
}

export const LAYOUTS: LayoutDef[] = [
  { id: '1', label: 'Single', cells: 1, cols: '1fr', rows: '1fr' },
  { id: '2h', label: 'Two columns', cells: 2, cols: '1fr 1fr', rows: '1fr' },
  { id: '2v', label: 'Two rows', cells: 2, cols: '1fr', rows: '1fr 1fr' },
  { id: '3', label: 'Three', cells: 3, cols: '1fr 1fr 1fr', rows: '1fr' },
  { id: '4', label: 'Grid (2×2)', cells: 4, cols: '1fr 1fr', rows: '1fr 1fr' },
]

export const layoutById = (id: LayoutId): LayoutDef =>
  LAYOUTS.find((l) => l.id === id) ?? LAYOUTS[0]

/** One chart pane's independent state within a layout. */
export interface PaneState {
  id: string
  symbol: string
  timeframe: Timeframe
  venue: Venue
  chartType: ChartType
  indicators: IndicatorConfig
  range: Range
}

/** A fresh pane cloning a symbol/venue (used when a layout grows). */
export function makePane(symbol: string, venue: Venue): PaneState {
  return {
    id: crypto.randomUUID(),
    symbol,
    timeframe: '1h',
    venue,
    chartType: 'candles',
    indicators: DEFAULT_INDICATORS,
    range: 'All',
  }
}

/** Grow/shrink the pane list to a layout's cell count, cloning the last pane. */
export function fitPanes(panes: PaneState[], cells: number): PaneState[] {
  if (panes.length === cells) return panes
  if (panes.length > cells) return panes.slice(0, cells)
  const grown = [...panes]
  const seed = panes[panes.length - 1]
  while (grown.length < cells) grown.push(makePane(seed.symbol, seed.venue))
  return grown
}
