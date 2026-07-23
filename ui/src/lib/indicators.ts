import type { Bar } from '../types'

// Chart-overlay indicators.
//
// IMPORTANT: these are DISPLAY-ONLY approximations for the chart. The engine's
// authoritative SMA/EMA live in Rust (src/data/indicators.rs, exposed to SQL by
// src/data/udwf.rs, which exists precisely so research and live never diverge).
// For true parity the server should grow an endpoint that returns indicator
// values from the same udwf; until then, do not trade off these lines.
//
// WHY COMPUTE HERE AT ALL, given the Rust engine is authoritative? Interaction
// latency: the chart already holds the bars, so a param tweak or pan/zoom
// recomputes instantly with no round-trip, and indicators work offline against
// any loaded series. The cost is a second implementation that can drift from
// the engine (seeding conventions differ; a DPO variant mismatch was already
// caught and fixed). The plan resolves this WITHOUT deleting these: milestone
// B6 expands the udwf (RSI/MACD/BBands/ATR/VWAP/Stoch) and adds a
// `source: 'server'` flag to IndicatorDef so a chart indicator can be flipped
// to engine-computed values — same registry entry, no UI change. Client
// compute then becomes the fast-path/offline fallback; the server is the
// parity path for anything trade-adjacent. See
// docs/planning/tradingview/04-indicators/custom-studies.md and
// docs/planning/tradingview/00-architecture/backend-contract.md (B6).

export interface LinePoint {
  time: number
  value: number
}

/**
 * One rendered series of an indicator. Simple indicators (SMA/EMA/RSI) emit a
 * single line; composite ones (MACD, Bollinger, Stochastic) emit several, each
 * with its own color and — for MACD's histogram — draw style. The chart renders
 * every series an indicator returns into that indicator's pane.
 */
export interface NamedSeries {
  key: string
  color: string
  points: LinePoint[]
  style?: 'line' | 'histogram'
  lineWidth?: number
}

// ── Array helpers (index-aligned to bars) ───────────────────────────────────
// The composite indicators below work over plain number arrays so an EMA can be
// taken of another series (MACD's signal line is an EMA of the MACD line). Each
// returns an array the same length as its input, `null` until enough data.

/**
 * Clamp a user-supplied period to a safe integer >= 1.
 *
 * A period of 0, negative, or non-finite makes the composite loops below start at
 * `for (i = period-1; …)` with i < 0, so `bars[i]` reads `bars[-1]` (undefined)
 * and `.time`/`.close` throws — which, without an error boundary, blanks the whole
 * terminal. The IndicatorMenu clamps the input too; this is defense-in-depth for a
 * persisted or programmatic bad value that bypasses the input.
 */
function safePeriod(period: number): number {
  return Math.max(1, Math.floor(Number.isFinite(period) ? period : 1))
}

/** EMA over a value array, seeded with the SMA of the first `period` values. */
function emaArr(vals: number[], period: number): (number | null)[] {
  const out: (number | null)[] = new Array(vals.length).fill(null)
  if (period < 1 || vals.length < period) return out
  const k = 2 / (period + 1)
  let seed = 0
  for (let i = 0; i < period; i++) seed += vals[i]
  let prev = seed / period
  out[period - 1] = prev
  for (let i = period; i < vals.length; i++) {
    prev = vals[i] * k + prev * (1 - k)
    out[i] = prev
  }
  return out
}

const closes = (bars: Bar[]) => bars.map((b) => b.close)

/** Weighted moving average over a value array (linear 1..period weights). */
function wmaArr(vals: number[], period: number): (number | null)[] {
  const out: (number | null)[] = new Array(vals.length).fill(null)
  if (period < 1 || vals.length < period) return out
  const denom = (period * (period + 1)) / 2
  for (let i = period - 1; i < vals.length; i++) {
    let sum = 0
    for (let j = 0; j < period; j++) sum += vals[i - period + 1 + j] * (j + 1)
    out[i] = sum / denom
  }
  return out
}

/** ATR as an array index-aligned to bars (Wilder's smoothing, `null` until seeded at `period`). */
function atrArr(bars: Bar[], period: number): (number | null)[] {
  const out: (number | null)[] = new Array(bars.length).fill(null)
  if (period < 1 || bars.length <= period) return out
  const tr = new Array(bars.length).fill(0)
  for (let i = 1; i < bars.length; i++) {
    const h = bars[i].high
    const l = bars[i].low
    const pc = bars[i - 1].close
    tr[i] = Math.max(h - l, Math.abs(h - pc), Math.abs(l - pc))
  }
  let prev = 0
  for (let i = 1; i <= period; i++) prev += tr[i]
  prev /= period
  out[period] = prev
  for (let i = period + 1; i < bars.length; i++) {
    prev = (prev * (period - 1) + tr[i]) / period
    out[i] = prev
  }
  return out
}

/** SMA over a value array, `null` until `period` values are available. */
function smaArr(vals: number[], period: number): (number | null)[] {
  const out: (number | null)[] = new Array(vals.length).fill(null)
  if (period < 1) return out
  let sum = 0
  for (let i = 0; i < vals.length; i++) {
    sum += vals[i]
    if (i >= period) sum -= vals[i - period]
    if (i >= period - 1) out[i] = sum / period
  }
  return out
}

/** Median spacing between consecutive bar times — used to extrapolate displaced series. */
function barInterval(bars: Bar[]): number {
  if (bars.length < 2) return 60
  const diffs: number[] = []
  for (let i = 1; i < bars.length; i++) diffs.push(bars[i].time - bars[i - 1].time)
  diffs.sort((a, b) => a - b)
  return diffs[Math.floor(diffs.length / 2)] || 60
}

// ── Composite indicators ─────────────────────────────────────────────────────

/** Bollinger Bands: SMA middle band ± `mult` standard deviations. */
export function bollinger(bars: Bar[], period: number, mult: number): NamedSeries[] {
  period = safePeriod(period)
  const upper: LinePoint[] = []
  const middle: LinePoint[] = []
  const lower: LinePoint[] = []
  for (let i = period - 1; i < bars.length; i++) {
    let sum = 0
    for (let j = i - period + 1; j <= i; j++) sum += bars[j].close
    const mean = sum / period
    let variance = 0
    for (let j = i - period + 1; j <= i; j++) variance += (bars[j].close - mean) ** 2
    const sd = Math.sqrt(variance / period)
    const t = bars[i].time
    middle.push({ time: t, value: mean })
    upper.push({ time: t, value: mean + mult * sd })
    lower.push({ time: t, value: mean - mult * sd })
  }
  return [
    { key: 'upper', color: '#f0a020', points: upper },
    { key: 'middle', color: '#8899a6', points: middle },
    { key: 'lower', color: '#f0a020', points: lower },
  ]
}

/** MACD: EMA(fast) − EMA(slow), its signal EMA, and the histogram of the two. */
export function macd(bars: Bar[], fast: number, slow: number, signalPeriod: number): NamedSeries[] {
  const c = closes(bars)
  const emaFast = emaArr(c, fast)
  const emaSlow = emaArr(c, slow)
  const macdLine: LinePoint[] = []
  // Compact the MACD values (non-null once the slow EMA exists) so its signal
  // EMA is taken over a contiguous run, then mapped back to bar times.
  const macdVals: number[] = []
  const macdIdx: number[] = []
  for (let i = 0; i < bars.length; i++) {
    const f = emaFast[i]
    const s = emaSlow[i]
    if (f == null || s == null) continue
    macdLine.push({ time: bars[i].time, value: f - s })
    macdVals.push(f - s)
    macdIdx.push(i)
  }
  const signalArr = emaArr(macdVals, signalPeriod)
  const signal: LinePoint[] = []
  const hist: LinePoint[] = []
  for (let k = 0; k < macdVals.length; k++) {
    const sig = signalArr[k]
    if (sig == null) continue
    const t = bars[macdIdx[k]].time
    signal.push({ time: t, value: sig })
    hist.push({ time: t, value: macdVals[k] - sig })
  }
  return [
    { key: 'hist', color: '#8899a6', points: hist, style: 'histogram' },
    { key: 'macd', color: '#4c9aff', points: macdLine },
    { key: 'signal', color: '#f0a020', points: signal },
  ]
}

/** Stochastic oscillator: %K over `kPeriod`, %D = SMA(%K, `dPeriod`). */
export function stochastic(bars: Bar[], kPeriod: number, dPeriod: number): NamedSeries[] {
  kPeriod = safePeriod(kPeriod)
  dPeriod = safePeriod(dPeriod)
  const kRaw: LinePoint[] = []
  for (let i = kPeriod - 1; i < bars.length; i++) {
    let hi = -Infinity
    let lo = Infinity
    for (let j = i - kPeriod + 1; j <= i; j++) {
      if (bars[j].high > hi) hi = bars[j].high
      if (bars[j].low < lo) lo = bars[j].low
    }
    const range = hi - lo
    kRaw.push({ time: bars[i].time, value: range === 0 ? 0 : (100 * (bars[i].close - lo)) / range })
  }
  const d: LinePoint[] = []
  for (let i = dPeriod - 1; i < kRaw.length; i++) {
    let sum = 0
    for (let j = i - dPeriod + 1; j <= i; j++) sum += kRaw[j].value
    d.push({ time: kRaw[i].time, value: sum / dPeriod })
  }
  return [
    { key: 'k', color: '#4c9aff', points: kRaw },
    { key: 'd', color: '#f0a020', points: d },
  ]
}

/** Average True Range (Wilder's smoothing). */
export function atr(bars: Bar[], period: number): LinePoint[] {
  // A negative period bypassing the input clamp makes `bars[period]` below read
  // bars[-1] (undefined) and throw — clamp to >= 1 as the other indicators do.
  period = safePeriod(period)
  if (bars.length <= period) return []
  const tr: number[] = []
  for (let i = 1; i < bars.length; i++) {
    const h = bars[i].high
    const l = bars[i].low
    const pc = bars[i - 1].close
    tr.push(Math.max(h - l, Math.abs(h - pc), Math.abs(l - pc)))
  }
  // tr[i] corresponds to bars[i+1]. Seed with the average of the first `period`.
  const out: LinePoint[] = []
  let prev = 0
  for (let i = 0; i < period; i++) prev += tr[i]
  prev /= period
  out.push({ time: bars[period].time, value: prev })
  for (let i = period; i < tr.length; i++) {
    prev = (prev * (period - 1) + tr[i]) / period
    out.push({ time: bars[i + 1].time, value: prev })
  }
  return out
}

/**
 * Cumulative VWAP over the loaded range (typical price weighted by volume).
 * NOTE: real session VWAP resets each trading day; this display-only version
 * accumulates across the whole window — see the parity caveat above.
 */
export function vwap(bars: Bar[]): LinePoint[] {
  const out: LinePoint[] = []
  let cumPV = 0
  let cumV = 0
  for (const b of bars) {
    const typical = (b.high + b.low + b.close) / 3
    cumPV += typical * b.volume
    cumV += b.volume
    out.push({ time: b.time, value: cumV === 0 ? typical : cumPV / cumV })
  }
  return out
}

export function sma(bars: Bar[], period: number): LinePoint[] {
  if (period < 1) return []
  const out: LinePoint[] = []
  let sum = 0
  for (let i = 0; i < bars.length; i++) {
    sum += bars[i].close
    if (i >= period) sum -= bars[i - period].close
    if (i >= period - 1) out.push({ time: bars[i].time, value: sum / period })
  }
  return out
}

export function rsi(bars: Bar[], period: number): LinePoint[] {
  if (period < 1 || bars.length <= period) return []
  const out: LinePoint[] = []
  let gain = 0
  let loss = 0
  // Seed with the first `period` deltas (Wilder's smoothing thereafter).
  for (let i = 1; i <= period; i++) {
    const d = bars[i].close - bars[i - 1].close
    if (d >= 0) gain += d
    else loss -= d
  }
  let avgGain = gain / period
  let avgLoss = loss / period
  const rsiAt = () => (avgLoss === 0 ? 100 : 100 - 100 / (1 + avgGain / avgLoss))
  out.push({ time: bars[period].time, value: rsiAt() })
  for (let i = period + 1; i < bars.length; i++) {
    const d = bars[i].close - bars[i - 1].close
    const g = d >= 0 ? d : 0
    const l = d < 0 ? -d : 0
    avgGain = (avgGain * (period - 1) + g) / period
    avgLoss = (avgLoss * (period - 1) + l) / period
    out.push({ time: bars[i].time, value: rsiAt() })
  }
  return out
}

export function ema(bars: Bar[], period: number): LinePoint[] {
  if (period < 1 || bars.length < period) return []
  const out: LinePoint[] = []
  const k = 2 / (period + 1)
  // Seed with the SMA of the first `period` closes, matching a common convention.
  let seed = 0
  for (let i = 0; i < period; i++) seed += bars[i].close
  let prev = seed / period
  out.push({ time: bars[period - 1].time, value: prev })
  for (let i = period; i < bars.length; i++) {
    prev = bars[i].close * k + prev * (1 - k)
    out.push({ time: bars[i].time, value: prev })
  }
  return out
}

// ── Moving averages ──────────────────────────────────────────────────────────

/** Weighted moving average of close (linear weights, heaviest on the latest bar). */
export function wma(bars: Bar[], period: number): LinePoint[] {
  const w = wmaArr(closes(bars), period)
  const out: LinePoint[] = []
  for (let i = 0; i < bars.length; i++) if (w[i] != null) out.push({ time: bars[i].time, value: w[i]! })
  return out
}

/** Hull moving average: WMA(2·WMA(n/2) − WMA(n)) smoothed over √n — fast yet smooth. */
export function hma(bars: Bar[], period: number): LinePoint[] {
  const c = closes(bars)
  const half = Math.max(1, Math.round(period / 2))
  const sqrtN = Math.max(1, Math.round(Math.sqrt(period)))
  const wHalf = wmaArr(c, half)
  const wFull = wmaArr(c, period)
  // The raw series exists only where both WMAs do; compact it, WMA that, map back.
  const rawVals: number[] = []
  const rawIdx: number[] = []
  for (let i = 0; i < bars.length; i++) {
    if (wHalf[i] == null || wFull[i] == null) continue
    rawVals.push(2 * wHalf[i]! - wFull[i]!)
    rawIdx.push(i)
  }
  const hull = wmaArr(rawVals, sqrtN)
  const out: LinePoint[] = []
  for (let k = 0; k < rawVals.length; k++) {
    if (hull[k] != null) out.push({ time: bars[rawIdx[k]].time, value: hull[k]! })
  }
  return out
}

/** MA Envelopes: SMA basis with bands a fixed `percent` above and below it. */
export function envelopes(bars: Bar[], period: number, percent: number): NamedSeries[] {
  const s = smaArr(closes(bars), period)
  const upper: LinePoint[] = []
  const basis: LinePoint[] = []
  const lower: LinePoint[] = []
  const f = percent / 100
  for (let i = 0; i < bars.length; i++) {
    const m = s[i]
    if (m == null) continue
    const t = bars[i].time
    basis.push({ time: t, value: m })
    upper.push({ time: t, value: m * (1 + f) })
    lower.push({ time: t, value: m * (1 - f) })
  }
  return [
    { key: 'upper', color: '#4c9aff', points: upper },
    { key: 'basis', color: '#8899a6', points: basis },
    { key: 'lower', color: '#4c9aff', points: lower },
  ]
}

// ── Oscillators ──────────────────────────────────────────────────────────────

/** Momentum: close minus the close `period` bars ago. */
export function momentum(bars: Bar[], period: number): LinePoint[] {
  period = safePeriod(period)
  const out: LinePoint[] = []
  for (let i = period; i < bars.length; i++) {
    out.push({ time: bars[i].time, value: bars[i].close - bars[i - period].close })
  }
  return out
}

/** Rate of change: percentage change of close over `period` bars. */
export function roc(bars: Bar[], period: number): LinePoint[] {
  period = safePeriod(period)
  const out: LinePoint[] = []
  for (let i = period; i < bars.length; i++) {
    const base = bars[i - period].close
    out.push({ time: bars[i].time, value: base === 0 ? 0 : (100 * (bars[i].close - base)) / base })
  }
  return out
}

/** Commodity Channel Index: typical price's deviation from its SMA, scaled by mean deviation. */
export function cci(bars: Bar[], period: number): LinePoint[] {
  period = safePeriod(period)
  const out: LinePoint[] = []
  const tp = bars.map((b) => (b.high + b.low + b.close) / 3)
  for (let i = period - 1; i < bars.length; i++) {
    let sum = 0
    for (let j = i - period + 1; j <= i; j++) sum += tp[j]
    const mean = sum / period
    let dev = 0
    for (let j = i - period + 1; j <= i; j++) dev += Math.abs(tp[j] - mean)
    const meanDev = dev / period
    out.push({ time: bars[i].time, value: meanDev === 0 ? 0 : (tp[i] - mean) / (0.015 * meanDev) })
  }
  return out
}

/** Williams %R: where close sits within the period's high-low range (−100..0). */
export function williamsR(bars: Bar[], period: number): LinePoint[] {
  period = safePeriod(period)
  const out: LinePoint[] = []
  for (let i = period - 1; i < bars.length; i++) {
    let hi = -Infinity
    let lo = Infinity
    for (let j = i - period + 1; j <= i; j++) {
      if (bars[j].high > hi) hi = bars[j].high
      if (bars[j].low < lo) lo = bars[j].low
    }
    const range = hi - lo
    out.push({ time: bars[i].time, value: range === 0 ? 0 : (-100 * (hi - bars[i].close)) / range })
  }
  return out
}

/** Awesome Oscillator: SMA(median price, fast) − SMA(median price, slow), drawn as a histogram. */
export function awesome(bars: Bar[], fast: number, slow: number): NamedSeries[] {
  const median = bars.map((b) => (b.high + b.low) / 2)
  const smaOf = (period: number): (number | null)[] => {
    const arr: (number | null)[] = new Array(bars.length).fill(null)
    let sum = 0
    for (let i = 0; i < bars.length; i++) {
      sum += median[i]
      if (i >= period) sum -= median[i - period]
      if (i >= period - 1) arr[i] = sum / period
    }
    return arr
  }
  const f = smaOf(fast)
  const s = smaOf(slow)
  const hist: LinePoint[] = []
  for (let i = 0; i < bars.length; i++) {
    if (f[i] == null || s[i] == null) continue
    hist.push({ time: bars[i].time, value: f[i]! - s[i]! })
  }
  return [{ key: 'ao', color: '#8899a6', points: hist, style: 'histogram' }]
}

/** Ultimate Oscillator: buying pressure over three timeframes, weighted 4/2/1. */
export function ultimate(bars: Bar[], p1: number, p2: number, p3: number): LinePoint[] {
  // Clamp each period to >= 1: a negative maxP makes the emit loop start at a
  // negative index and `bars[i].time` throw (same guard as every other one).
  p1 = safePeriod(p1)
  p2 = safePeriod(p2)
  p3 = safePeriod(p3)
  const n = bars.length
  const bp = new Array(n).fill(0)
  const tr = new Array(n).fill(0)
  for (let i = 1; i < n; i++) {
    const pc = bars[i - 1].close
    const low = Math.min(bars[i].low, pc)
    bp[i] = bars[i].close - low
    tr[i] = Math.max(bars[i].high, pc) - low
  }
  const avg = (i: number, p: number): number => {
    let sb = 0
    let st = 0
    for (let j = i - p + 1; j <= i; j++) {
      sb += bp[j]
      st += tr[j]
    }
    return st === 0 ? 0 : sb / st
  }
  const out: LinePoint[] = []
  const maxP = Math.max(p1, p2, p3)
  for (let i = maxP; i < n; i++) {
    const uo = 100 * (4 * avg(i, p1) + 2 * avg(i, p2) + avg(i, p3)) / 7
    out.push({ time: bars[i].time, value: uo })
  }
  return out
}

/**
 * TRIX: percent rate of change of a triple-smoothed EMA of close. Each EMA
 * stage's non-null run is compacted so the next stage sees contiguous values
 * (same technique as MACD's signal and HMA above).
 */
export function trix(bars: Bar[], length: number): LinePoint[] {
  const e1 = emaArr(closes(bars), length)
  const v1: number[] = []
  const i1: number[] = []
  for (let i = 0; i < bars.length; i++) {
    if (e1[i] != null) {
      v1.push(e1[i]!)
      i1.push(i)
    }
  }
  const e2 = emaArr(v1, length)
  const v2: number[] = []
  const i2: number[] = []
  for (let k = 0; k < v1.length; k++) {
    if (e2[k] != null) {
      v2.push(e2[k]!)
      i2.push(i1[k])
    }
  }
  const e3 = emaArr(v2, length)
  const v3: number[] = []
  const i3: number[] = []
  for (let k = 0; k < v2.length; k++) {
    if (e3[k] != null) {
      v3.push(e3[k]!)
      i3.push(i2[k])
    }
  }
  const out: LinePoint[] = []
  for (let k = 1; k < v3.length; k++) {
    const prev = v3[k - 1]
    if (prev === 0) continue
    out.push({ time: bars[i3[k]].time, value: (100 * (v3[k] - prev)) / prev })
  }
  return out
}

/**
 * Detrended Price Oscillator (non-centered, TradingView's default): the
 * current close minus the `length`-bar SMA from `length/2 + 1` bars back —
 * `close[i] − SMA(n)[i − (n/2+1)]`. (The mirrored variant, shifting the close
 * instead of the SMA, is StockCharts' displaced-plot convention — not what
 * this docstring or the F3 plan specify.)
 */
export function dpo(bars: Bar[], length: number): LinePoint[] {
  const out: LinePoint[] = []
  if (length < 1) return out
  const shift = Math.floor(length / 2) + 1
  const s = smaArr(closes(bars), length)
  for (let i = 0; i < bars.length; i++) {
    if (i < shift || s[i - shift] == null) continue
    out.push({ time: bars[i].time, value: bars[i].close - s[i - shift]! })
  }
  return out
}

// ── F3 batch 2 ────────────────────────────────────────────────────────────────

/** Nested EMAs of a value array, each level scattered back to source indices so
 * DEMA/TEMA can combine levels that start at different offsets. `out[0]` is
 * EMA¹, `out[1]` EMA², … each a bar-index-aligned (number|null)[]. */
function nestedEmaArrs(vals: number[], period: number, levels: number): (number | null)[][] {
  const out: (number | null)[][] = []
  let prevVals = vals
  let prevIdx = vals.map((_, i) => i)
  for (let lv = 0; lv < levels; lv++) {
    const e = emaArr(prevVals, period)
    const aligned: (number | null)[] = new Array(vals.length).fill(null)
    const nextVals: number[] = []
    const nextIdx: number[] = []
    for (let k = 0; k < e.length; k++) {
      if (e[k] != null) {
        aligned[prevIdx[k]] = e[k]!
        nextVals.push(e[k]!)
        nextIdx.push(prevIdx[k])
      }
    }
    out.push(aligned)
    prevVals = nextVals
    prevIdx = nextIdx
  }
  return out
}

/** Double EMA: 2·EMA − EMA(EMA). Less lag than a single EMA of the same length. */
export function dema(bars: Bar[], length: number): LinePoint[] {
  const [e1, e2] = nestedEmaArrs(closes(bars), length, 2)
  const out: LinePoint[] = []
  for (let i = 0; i < bars.length; i++) {
    if (e2[i] != null) out.push({ time: bars[i].time, value: 2 * e1[i]! - e2[i]! })
  }
  return out
}

/** Triple EMA: 3·EMA − 3·EMA(EMA) + EMA(EMA(EMA)). */
export function tema(bars: Bar[], length: number): LinePoint[] {
  const [e1, e2, e3] = nestedEmaArrs(closes(bars), length, 3)
  const out: LinePoint[] = []
  for (let i = 0; i < bars.length; i++) {
    if (e3[i] != null) out.push({ time: bars[i].time, value: 3 * e1[i]! - 3 * e2[i]! + e3[i]! })
  }
  return out
}

/** Chande Momentum Oscillator: 100·(ΣUp − ΣDown)/(ΣUp + ΣDown) over `length`. */
export function cmo(bars: Bar[], length: number): LinePoint[] {
  const out: LinePoint[] = []
  for (let i = length; i < bars.length; i++) {
    let up = 0
    let dn = 0
    for (let j = i - length + 1; j <= i; j++) {
      const d = bars[j].close - bars[j - 1].close
      if (d > 0) up += d
      else dn -= d
    }
    const denom = up + dn
    out.push({ time: bars[i].time, value: denom === 0 ? 0 : (100 * (up - dn)) / denom })
  }
  return out
}

/** Bollinger %B: where price sits within the bands — (close−lower)/(upper−lower). */
export function bollingerPercentB(bars: Bar[], period: number, mult: number): LinePoint[] {
  // Floor/clamp the period the SAME way bollinger() does internally, then use it
  // to index `bars`. A raw fractional period (e.g. 20.5 typed into the indicator
  // menu) made `i` fractional, so `bars[i]` was `undefined` and `bars[i].close`
  // threw — propagating to the root ErrorBoundary and blanking the whole
  // terminal (and, being persisted in the layout, recurring on reload).
  period = safePeriod(period)
  const [upper, , lower] = bollinger(bars, period, mult)
  const out: LinePoint[] = []
  for (let k = 0; k < upper.points.length; k++) {
    const i = period - 1 + k // bollinger series start at bars[period-1]
    const rng = upper.points[k].value - lower.points[k].value
    out.push({
      time: upper.points[k].time,
      value: rng === 0 ? 0 : (bars[i].close - lower.points[k].value) / rng,
    })
  }
  return out
}

/** Bollinger Bandwidth: (upper−lower)/middle · 100 — band width relative to price. */
export function bollingerBandwidth(bars: Bar[], period: number, mult: number): LinePoint[] {
  const [upper, middle, lower] = bollinger(bars, period, mult)
  const out: LinePoint[] = []
  for (let k = 0; k < middle.points.length; k++) {
    const m = middle.points[k].value
    out.push({
      time: middle.points[k].time,
      value: m === 0 ? 0 : ((upper.points[k].value - lower.points[k].value) / m) * 100,
    })
  }
  return out
}

/** SMA over a LinePoint series (helper for the smoothed StochRSI lines). */
function smaPoints(pts: LinePoint[], period: number): LinePoint[] {
  const out: LinePoint[] = []
  for (let i = period - 1; i < pts.length; i++) {
    let sum = 0
    for (let j = i - period + 1; j <= i; j++) sum += pts[j].value
    out.push({ time: pts[i].time, value: sum / period })
  }
  return out
}

/** Stochastic RSI: a stochastic oscillator computed over the RSI, then smoothed. */
export function stochRsi(
  bars: Bar[],
  rsiLen: number,
  stochLen: number,
  smoothK: number,
  smoothD: number,
): NamedSeries[] {
  const r = rsi(bars, rsiLen)
  const kRaw: LinePoint[] = []
  for (let i = stochLen - 1; i < r.length; i++) {
    let hi = -Infinity
    let lo = Infinity
    for (let j = i - stochLen + 1; j <= i; j++) {
      if (r[j].value > hi) hi = r[j].value
      if (r[j].value < lo) lo = r[j].value
    }
    const rng = hi - lo
    kRaw.push({ time: r[i].time, value: rng === 0 ? 0 : (100 * (r[i].value - lo)) / rng })
  }
  const k = smaPoints(kRaw, smoothK)
  const d = smaPoints(k, smoothD)
  return [
    { key: 'k', color: '#4c9aff', points: k },
    { key: 'd', color: '#f0a020', points: d },
  ]
}

/** Fisher Transform of hl2, normalized over `length`; trigger = the prior value. */
export function fisher(bars: Bar[], length: number): NamedSeries[] {
  const hl2 = bars.map((b) => (b.high + b.low) / 2)
  const fish: LinePoint[] = []
  const trigger: LinePoint[] = []
  let value = 0
  let fishPrev = 0
  for (let i = length - 1; i < bars.length; i++) {
    let hi = -Infinity
    let lo = Infinity
    for (let j = i - length + 1; j <= i; j++) {
      if (hl2[j] > hi) hi = hl2[j]
      if (hl2[j] < lo) lo = hl2[j]
    }
    const rng = hi - lo
    const norm = rng === 0 ? 0 : 2 * ((hl2[i] - lo) / rng) - 1 // [-1, 1]
    value = 0.33 * norm + 0.67 * value
    value = Math.max(-0.999, Math.min(0.999, value))
    const f = 0.5 * Math.log((1 + value) / (1 - value)) + 0.5 * fishPrev
    trigger.push({ time: bars[i].time, value: fishPrev }) // prior fisher
    fish.push({ time: bars[i].time, value: f })
    fishPrev = f
  }
  return [
    { key: 'fisher', color: '#4c9aff', points: fish },
    { key: 'trigger', color: '#f0a020', points: trigger },
  ]
}

/** Coppock Curve: WMA(`wmaLen`) of ROC(`roc1`) + ROC(`roc2`). */
export function coppock(bars: Bar[], wmaLen: number, roc1: number, roc2: number): LinePoint[] {
  const r1v: (number | null)[] = new Array(bars.length).fill(null)
  const r2v: (number | null)[] = new Array(bars.length).fill(null)
  const a = roc(bars, roc1)
  const b = roc(bars, roc2)
  // roc's k-th point corresponds to bars[period + k] (it emits from i=period).
  for (let k = 0; k < a.length; k++) r1v[roc1 + k] = a[k].value
  for (let k = 0; k < b.length; k++) r2v[roc2 + k] = b[k].value
  const sv: number[] = []
  const si: number[] = []
  for (let i = 0; i < bars.length; i++) {
    if (r1v[i] != null && r2v[i] != null) {
      sv.push(r1v[i]! + r2v[i]!)
      si.push(i)
    }
  }
  const w = wmaArr(sv, wmaLen)
  const out: LinePoint[] = []
  for (let k = 0; k < sv.length; k++) if (w[k] != null) out.push({ time: bars[si[k]].time, value: w[k]! })
  return out
}

// ── Volume ───────────────────────────────────────────────────────────────────

/** On-Balance Volume: running total of volume added on up days, subtracted on down days. */
export function obv(bars: Bar[]): LinePoint[] {
  const out: LinePoint[] = []
  let acc = 0
  for (let i = 0; i < bars.length; i++) {
    if (i > 0) {
      if (bars[i].close > bars[i - 1].close) acc += bars[i].volume
      else if (bars[i].close < bars[i - 1].close) acc -= bars[i].volume
    }
    out.push({ time: bars[i].time, value: acc })
  }
  return out
}

/** Money Flow Index: RSI of typical-price money flow (volume-weighted, 0..100). */
export function mfi(bars: Bar[], period: number): LinePoint[] {
  period = safePeriod(period)
  const out: LinePoint[] = []
  const tp = bars.map((b) => (b.high + b.low + b.close) / 3)
  const money = bars.map((b, i) => tp[i] * b.volume)
  // Money flow is signed by whether the typical price rose or fell versus the prior bar.
  for (let i = period; i < bars.length; i++) {
    let pos = 0
    let neg = 0
    for (let j = i - period + 1; j <= i; j++) {
      if (tp[j] > tp[j - 1]) pos += money[j]
      else if (tp[j] < tp[j - 1]) neg += money[j]
    }
    out.push({ time: bars[i].time, value: neg === 0 ? 100 : 100 - 100 / (1 + pos / neg) })
  }
  return out
}

/** Chaikin Money Flow: volume-weighted mean of the money-flow multiplier over `period`. */
export function cmf(bars: Bar[], period: number): LinePoint[] {
  period = safePeriod(period)
  const out: LinePoint[] = []
  const mfv = bars.map((b) => {
    const range = b.high - b.low
    const mult = range === 0 ? 0 : (b.close - b.low - (b.high - b.close)) / range
    return mult * b.volume
  })
  for (let i = period - 1; i < bars.length; i++) {
    let mfvSum = 0
    let volSum = 0
    for (let j = i - period + 1; j <= i; j++) {
      mfvSum += mfv[j]
      volSum += bars[j].volume
    }
    out.push({ time: bars[i].time, value: volSum === 0 ? 0 : mfvSum / volSum })
  }
  return out
}

// ── Trend ────────────────────────────────────────────────────────────────────

/** ADX / DMI: directional movement (+DI, −DI) and the trend-strength ADX, all Wilder-smoothed. */
export function adx(bars: Bar[], period: number): NamedSeries[] {
  // A negative period bypassing the input clamp makes `emit(period - 1)` below
  // index bars[-1] and throw — clamp to >= 1 as the other indicators do.
  period = safePeriod(period)
  const plusDI: LinePoint[] = []
  const minusDI: LinePoint[] = []
  const adxLine: LinePoint[] = []
  if (bars.length <= period) {
    return [
      { key: 'plusDI', color: '#26a69a', points: plusDI },
      { key: 'minusDI', color: '#ef5350', points: minusDI },
      { key: 'adx', color: '#f0a020', points: adxLine },
    ]
  }
  // Per-bar true range and directional movement, aligned so index k maps to bars[k+1].
  const tr: number[] = []
  const plusDM: number[] = []
  const minusDM: number[] = []
  for (let i = 1; i < bars.length; i++) {
    const up = bars[i].high - bars[i - 1].high
    const down = bars[i - 1].low - bars[i].low
    plusDM.push(up > down && up > 0 ? up : 0)
    minusDM.push(down > up && down > 0 ? down : 0)
    const pc = bars[i - 1].close
    tr.push(Math.max(bars[i].high - bars[i].low, Math.abs(bars[i].high - pc), Math.abs(bars[i].low - pc)))
  }
  if (tr.length < period) {
    return [
      { key: 'plusDI', color: '#26a69a', points: plusDI },
      { key: 'minusDI', color: '#ef5350', points: minusDI },
      { key: 'adx', color: '#f0a020', points: adxLine },
    ]
  }
  // Wilder's running-sum smoothing of TR and DM; the DI ratios are scale-free.
  let trS = 0
  let pS = 0
  let mS = 0
  for (let k = 0; k < period; k++) {
    trS += tr[k]
    pS += plusDM[k]
    mS += minusDM[k]
  }
  const dxVals: number[] = []
  const dxIdx: number[] = []
  const emit = (k: number) => {
    const pdi = trS === 0 ? 0 : (100 * pS) / trS
    const mdi = trS === 0 ? 0 : (100 * mS) / trS
    const t = bars[k + 1].time
    plusDI.push({ time: t, value: pdi })
    minusDI.push({ time: t, value: mdi })
    const sum = pdi + mdi
    dxVals.push(sum === 0 ? 0 : (100 * Math.abs(pdi - mdi)) / sum)
    dxIdx.push(k + 1)
  }
  emit(period - 1)
  for (let k = period; k < tr.length; k++) {
    trS = trS - trS / period + tr[k]
    pS = pS - pS / period + plusDM[k]
    mS = mS - mS / period + minusDM[k]
    emit(k)
  }
  // ADX is Wilder's average of DX, seeded with the first `period` DX values.
  if (dxVals.length >= period) {
    let prev = 0
    for (let i = 0; i < period; i++) prev += dxVals[i]
    prev /= period
    adxLine.push({ time: bars[dxIdx[period - 1]].time, value: prev })
    for (let i = period; i < dxVals.length; i++) {
      prev = (prev * (period - 1) + dxVals[i]) / period
      adxLine.push({ time: bars[dxIdx[i]].time, value: prev })
    }
  }
  return [
    { key: 'plusDI', color: '#26a69a', points: plusDI },
    { key: 'minusDI', color: '#ef5350', points: minusDI },
    { key: 'adx', color: '#f0a020', points: adxLine },
  ]
}

/** Supertrend: ATR bands that flip with the close, drawn as a single trailing-stop line. */
export function supertrend(bars: Bar[], period: number, mult: number): LinePoint[] {
  const atrs = atrArr(bars, period)
  const out: LinePoint[] = []
  let finalUB = 0
  let finalLB = 0
  let st = 0
  let started = false
  for (let i = 0; i < bars.length; i++) {
    const a = atrs[i]
    if (a == null) continue
    const hl2 = (bars[i].high + bars[i].low) / 2
    const bUB = hl2 + mult * a
    const bLB = hl2 - mult * a
    if (!started) {
      finalUB = bUB
      finalLB = bLB
      st = bars[i].close <= finalUB ? finalUB : finalLB
      started = true
      out.push({ time: bars[i].time, value: st })
      continue
    }
    const prevUB = finalUB
    const prevLB = finalLB
    const prevST = st
    const prevClose = bars[i - 1].close
    finalUB = bUB < prevUB || prevClose > prevUB ? bUB : prevUB
    finalLB = bLB > prevLB || prevClose < prevLB ? bLB : prevLB
    if (prevST === prevUB) st = bars[i].close <= finalUB ? finalUB : finalLB
    else st = bars[i].close >= finalLB ? finalLB : finalUB
    out.push({ time: bars[i].time, value: st })
  }
  return out
}

/** Parabolic SAR: the accelerating stop-and-reverse dots, rendered here as a thin line. */
export function psar(bars: Bar[], step: number, maxStep: number): LinePoint[] {
  const out: LinePoint[] = []
  if (bars.length < 2) return out
  // Seed with an assumed uptrend: extreme point = first high, SAR = first low.
  let bull = true
  let af = step
  let ep = bars[0].high
  let sar = bars[0].low
  for (let i = 1; i < bars.length; i++) {
    sar = sar + af * (ep - sar)
    if (bull) {
      // SAR may not penetrate the prior two lows.
      sar = Math.min(sar, bars[i - 1].low, i >= 2 ? bars[i - 2].low : bars[i - 1].low)
      if (bars[i].low < sar) {
        bull = false
        sar = ep
        ep = bars[i].low
        af = step
      } else if (bars[i].high > ep) {
        ep = bars[i].high
        af = Math.min(af + step, maxStep)
      }
    } else {
      sar = Math.max(sar, bars[i - 1].high, i >= 2 ? bars[i - 2].high : bars[i - 1].high)
      if (bars[i].high > sar) {
        bull = true
        sar = ep
        ep = bars[i].high
        af = step
      } else if (bars[i].low < ep) {
        ep = bars[i].low
        af = Math.min(af + step, maxStep)
      }
    }
    out.push({ time: bars[i].time, value: sar })
  }
  return out
}

/**
 * Ichimoku Cloud, emitted as five line series — the renderer only draws
 * line/histogram series, so there is no senkou A/B cloud fill. Senkou A/B are
 * displaced forward and chikou backward by `disp` bars: real bar times are used
 * where they exist, and times past the last loaded bar are extrapolated with
 * the median bar interval. Chikou points needing times before the first bar
 * are skipped (standard short-data behavior).
 */
export function ichimoku(
  bars: Bar[],
  tenkanP: number,
  kijunP: number,
  senkouBP: number,
  disp: number,
): NamedSeries[] {
  const n = bars.length
  const mid = (i: number, period: number): number => {
    let hi = -Infinity
    let lo = Infinity
    for (let j = i - period + 1; j <= i; j++) {
      if (bars[j].high > hi) hi = bars[j].high
      if (bars[j].low < lo) lo = bars[j].low
    }
    return (hi + lo) / 2
  }
  const interval = barInterval(bars)
  const timeAt = (idx: number): number =>
    idx < n ? bars[idx].time : bars[n - 1].time + (idx - (n - 1)) * interval
  const tenkan: LinePoint[] = []
  const kijun: LinePoint[] = []
  const senkouA: LinePoint[] = []
  const senkouB: LinePoint[] = []
  const chikou: LinePoint[] = []
  for (let i = 0; i < n; i++) {
    const t = i >= tenkanP - 1 ? mid(i, tenkanP) : null
    const k = i >= kijunP - 1 ? mid(i, kijunP) : null
    if (t != null) tenkan.push({ time: bars[i].time, value: t })
    if (k != null) kijun.push({ time: bars[i].time, value: k })
    if (t != null && k != null) senkouA.push({ time: timeAt(i + disp), value: (t + k) / 2 })
    if (i >= senkouBP - 1) senkouB.push({ time: timeAt(i + disp), value: mid(i, senkouBP) })
    if (i >= disp) chikou.push({ time: bars[i - disp].time, value: bars[i].close })
  }
  return [
    { key: 'tenkan', color: '#4c9aff', points: tenkan },
    { key: 'kijun', color: '#e06c75', points: kijun },
    { key: 'senkouA', color: '#26a69a', points: senkouA },
    { key: 'senkouB', color: '#ef5350', points: senkouB },
    { key: 'chikou', color: '#2ecc71', points: chikou },
  ]
}

/**
 * Standard (classic/floor) pivot points from the PRIOR completed UTC day's
 * high/low/close, held flat across each day so the lines render as steps.
 * NOTE: `IndicatorParamSpec` is numeric-only, so only the daily period is
 * offered (weekly/monthly would need a string param type); and since the
 * renderer draws plain line series, each day boundary shows a connecting
 * segment rather than a hard step. On daily bars the "prior day" is simply
 * the prior bar.
 */
export function pivotPoints(bars: Bar[]): NamedSeries[] {
  const series: Record<string, LinePoint[]> = { p: [], r1: [], r2: [], r3: [], s1: [], s2: [], s3: [] }
  const dayOf = (t: number) => Math.floor(t / 86400)
  let prev: { h: number; l: number; c: number } | null = null
  let cur: { key: number; h: number; l: number; c: number } | null = null
  for (const b of bars) {
    const key = dayOf(b.time)
    if (!cur || key !== cur.key) {
      if (cur) prev = { h: cur.h, l: cur.l, c: cur.c }
      cur = { key, h: b.high, l: b.low, c: b.close }
    } else {
      if (b.high > cur.h) cur.h = b.high
      if (b.low < cur.l) cur.l = b.low
      cur.c = b.close
    }
    if (!prev) continue // first loaded day has no prior period; skip
    const p = (prev.h + prev.l + prev.c) / 3
    const range = prev.h - prev.l
    series.p.push({ time: b.time, value: p })
    series.r1.push({ time: b.time, value: 2 * p - prev.l })
    series.s1.push({ time: b.time, value: 2 * p - prev.h })
    series.r2.push({ time: b.time, value: p + range })
    series.s2.push({ time: b.time, value: p - range })
    series.r3.push({ time: b.time, value: prev.h + 2 * (p - prev.l) })
    series.s3.push({ time: b.time, value: prev.l - 2 * (prev.h - p) })
  }
  const colorOf = (k: string) => (k === 'p' ? '#f0a020' : k.startsWith('r') ? '#ef5350' : '#26a69a')
  return Object.entries(series).map(([key, points]) => ({
    key,
    color: colorOf(key),
    points,
    lineWidth: 1,
  }))
}

/**
 * ZigZag: straight segments between swing pivots, where a pivot confirms once
 * price reverses by `deviation` percent from the running extreme. The final
 * leg ends at the current (still unconfirmed) extreme, so it repaints as new
 * bars arrive — inherent to ZigZag, not a bug.
 */
export function zigzag(bars: Bar[], deviation: number): LinePoint[] {
  const out: LinePoint[] = []
  if (bars.length < 2 || deviation <= 0) return out
  const dev = deviation / 100
  const push = (time: number, value: number) => {
    // A same-bar high+low double pivot would break strictly-ascending time
    // order; keep only the newer pivot in that degenerate case.
    if (out.length > 0 && out[out.length - 1].time >= time) out.pop()
    out.push({ time, value })
  }
  let trend = 0 // 1 = up leg, -1 = down leg, 0 = not yet resolved
  let hiIdx = 0
  let loIdx = 0
  for (let i = 1; i < bars.length; i++) {
    if (trend >= 0 && bars[i].high > bars[hiIdx].high) hiIdx = i
    if (trend <= 0 && bars[i].low < bars[loIdx].low) loIdx = i
    if (trend <= 0 && bars[i].high >= bars[loIdx].low * (1 + dev)) {
      push(bars[loIdx].time, bars[loIdx].low)
      trend = 1
      hiIdx = i
    } else if (trend >= 0 && bars[i].low <= bars[hiIdx].high * (1 - dev)) {
      push(bars[hiIdx].time, bars[hiIdx].high)
      trend = -1
      loIdx = i
    }
  }
  if (trend === 1) push(bars[hiIdx].time, bars[hiIdx].high)
  else if (trend === -1) push(bars[loIdx].time, bars[loIdx].low)
  return out
}

/** Aroon: bars since the `length`-window high/low, scaled to 0..100 (most recent extreme on ties). */
export function aroon(bars: Bar[], length: number): NamedSeries[] {
  const up: LinePoint[] = []
  const down: LinePoint[] = []
  if (length >= 1) {
    // Window is the last length+1 bars (current bar included), per the standard definition.
    for (let i = length; i < bars.length; i++) {
      let hiIdx = i - length
      let loIdx = i - length
      for (let j = i - length + 1; j <= i; j++) {
        if (bars[j].high >= bars[hiIdx].high) hiIdx = j
        if (bars[j].low <= bars[loIdx].low) loIdx = j
      }
      up.push({ time: bars[i].time, value: (100 * (length - (i - hiIdx))) / length })
      down.push({ time: bars[i].time, value: (100 * (length - (i - loIdx))) / length })
    }
  }
  return [
    { key: 'up', color: '#26a69a', points: up },
    { key: 'down', color: '#ef5350', points: down },
  ]
}

/** Vortex: VI+ and VI− — vortex movement (|high−prior low|, |low−prior high|) over summed true range. */
export function vortex(bars: Bar[], length: number): NamedSeries[] {
  const n = bars.length
  const plus: LinePoint[] = []
  const minus: LinePoint[] = []
  if (length >= 1 && n > length) {
    const vmP = new Array(n).fill(0)
    const vmM = new Array(n).fill(0)
    const tr = new Array(n).fill(0)
    for (let i = 1; i < n; i++) {
      vmP[i] = Math.abs(bars[i].high - bars[i - 1].low)
      vmM[i] = Math.abs(bars[i].low - bars[i - 1].high)
      const pc = bars[i - 1].close
      tr[i] = Math.max(bars[i].high - bars[i].low, Math.abs(bars[i].high - pc), Math.abs(bars[i].low - pc))
    }
    for (let i = length; i < n; i++) {
      let sp = 0
      let sm = 0
      let st = 0
      for (let j = i - length + 1; j <= i; j++) {
        sp += vmP[j]
        sm += vmM[j]
        st += tr[j]
      }
      if (st === 0) continue
      plus.push({ time: bars[i].time, value: sp / st })
      minus.push({ time: bars[i].time, value: sm / st })
    }
  }
  return [
    { key: 'viPlus', color: '#26a69a', points: plus },
    { key: 'viMinus', color: '#ef5350', points: minus },
  ]
}

// ── Volatility ───────────────────────────────────────────────────────────────

/** Keltner Channels: EMA middle band ± `mult` × ATR. */
export function keltner(bars: Bar[], period: number, mult: number): NamedSeries[] {
  const mid = emaArr(closes(bars), period)
  const atrs = atrArr(bars, period)
  const upper: LinePoint[] = []
  const middle: LinePoint[] = []
  const lower: LinePoint[] = []
  for (let i = 0; i < bars.length; i++) {
    const m = mid[i]
    const a = atrs[i]
    if (m == null || a == null) continue
    const t = bars[i].time
    middle.push({ time: t, value: m })
    upper.push({ time: t, value: m + mult * a })
    lower.push({ time: t, value: m - mult * a })
  }
  return [
    { key: 'upper', color: '#26a69a', points: upper },
    { key: 'middle', color: '#8899a6', points: middle },
    { key: 'lower', color: '#26a69a', points: lower },
  ]
}

/** Donchian Channels: highest high / lowest low over `period`, and their midline. */
export function donchian(bars: Bar[], period: number): NamedSeries[] {
  period = safePeriod(period)
  const upper: LinePoint[] = []
  const middle: LinePoint[] = []
  const lower: LinePoint[] = []
  for (let i = period - 1; i < bars.length; i++) {
    let hi = -Infinity
    let lo = Infinity
    for (let j = i - period + 1; j <= i; j++) {
      if (bars[j].high > hi) hi = bars[j].high
      if (bars[j].low < lo) lo = bars[j].low
    }
    const t = bars[i].time
    upper.push({ time: t, value: hi })
    lower.push({ time: t, value: lo })
    middle.push({ time: t, value: (hi + lo) / 2 })
  }
  return [
    { key: 'upper', color: '#f0a020', points: upper },
    { key: 'middle', color: '#8899a6', points: middle },
    { key: 'lower', color: '#f0a020', points: lower },
  ]
}

/** Rolling standard deviation of close over `period` (population form, matching Bollinger). */
export function stdev(bars: Bar[], period: number): LinePoint[] {
  period = safePeriod(period)
  const out: LinePoint[] = []
  for (let i = period - 1; i < bars.length; i++) {
    let sum = 0
    for (let j = i - period + 1; j <= i; j++) sum += bars[j].close
    const mean = sum / period
    let variance = 0
    for (let j = i - period + 1; j <= i; j++) variance += (bars[j].close - mean) ** 2
    out.push({ time: bars[i].time, value: Math.sqrt(variance / period) })
  }
  return out
}
