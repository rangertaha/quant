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

/**
 * Hollow candles — TradingView's convention colors each candle by
 * close-vs-PRIOR-close (the first bar compares to itself, so it reads as up),
 * NOT the same-bar close-vs-open lightweight-charts' built-in candlestick
 * coloring uses. Left to the series' own coloring, a bar that gaps down but
 * still closes above its own open (or a doji) would render hollow/up when it
 * should be filled/down. `up`/`down` are passed in to keep this pure — an "up"
 * bar gets a transparent fill (hollow) with an up-colored border; a "down"
 * bar is filled solid in `down`.
 */
export function hollowData(bars: Bar[], up?: string, down?: string): CandlestickData[] {
  return bars.map((b, i) => {
    const prev = i === 0 ? b.close : bars[i - 1].close
    const isUp = b.close >= prev
    const border = up && down ? (isUp ? up : down) : undefined
    const fill = up && down ? (isUp ? 'rgba(0,0,0,0)' : down) : undefined
    return {
      time: b.time as UTCTimestamp,
      open: b.open,
      high: b.high,
      low: b.low,
      close: b.close,
      ...(border ? { color: fill, borderColor: border, wickColor: border } : {}),
    }
  })
}

/** Wilder-smoothed ATR over the loaded bars; NaN when fewer than 2 bars. */
function lastAtr(bars: Bar[], length: number): number {
  if (bars.length < 2) return NaN
  const trs: number[] = []
  for (let i = 1; i < bars.length; i++) {
    const b = bars[i]
    const pc = bars[i - 1].close
    trs.push(Math.max(b.high - b.low, Math.abs(b.high - pc), Math.abs(b.low - pc)))
  }
  // Seed with the simple mean of the first `length` TRs (or all of them when
  // the history is shorter), then Wilder-smooth the remainder.
  const seedLen = Math.min(length, trs.length)
  let atr = trs.slice(0, seedLen).reduce((a, t) => a + t, 0) / seedLen
  for (let i = seedLen; i < trs.length; i++) atr = (atr * (length - 1) + trs[i]) / length
  return atr
}

/** Round a positive number to `sig` significant digits (sane brick sizes). */
function roundSig(x: number, sig = 2): number {
  const mag = 10 ** (Math.floor(Math.log10(x)) - (sig - 1))
  return Math.round(x / mag) * mag
}

/**
 * Renko — re-buckets closes into fixed-height bricks; time-independent price
 * movement, rendered as wickless candles (up brick = open<close, so the
 * series-level up/down colors apply without per-point tinting).
 *
 * Box size: the ATR(atrLength) of the loaded bars, rounded to 2 significant
 * digits — TradingView's default "ATR" method. If ATR is unavailable or zero
 * (too few bars, flat series), fall back to 1% of the last close; a series
 * that is flat at zero has no possible brick height and yields no bricks.
 * TODO: 'Traditional' (user-entered absolute box size) and 'Percentage (LTP)'
 * methods once a chart-type params dialog exists.
 *
 * Brick rules (source = close): a new brick forms only when the close moves a
 * full box beyond the last brick's top (up) or bottom (down); a reversal
 * therefore needs 2x box from the last extreme, and corners touch. Intra-brick
 * excursion wicks are not emitted (TV's `wicks` input, also params-dialog TODO).
 *
 * TIME-AXIS WORKAROUND (honest caveat): lightweight-charts plots against a
 * strictly-ascending unique time scale, but bricks are price-driven and don't
 * own real clock times. Each brick carries the timestamp of the source bar
 * that completed it; when one bar completes several bricks, subsequent bricks
 * are nudged forward +1 second each (and past the next bar's time if a run of
 * bricks overflows the bar interval) purely to keep the axis monotonic. Those
 * nudged times are synthetic — the x-axis under a Renko series is brick order,
 * not wall-clock time — until a proper synthetic (index-based) axis exists.
 */
// Frozen Renko box sizes, keyed by series identity. Without this the 15s poll
// grows `bars` → a new ATR → a new box → every brick recomputes and the whole
// series reshuffles on every refresh (and worse under replay, which re-derives
// per step). The box is computed once from the first sufficient window for a
// series and reused until the series changes (symbol/timeframe/venue switch or
// reload) — standard fixed-box behavior; the F6 params dialog will expose the
// choice explicitly. Capped LRU-ish so long sessions don't leak.
const renkoBoxCache = new Map<string, number>()
const RENKO_CACHE_CAP = 16

function frozenBox(bars: Bar[], atrLength: number, key: string | undefined): number {
  let box = lastAtr(bars, atrLength)
  if (!Number.isFinite(box) || box <= 0) box = Math.abs(bars[bars.length - 1].close) * 0.01
  if (!(box > 0)) return 0 // flat-at-zero series: no brick height exists
  box = roundSig(box)
  if (key == null) return box // keyless (tests, ad-hoc): compute per call
  // atrLength is part of the cache key — today's only call site hardcodes 14,
  // but a future params dialog (the F6 TODO above) letting a user change ATR
  // length on an already-frozen series must get a fresh box for the new
  // length, not the old one's stale value.
  const cacheKey = `${key}:${atrLength}`
  const cached = renkoBoxCache.get(cacheKey)
  // Only freeze once there is enough data for a real ATR — an early box from a
  // handful of bars would lock in a poor value for the whole series.
  if (cached != null) {
    // Refresh recency (delete+set moves the key to the end for eviction).
    renkoBoxCache.delete(cacheKey)
    renkoBoxCache.set(cacheKey, cached)
    return cached
  }
  if (bars.length < atrLength + 1) return box // not enough yet — don't freeze
  renkoBoxCache.set(cacheKey, box)
  if (renkoBoxCache.size > RENKO_CACHE_CAP) {
    renkoBoxCache.delete(renkoBoxCache.keys().next().value as string)
  }
  return box
}

export function renkoData(bars: Bar[], atrLength = 14, seriesKey?: string): CandlestickData[] {
  if (bars.length === 0) return []
  const box = frozenBox(bars, atrLength, seriesKey)
  if (!(box > 0)) return []
  const out: CandlestickData[] = []
  // Top/bottom of the last brick. Seeded to a zero-height anchor at the first
  // close, so the very first brick needs only one box of movement either way.
  let hi = bars[0].close
  let lo = bars[0].close
  let lastTime = -Infinity
  for (const b of bars) {
    const c = b.close
    for (;;) {
      let open: number
      let close: number
      if (c >= hi + box) {
        open = hi
        close = hi + box
        lo = hi
        hi += box
      } else if (c <= lo - box) {
        open = lo
        close = lo - box
        hi = lo
        lo -= box
      } else break
      const t = Math.max(b.time, lastTime + 1) // see time-axis caveat above
      lastTime = t
      out.push({
        time: t as UTCTimestamp,
        open,
        high: Math.max(open, close),
        low: Math.min(open, close),
        close,
      })
    }
  }
  return out
}

/**
 * Line Break — N-line break (default 3): a new line is drawn only when the
 * close exceeds the highest high (up line) or lowest low (down line) of the
 * prior N lines; closes inside that range draw nothing. Each new line opens at
 * the previous line's close, so bodies stay contiguous through reversals.
 * Lines render as wickless candles (up line = open<close).
 *
 * Time handling: the loop emits at most ONE line per source bar (a single
 * break check per close), and source bar times are strictly ascending, so line
 * times are a strictly-ascending subset of bar times — unlike Renko, no
 * +1-second collision nudging is ever needed here.
 */
export function lineBreakData(bars: Bar[], lines = 3): CandlestickData[] {
  const out: CandlestickData[] = []
  const mk = (open: number, close: number, time: number): CandlestickData => ({
    time: time as UTCTimestamp,
    open,
    high: Math.max(open, close),
    low: Math.min(open, close),
    close,
  })
  for (let i = 1; i < bars.length; i++) {
    const c = bars[i].close
    if (out.length === 0) {
      // First line: first close → the first differing close.
      if (c !== bars[0].close) out.push(mk(bars[0].close, c, bars[i].time))
      continue
    }
    const recent = out.slice(-lines)
    const hi = Math.max(...recent.map((l) => Math.max(l.open, l.close)))
    const lo = Math.min(...recent.map((l) => Math.min(l.open, l.close)))
    if (c > hi || c < lo) out.push(mk(out[out.length - 1].close, c, bars[i].time))
  }
  return out
}
