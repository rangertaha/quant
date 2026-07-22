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
import { columnsData, highLowData, hollowData, lineBreakData, renkoData } from './chartTransforms'

export type ChartType =
  | 'candles'
  | 'hollow'
  | 'heikin'
  | 'bars'
  | 'highlow'
  | 'renko'
  | 'linebreak'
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
  toData: (bars: Bar[], seriesKey?: string) => unknown[]
  /** Optional post-setData tuning (e.g. baseline needs its level from the data). */
  onData?: (series: MainSeries, bars: Bar[]) => void
  /** Price-derived types whose x-axis points are NOT the raw bar times
   * (Renko's nudged brick times, Line Break's sparse subset). While such a
   * type is active the chart suppresses bar-time-anchored overlays — volume,
   * indicators, drawings — because they'd land at wrong x-positions and
   * distort the shared axis. Lifts when the synthetic index axis lands (F6). */
  syntheticTime?: boolean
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
    // bars filled — the border always carries the color. These series-level
    // colors are same-bar close-vs-open (lightweight-charts' built-in
    // candlestick logic); onData below overrides per-point with the real
    // TradingView convention (close-vs-PRIOR-close), which they disagree on
    // for a gap or a doji bar.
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
    onData: (series, bars) =>
      (series as ISeriesApi<'Candlestick'>).setData(
        hollowData(bars, themeColor('--up'), themeColor('--down')),
      ),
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
    id: 'renko',
    glyph: '▞',
    title: 'Renko',
    order: 24,
    syntheticTime: true,
    // Fixed-height bricks re-bucketed from closes; box = ATR(14) of the loaded
    // bars (1%-of-last-close fallback). Up bricks have open<close, so the
    // series-level up/down colors apply without per-point tinting. Bricks are
    // wickless, hence the transparent wick colors. Time caveat: bricks that
    // share a completing bar are nudged +1s apiece to keep the time scale
    // strictly ascending — see renkoData for the honest details.
    toData: (bars, seriesKey) => renkoData(bars, 14, seriesKey),
    addTo: (chart, p) =>
      chart.addSeries(CandlestickSeries, {
        upColor: p['--up'],
        downColor: p['--down'],
        borderVisible: false,
        wickUpColor: 'rgba(0,0,0,0)',
        wickDownColor: 'rgba(0,0,0,0)',
      }),
  },
  {
    id: 'linebreak',
    glyph: '▥',
    title: 'Line break',
    order: 26,
    syntheticTime: true,
    // 3-line break: a new line only when the close clears the extreme of the
    // prior 3 lines. At most one line per source bar, so line times are a
    // strictly-ascending subset of bar times (no Renko-style +1s nudging).
    toData: (bars) => lineBreakData(bars),
    addTo: (chart, p) =>
      chart.addSeries(CandlestickSeries, {
        upColor: p['--up'],
        downColor: p['--down'],
        borderVisible: false,
        wickUpColor: 'rgba(0,0,0,0)',
        wickDownColor: 'rgba(0,0,0,0)',
      }),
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

// Price-driven types — Renko and Line Break ship above; Kagi and Point &
// Figure stay deferred.
// ---------------------------------------------------------------------------
// These are *price-driven*, not time-driven: a new brick/line/box is emitted
// only when price moves by a threshold, so they don't own real clock times.
// Renko and Line Break map cleanly onto CandlestickSeries, with the time axis
// caveat documented in chartTransforms.ts: each brick/line carries the time of
// the source bar that completed it, and Renko bricks that share a completing
// bar are nudged +1s apiece to keep lightweight-charts' monotonic time scale
// happy. That means the x-axis under those types is brick/line *order*, not
// wall-clock time — other axis-sharing series (volume, indicators) are keyed
// to real bar times and will not line up under them; a proper synthetic
// (index-based) horizontal scale is the eventual fix.
// Kagi (variable line thickness) and P&F (stacked X/O glyph columns) can't be
// faked with built-in series at all — they need a custom
// ISeriesPrimitive / ICustomSeriesPaneView (v5 addCustomSeries) and are left
// out until that renderer exists. Their transforms would also live in
// chartTransforms.ts; rendering is the only missing piece.

const BY_ID = new Map(CHART_TYPES.map((c) => [c.id, c]))

/** A chart-type def by id, falling back to candles for an unknown id. */
export function chartTypeById(id: ChartType): ChartTypeDef {
  return BY_ID.get(id) ?? CHART_TYPES[0]
}

/** Toolbar chart types in display order. */
export function toolbarChartTypes(): ChartTypeDef[] {
  return [...CHART_TYPES].sort((a, b) => a.order - b.order)
}
