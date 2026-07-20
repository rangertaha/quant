// Chart-type registry — the top toolbar's type switch and the chart's main-
// series construction both derive from this one list, mirroring the indicator/
// panel/drawing-tool registries. A type declares how it looks (glyph/title),
// what data it consumes (`shape`), and how to add its lightweight-charts series
// (`addTo`, palette-aware). Adding a chart type = one entry here.

import {
  AreaSeries,
  BarSeries,
  CandlestickSeries,
  LineSeries,
  type IChartApi,
  type ISeriesApi,
} from 'lightweight-charts'
import type { Palette } from './themes'

export type ChartType = 'candles' | 'line' | 'area' | 'bars'

export type MainSeries = ISeriesApi<'Candlestick' | 'Bar' | 'Line' | 'Area'>

// A hex color with an alpha suffix, for translucent area fills.
const alpha = (hex: string, a: string) => `${hex}${a}`

export interface ChartTypeDef {
  id: ChartType
  glyph: string
  title: string
  /** Lower sorts first on the toolbar. */
  order: number
  /** Whether the series consumes OHLC bars or a single value per point. */
  shape: 'ohlc' | 'value'
  /** Add the configured main series to the chart from the active palette. */
  addTo: (chart: IChartApi, p: Palette) => MainSeries
}

export const CHART_TYPES: ChartTypeDef[] = [
  {
    id: 'candles',
    glyph: '▮',
    title: 'Candles',
    order: 10,
    shape: 'ohlc',
    addTo: (chart, p) =>
      chart.addSeries(CandlestickSeries, {
        upColor: p['--up'],
        downColor: p['--down'],
        borderVisible: false,
        wickUpColor: p['--up'],
        wickDownColor: p['--down'],
      }),
  },
  {
    id: 'bars',
    glyph: '⊢',
    title: 'Bars',
    order: 20,
    shape: 'ohlc',
    addTo: (chart, p) => chart.addSeries(BarSeries, { upColor: p['--up'], downColor: p['--down'] }),
  },
  {
    id: 'line',
    glyph: '╱',
    title: 'Line',
    order: 30,
    shape: 'value',
    addTo: (chart, p) => chart.addSeries(LineSeries, { color: p['--accent'], lineWidth: 2 }),
  },
  {
    id: 'area',
    glyph: '◹',
    title: 'Area',
    order: 40,
    shape: 'value',
    addTo: (chart, p) =>
      chart.addSeries(AreaSeries, {
        lineColor: p['--accent'],
        topColor: alpha(p['--accent'], '66'),
        bottomColor: alpha(p['--accent'], '05'),
        lineWidth: 2,
      }),
  },
]

const BY_ID = new Map(CHART_TYPES.map((c) => [c.id, c]))

/** A chart-type def by id, falling back to candles for an unknown id. */
export function chartTypeById(id: ChartType): ChartTypeDef {
  return BY_ID.get(id) ?? CHART_TYPES[0]
}

/** Toolbar chart types in display order. */
export function toolbarChartTypes(): ChartTypeDef[] {
  return [...CHART_TYPES].sort((a, b) => a.order - b.order)
}
