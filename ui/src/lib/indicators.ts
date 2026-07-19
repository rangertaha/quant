import type { Bar } from '../types'

// Chart-overlay indicators.
//
// IMPORTANT: these are DISPLAY-ONLY approximations for the chart. The engine's
// authoritative SMA/EMA live in Rust (src/data/indicators.rs, exposed to SQL by
// src/data/udwf.rs, which exists precisely so research and live never diverge).
// For true parity the server should grow an endpoint that returns indicator
// values from the same udwf; until then, do not trade off these lines.

export interface LinePoint {
  time: number
  value: number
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
