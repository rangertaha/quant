// Golden-vector tests for the pure indicator helpers. Fixtures are tiny and
// every expected value is computed BY HAND (arithmetic in comments); values are
// chosen to be exact binary fractions wherever possible so toEqual is exact.

import { describe, expect, it } from 'vitest'
import { atr, bollingerPercentB, cmo, dema, dpo, ema, rsi, sma, tema, wma, type LinePoint } from './indicators'
import type { Bar } from '../types'

/** Build close-only bars (H/L/O don't matter for close-based helpers). */
function closeBars(closes: number[]): Bar[] {
  return closes.map((c, i) => ({
    time: (i + 1) * 10,
    open: c,
    high: c,
    low: c,
    close: c,
    volume: 1,
  }))
}

function expectAscendingNoNaN(pts: LinePoint[]) {
  for (let i = 0; i < pts.length; i++) {
    expect(Number.isNaN(pts[i].value)).toBe(false)
    if (i > 0) expect(pts[i].time).toBeGreaterThan(pts[i - 1].time)
  }
}

// Closes 3,6,9,12,15 (times 10..50): an arithmetic ramp with step 3 keeps
// SMA/EMA/WMA goldens exact.
const RAMP = closeBars([3, 6, 9, 12, 15])

describe('sma', () => {
  it('matches the hand-computed 3-period means of the ramp', () => {
    // (3+6+9)/3=6 @t30, (6+9+12)/3=9 @t40, (9+12+15)/3=12 @t50
    expect(sma(RAMP, 3)).toEqual([
      { time: 30, value: 6 },
      { time: 40, value: 9 },
      { time: 50, value: 12 },
    ])
  })

  it('aligns output to bars[period-1..] and stays clean', () => {
    const out = sma(RAMP, 3)
    expect(out).toHaveLength(RAMP.length - 3 + 1)
    expect(out[0].time).toBe(RAMP[2].time)
    expectAscendingNoNaN(out)
  })

  it('handles degenerate inputs', () => {
    expect(sma(RAMP, 0)).toEqual([]) // period < 1
    expect(sma(closeBars([3, 6]), 3)).toEqual([]) // fewer bars than period
    // period 1 is the identity on closes
    expect(sma(closeBars([3, 6]), 1).map((p) => p.value)).toEqual([3, 6])
  })
})

describe('ema', () => {
  it('seeds with the SMA of the first period, then smooths with k=2/(n+1)', () => {
    // period 3 → k = 2/4 = 0.5. Seed = SMA(3,6,9) = 6 @t30.
    // t40: 12*0.5 + 6*0.5 = 9;  t50: 15*0.5 + 9*0.5 = 12.
    expect(ema(RAMP, 3)).toEqual([
      { time: 30, value: 6 },
      { time: 40, value: 9 },
      { time: 50, value: 12 },
    ])
  })

  it('returns [] when there are fewer bars than the period', () => {
    expect(ema(closeBars([3, 6]), 3)).toEqual([])
    expect(ema(RAMP, 0)).toEqual([])
  })

  it('output aligns from bars[period-1] with ascending times, no NaN', () => {
    const out = ema(RAMP, 3)
    expect(out[0].time).toBe(RAMP[2].time)
    expect(out).toHaveLength(RAMP.length - 3 + 1)
    expectAscendingNoNaN(out)
  })
})

describe('wma', () => {
  it('weights linearly, heaviest on the latest bar', () => {
    // period 3, denom = 3*4/2 = 6.
    // t30: (3*1 + 6*2 + 9*3)/6 = 42/6 = 7
    // t40: (6*1 + 9*2 + 12*3)/6 = 60/6 = 10
    // t50: (9*1 + 12*2 + 15*3)/6 = 78/6 = 13
    expect(wma(RAMP, 3)).toEqual([
      { time: 30, value: 7 },
      { time: 40, value: 10 },
      { time: 50, value: 13 },
    ])
  })

  it('aligns and stays clean', () => {
    const out = wma(RAMP, 3)
    expect(out).toHaveLength(RAMP.length - 3 + 1)
    expect(out[0].time).toBe(RAMP[2].time)
    expectAscendingNoNaN(out)
    expect(wma(closeBars([3]), 3)).toEqual([])
  })
})

describe('rsi', () => {
  it('matches the hand-computed Wilder recursion', () => {
    // Closes 10,11,10,12,11,13 (times 10..60), period 3.
    // Deltas: +1, −1, +2, −1, +2.
    // Seed over the first 3 deltas: gains 1+2=3, losses 1 → avgGain=1, avgLoss=1/3.
    //   RS = 1/(1/3) = 3 → RSI = 100 − 100/(1+3) = 75  @t40.
    // t50 (d=−1): avgGain = (1*2+0)/3 = 2/3; avgLoss = ((1/3)*2+1)/3 = 5/9.
    //   RS = (2/3)/(5/9) = 6/5 → RSI = 100 − 100/(11/5) = 100 − 500/11 = 600/11 ≈ 54.5454…
    // t60 (d=+2): avgGain = ((2/3)*2+2)/3 = 10/9; avgLoss = ((5/9)*2)/3 = 10/27.
    //   RS = (10/9)/(10/27) = 3 → RSI = 75.
    const bars = closeBars([10, 11, 10, 12, 11, 13])
    const out = rsi(bars, 3)
    expect(out.map((p) => p.time)).toEqual([40, 50, 60])
    expect(out[0].value).toBe(75)
    expect(out[1].value).toBeCloseTo(600 / 11, 12)
    expect(out[2].value).toBeCloseTo(75, 12)
    expectAscendingNoNaN(out)
  })

  it('pegs at 100 when there are no losses (avgLoss = 0)', () => {
    const out = rsi(closeBars([1, 2, 3, 4, 5]), 2)
    expect(out.map((p) => p.value)).toEqual([100, 100, 100])
  })

  it('returns [] without enough bars', () => {
    expect(rsi(closeBars([1, 2, 3]), 3)).toEqual([]) // needs > period bars
    expect(rsi(closeBars([1, 2, 3]), 0)).toEqual([])
  })
})

describe('atr', () => {
  // Fixture chosen so each bar's true range is exact and easy to verify:
  //   t10: h12 l10 c11         (no TR for the first bar)
  //   t20: h13 l11 c12  TR = max(13−11, |13−11|, |11−11|) = max(2,2,0) = 2
  //   t30: h15 l12 c14  TR = max(15−12, |15−12|, |12−12|) = max(3,3,0) = 3
  //   t40: h18 l14 c16  TR = max(18−14, |18−14|, |14−14|) = max(4,4,0) = 4
  //   t50: h17 l14 c15  TR = max(17−14, |17−16|, |14−16|) = max(3,1,2) = 3
  const BARS: Bar[] = [
    { time: 10, open: 11, high: 12, low: 10, close: 11, volume: 1 },
    { time: 20, open: 11, high: 13, low: 11, close: 12, volume: 1 },
    { time: 30, open: 12, high: 15, low: 12, close: 14, volume: 1 },
    { time: 40, open: 14, high: 18, low: 14, close: 16, volume: 1 },
    { time: 50, open: 16, high: 17, low: 14, close: 15, volume: 1 },
  ]

  it("seeds with the mean TR, then applies Wilder's smoothing", () => {
    // period 3: seed = (2+3+4)/3 = 3 @t40 (bars[period].time).
    // t50: (3*(3−1) + 3)/3 = 9/3 = 3.
    expect(atr(BARS, 3)).toEqual([
      { time: 40, value: 3 },
      { time: 50, value: 3 },
    ])
  })

  it('emits one point per bar from bars[period] on, ascending, no NaN', () => {
    const out = atr(BARS, 3)
    expect(out).toHaveLength(BARS.length - 3)
    expect(out[0].time).toBe(BARS[3].time)
    expectAscendingNoNaN(out)
  })

  it('returns [] without more bars than the period', () => {
    expect(atr(BARS.slice(0, 3), 3)).toEqual([])
  })
})

describe('dpo', () => {
  // Regression: the shift was applied to the close instead of the SMA,
  // silently implementing StockCharts' displaced-plot variant instead of the
  // documented TradingView non-centered form close[i] − SMA(n)[i − (n/2+1)].
  //
  // Hand computation, length=4 → shift = floor(4/2)+1 = 3,
  // closes = [10,12,14,16,18,20,22,24]:
  //   SMA(4)[3] = (10+12+14+16)/4 = 13     SMA(4)[4] = 15
  //   DPO[6] = close[6] − SMA[6−3] = 22 − 13 = 9
  //   DPO[7] = close[7] − SMA[7−3] = 24 − 15 = 9
  it('subtracts the shifted SMA from the current close (TV non-centered)', () => {
    const pts = dpo(closeBars([10, 12, 14, 16, 18, 20, 22, 24]), 4)
    expect(pts.map((p) => p.value)).toEqual([9, 9])
    // First emittable index: needs SMA at i−3 → i ≥ 6 (SMA(4) starts at 3).
    expect(pts[0].time).toBe(closeBars([10, 12, 14, 16, 18, 20, 22, 24])[6].time)
    expectAscendingNoNaN(pts)
  })

  it('emits nothing on data too short for the shifted SMA', () => {
    expect(dpo(closeBars([10, 12, 14, 16, 18, 20]), 4)).toEqual([])
  })
})

describe('F3 batch 2 golden vectors', () => {
  // CMO length=2, closes [10,12,11,14,13]. Windows of 2 deltas:
  //  i=2: +2(up),-1(dn) → 100*(2-1)/(2+1) = 33.333…
  //  i=3: -1(dn),+3(up) → 100*(3-1)/4 = 50
  //  i=4: +3(up),-1(dn) → 100*(3-1)/4 = 50
  it('cmo matches hand-computed values', () => {
    const pts = cmo(closeBars([10, 12, 11, 14, 13]), 2)
    expect(pts.map((p) => p.value)).toEqual([100 / 3, 50, 50])
    expect(pts[0].time).toBe(30) // bars[2]
    expectAscendingNoNaN(pts)
  })

  // DEMA length=2, closes [10,20,30,40,50]. EMA1=[_,15,25,35,45];
  // EMA2 aligned {2:20,3:30,4:40}; DEMA = 2·EMA1 − EMA2:
  //  i=2: 2·25−20=30, i=3: 2·35−30=40, i=4: 2·45−40=50.
  it('dema matches hand-computed values', () => {
    const pts = dema(closeBars([10, 20, 30, 40, 50]), 2)
    expect(pts.map((p) => p.value)).toEqual([30, 40, 50])
    expect(pts[0].time).toBe(30)
    expectAscendingNoNaN(pts)
  })

  // TEMA length=2, same ramp. EMA3 aligned {3:25,4:35}; TEMA=3·E1−3·E2+E3:
  //  i=3: 3·35−3·30+25=40, i=4: 3·45−3·40+35=50.
  it('tema matches hand-computed values', () => {
    const pts = tema(closeBars([10, 20, 30, 40, 50]), 2)
    expect(pts.map((p) => p.value)).toEqual([40, 50])
    expect(pts[0].time).toBe(40)
    expectAscendingNoNaN(pts)
  })

  // %B period=2 mult=2, closes [10,20,30,40]. Each window: sd=5, band width 20,
  // and close sits 15 above the lower band → %B = 15/20 = 0.75 throughout.
  it('bollingerPercentB matches hand-computed values', () => {
    const pts = bollingerPercentB(closeBars([10, 20, 30, 40]), 2, 2)
    expect(pts.map((p) => p.value)).toEqual([0.75, 0.75, 0.75])
    expect(pts[0].time).toBe(20) // bars[period-1]
    expectAscendingNoNaN(pts)
  })

  it('all batch-2 indicators emit nothing on too-short data', () => {
    expect(cmo(closeBars([10]), 2)).toEqual([])
    expect(dema(closeBars([10, 20]), 5)).toEqual([])
    expect(tema(closeBars([10, 20]), 5)).toEqual([])
    expect(bollingerPercentB(closeBars([10]), 2, 2)).toEqual([])
  })
})
