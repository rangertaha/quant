// Chart-type registry — the top toolbar's type switch and the chart's main-
// series construction both derive from this one list, mirroring the indicator/
// panel/drawing-tool registries. A type declares how it looks (glyph/title),
// what data it consumes (`shape`), and how to add its lightweight-charts series
// (`addTo`, palette-aware). Adding a chart type = one entry here.

import {
  AreaSeries,
  BarSeries,
  BaselineSeries,
  CandlestickSeries,
  HistogramSeries,
  LineSeries,
  LineType,
  type IChartApi,
  type ISeriesApi,
  type UTCTimestamp,
} from 'lightweight-charts'
import type { Bar } from '../types'
import type { Palette } from './themes'
import { columnsData, highLowData } from './chartTransforms'

export type ChartType =
  | 'candles'
  | 'hollow'
  | 'heikin'
  | 'bars'
  | 'highlow'
  | 'line'
  | 'step'
  | 'area'
  | 'baseline'
  | 'columns'

// Chart.tsx's mainRef is typed to this exact union, so it must stay in sync and
// must not include 'Histogram'. The Columns type uses a histogram series and
// casts it to this type in addTo — Chart.tsx only ever calls setData/removeSeries
// on it, which are shape-agnostic at runtime.
export type MainSeries = ISeriesApi<'Candlestick' | 'Bar' | 'Line' | 'Area' | 'Baseline'>

// A hex color with an alpha suffix, for translucent area fills.
const alpha = (hex: string, a: string) => `${hex}${a}`

// Read a live theme color off :root (applyTheme writes every palette var there).
// The columns/high-low types color per point from the *data*, so their up/down
// tints can't ride on series options the way candles and bars do — we sample the
// current theme inside onData, which re-runs on every theme switch, keeping the
// per-point colors in sync without threading the palette through toData.
const themeColor = (name: '--up' | '--down') =>
  getComputedStyle(document.documentElement).getPropertyValue(name).trim()

// Map raw bars to the point array a given series expects. Split out so each
// chart-type def can pick the transform it needs (OHLC passthrough, close-only
// value, or the Heikin Ashi smoothing that rewrites every candle).
const ohlcData = (bars: Bar[]) =>
  bars.map((b) => ({ time: b.time as UTCTimestamp, open: b.open, high: b.high, low: b.low, close: b.close }))
const valueData = (bars: Bar[]) => bars.map((b) => ({ time: b.time as UTCTimestamp, value: b.close }))

/** Heikin Ashi: averaged candles that smooth trend by folding in prior state. */
export function heikinData(bars: Bar[]) {
  const out: { time: UTCTimestamp; open: number; high: number; low: number; close: number }[] = []
  let prevOpen = 0
  let prevClose = 0
  for (let i = 0; i < bars.length; i++) {
    const b = bars[i]
    const close = (b.open + b.high + b.low + b.close) / 4
    const open = i === 0 ? (b.open + b.close) / 2 : (prevOpen + prevClose) / 2
    out.push({
      time: b.time as UTCTimestamp,
      open,
      close,
      high: Math.max(b.high, open, close),
      low: Math.min(b.low, open, close),
    })
    prevOpen = open
    prevClose = close
  }
  return out
}

export interface ChartTypeDef {
  id: ChartType
  glyph: string
  title: string
  /** Lower sorts first on the toolbar. */
  order: number
  /** Add the configured main series to the chart from the active palette. */
  addTo: (chart: IChartApi, p: Palette) => MainSeries
  /** Map raw bars to this series' point array (OHLC, value, or Heikin Ashi). */
  toData: (bars: Bar[]) => unknown[]
  /** Optional post-setData tuning (e.g. baseline needs its level from the data). */
  onData?: (series: MainSeries, bars: Bar[]) => void
}

export const CHART_TYPES: ChartTypeDef[] = [
  {
    id: 'candles',
    glyph: '▮',
    title: 'Candles',
    order: 10,
    toData: ohlcData,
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
    id: 'hollow',
    glyph: '▯',
    title: 'Hollow candles',
    order: 15,
    toData: ohlcData,
    // Hollow candles: up bars drawn as outline-only (transparent body), down
    // bars filled — the border always carries the color.
    addTo: (chart, p) =>
      chart.addSeries(CandlestickSeries, {
        upColor: 'rgba(0,0,0,0)',
        downColor: p['--down'],
        borderVisible: true,
        borderUpColor: p['--up'],
        borderDownColor: p['--down'],
        wickUpColor: p['--up'],
        wickDownColor: p['--down'],
      }),
  },
  {
    id: 'heikin',
    glyph: '◨',
    title: 'Heikin Ashi',
    order: 18,
    toData: heikinData,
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
    toData: ohlcData,
    addTo: (chart, p) => chart.addSeries(BarSeries, { upColor: p['--up'], downColor: p['--down'] }),
  },
  {
    id: 'highlow',
    glyph: '↕',
    title: 'High-low',
    order: 22,
    // Collapsed candlesticks: body = low→high, zero-length wicks (see highLowData).
    toData: (bars) => highLowData(bars),
    addTo: (chart, p) =>
      chart.addSeries(CandlestickSeries, {
        upColor: p['--up'],
        downColor: p['--down'],
        borderVisible: false,
        // Wicks would double up on the body edges, so hide them.
        wickUpColor: 'rgba(0,0,0,0)',
        wickDownColor: 'rgba(0,0,0,0)',
      }),
    // Body direction is low→high (always "up"), so recolor per bar by the real
    // close-vs-open using the live theme.
    onData: (series, bars) =>
      (series as ISeriesApi<'Candlestick'>).setData(
        highLowData(bars, themeColor('--up'), themeColor('--down')),
      ),
  },
  {
    id: 'line',
    glyph: '╱',
    title: 'Line',
    order: 30,
    toData: valueData,
    addTo: (chart, p) => chart.addSeries(LineSeries, { color: p['--accent'], lineWidth: 2 }),
  },
  {
    id: 'step',
    glyph: '⌐',
    title: 'Step line',
    order: 35,
    // Same close-only points as line; the staircase is a series style, not data.
    toData: valueData,
    addTo: (chart, p) =>
      chart.addSeries(LineSeries, { color: p['--accent'], lineWidth: 2, lineType: LineType.WithSteps }),
  },
  {
    id: 'area',
    glyph: '◹',
    title: 'Area',
    order: 40,
    toData: valueData,
    addTo: (chart, p) =>
      chart.addSeries(AreaSeries, {
        lineColor: p['--accent'],
        topColor: alpha(p['--accent'], '66'),
        bottomColor: alpha(p['--accent'], '05'),
        lineWidth: 2,
      }),
  },
  {
    id: 'baseline',
    glyph: '▚',
    title: 'Baseline',
    order: 50,
    toData: valueData,
    // Baseline colors above/below a reference level, TradingView-style. The
    // level is the mean close of the loaded range, set once the data lands.
    addTo: (chart, p) =>
      chart.addSeries(BaselineSeries, {
        baseValue: { type: 'price', price: 0 },
        topLineColor: p['--up'],
        topFillColor1: alpha(p['--up'], '44'),
        topFillColor2: alpha(p['--up'], '05'),
        bottomLineColor: p['--down'],
        bottomFillColor1: alpha(p['--down'], '05'),
        bottomFillColor2: alpha(p['--down'], '44'),
      }),
    onData: (series, bars) => {
      if (!bars.length) return
      const mean = bars.reduce((a, b) => a + b.close, 0) / bars.length
      series.applyOptions({ baseValue: { type: 'price', price: mean } })
    },
  },
  {
    id: 'columns',
    glyph: '▊',
    title: 'Columns',
    order: 45,
    // Volume-style histogram of the close; direction tint applied in onData.
    toData: (bars) => columnsData(bars),
    // Histogram isn't in MainSeries' union (Chart.tsx's ref excludes it), so cast;
    // Chart.tsx only setData/removeSeries on it, which are runtime shape-agnostic.
    addTo: (chart, p) => chart.addSeries(HistogramSeries, { color: p['--accent'] }) as unknown as MainSeries,
    // Tint each column up/down (close-vs-prior-close) from the live theme.
    onData: (series, bars) =>
      (series as unknown as ISeriesApi<'Histogram'>).setData(
        columnsData(bars, themeColor('--up'), themeColor('--down')),
      ),
  },
]

// Deferred: Renko, Line Break, Kagi, Point & Figure.
// ---------------------------------------------------------------------------
// These four are *price-driven*, not time-driven: a new brick/line/box is
// emitted only when price moves by a threshold, so consecutive columns collapse
// or skip wall-clock time entirely. lightweight-charts' built-in series all plot
// against a monotonic time scale — feeding them re-timed, aggregated points would
// misplace every other series (volume, indicators, drawings) that shares the axis,
// and would still not reproduce Renko's fixed-height bricks, Kagi's variable line
// thickness, or P&F's stacked X/O columns. Doing them correctly needs either:
//   • a custom ISeriesPrimitive / ICustomSeriesPaneView that owns its own layout
//     and renderer (v5 supports custom series via addCustomSeries), or
//   • a synthetic horizontal scale built from brick/box indices instead of time,
//     kept on a dedicated pane so it doesn't corrupt the shared time axis.
// Rather than fake them with mis-timed candles, they're left out until one of
// those paths is built. The transforms (bar stream → brick/line/box stream) would
// live in chartTransforms.ts; only the rendering is the missing piece.

const BY_ID = new Map(CHART_TYPES.map((c) => [c.id, c]))

/** A chart-type def by id, falling back to candles for an unknown id. */
export function chartTypeById(id: ChartType): ChartTypeDef {
  return BY_ID.get(id) ?? CHART_TYPES[0]
}

/** Toolbar chart types in display order. */
export function toolbarChartTypes(): ChartTypeDef[] {
  return [...CHART_TYPES].sort((a, b) => a.order - b.order)
}
