// Pure bar→series transforms for the chart types whose point mapping is more
// than a straight OHLC/value passthrough. Kept out of the registry so each
// ChartTypeDef can pick the shape it needs and so the mapping stays testable
// without constructing a lightweight-charts chart. Everything here is pure: the
// per-point up/down colors are passed in rather than sampled from the theme, so
// the caller owns theming and these functions own only the arithmetic.

import type { CandlestickData, HistogramData, UTCTimestamp } from 'lightweight-charts'
import type { Bar } from '../types'

/**
 * Columns — a volume-style histogram of the close, tinted by direction like
 * TradingView's Columns type. Each column is up/down by close-vs-prior-close
 * (the first bar compares to itself, so it reads as up). `up`/`down` are passed
 * in to keep this pure; omit them and the series' base color carries every bar.
 */
export function columnsData(bars: Bar[], up?: string, down?: string): HistogramData[] {
  return bars.map((b, i) => {
    const prev = i === 0 ? b.close : bars[i - 1].close
    const color = up && down ? (b.close >= prev ? up : down) : undefined
    return { time: b.time as UTCTimestamp, value: b.close, ...(color ? { color } : {}) }
  })
}

/**
 * High-low — each bar reduced to just its high–low range. lightweight-charts
 * has no range-only series, so we borrow a candlestick and collapse the body
 * onto the full span (open=low, close=high) with zero-length wicks (high/low sit
 * on the body edges), giving a filled bar from low to high. Direction is the
 * real close-vs-open, applied as a per-point color (passed in to stay pure);
 * without colors the series base color is used.
 */
export function highLowData(bars: Bar[], up?: string, down?: string): CandlestickData[] {
  return bars.map((b) => {
    const color = up && down ? (b.close >= b.open ? up : down) : undefined
    return {
      time: b.time as UTCTimestamp,
      open: b.low,
      high: b.high,
      low: b.low,
      close: b.high,
      ...(color ? { color, borderColor: color } : {}),
    }
  })
}
