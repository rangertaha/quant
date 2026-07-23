// Golden-vector tests for the pure indicator helpers. Fixtures are tiny and
// every expected value is computed BY HAND (arithmetic in comments); values are
// chosen to be exact binary fractions wherever possible so toEqual is exact.

import { describe, expect, it } from 'vitest'
import {
  adx,
  aroon,
  atr,
  awesome,
  bollinger,
  bollingerBandwidth,
  bollingerPercentB,
  cci,
  cmf,
  cmo,
  coppock,
  dema,
  donchian,
  dpo,
  ema,
  envelopes,
  fisher,
  hma,
  keltner,
  macd,
  mfi,
  momentum,
  obv,
  psar,
  roc,
  rsi,
  sma,
  stdev,
  stochastic,
  stochRsi,
  supertrend,
  tema,
  ultimate,
  vortex,
  vwap,
  williamsR,
  wma,
  zigzag,
  type LinePoint,
} from './indicators'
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

describe('bollinger (golden vector)', () => {
  // Same fixture as the %B/Bandwidth tests: closes [10,20,30,40], period=2,
  // mult=2. Every 2-bar window has population sd=5 (mean±5·2=±10 from mean).
  it('matches the hand-computed mean ± mult·populationSD', () => {
    const [upper, middle, lower] = bollinger(closeBars([10, 20, 30, 40]), 2, 2)
    expect(middle.points).toEqual([
      { time: 20, value: 15 },
      { time: 30, value: 25 },
      { time: 40, value: 35 },
    ])
    expect(upper.points.map((p) => p.value)).toEqual([25, 35, 45])
    expect(lower.points.map((p) => p.value)).toEqual([5, 15, 25])
    expectAscendingNoNaN(middle.points)
  })
})

describe('bollingerPercentB period safety', () => {
  // A fractional period (e.g. 20.5 typed into the indicator menu) must NOT index
  // bars at a fractional offset and throw — it must floor like bollinger() does,
  // so the compute cannot crash the whole terminal via the root ErrorBoundary.
  it('floors a fractional period instead of throwing', () => {
    const bars = closeBars([10, 20, 30, 40])
    expect(() => bollingerPercentB(bars, 2.9, 2)).not.toThrow()
    // Same result as the floored integer period.
    expect(bollingerPercentB(bars, 2.9, 2)).toEqual(bollingerPercentB(bars, 2, 2))
    // No NaN/undefined values leak out.
    for (const p of bollingerPercentB(bars, 2.9, 2)) {
      expect(Number.isFinite(p.value)).toBe(true)
    }
  })
})

describe('macd (golden vector)', () => {
  // fast=2 (k=2/3), slow=3 (k=2/4=0.5), signal=2, closes [10,20,...,70] (7
  // bars, times 10..70, a pure linear ramp of step 10).
  // EMA(2) valid from bar1: 15, then 30·⅔+15·⅓=25, 40·⅔+25·⅓=35, 45, 55, 65.
  // EMA(3) valid from bar2: 20, then 40·½+20·½=30, 40, 50, 60.
  // macd = fast−slow, valid from bar2: a CONSTANT 5 at every point — a known
  // property of EMA on a linear ramp (each EMA settles to a fixed lag behind
  // the ramp; the difference between two different-period EMAs' lags is
  // itself constant once both are past their seed). This isn't a degenerate
  // test: a sign-flip (fast/slow swapped) would flip it to −5, and a wrong k
  // formula (e.g. 2/period instead of 2/(period+1)) would break the constancy
  // entirely — both are exactly the bug classes worth guarding against here.
  // signal = EMA(2) of a constant series is that same constant (5); hist
  // (macd−signal) is therefore exactly 0 throughout.
  it('matches the hand-computed EMA-difference and its signal/histogram', () => {
    const closes = [10, 20, 30, 40, 50, 60, 70]
    const [hist, macdLine, signal] = macd(closeBars(closes), 2, 3, 2)
    expect(macdLine.points).toEqual([
      { time: 30, value: 5 },
      { time: 40, value: 5 },
      { time: 50, value: 5 },
      { time: 60, value: 5 },
      { time: 70, value: 5 },
    ])
    expect(signal.points).toEqual([
      { time: 40, value: 5 },
      { time: 50, value: 5 },
      { time: 60, value: 5 },
      { time: 70, value: 5 },
    ])
    expect(hist.points).toEqual([
      { time: 40, value: 0 },
      { time: 50, value: 0 },
      { time: 60, value: 0 },
      { time: 70, value: 0 },
    ])
    expectAscendingNoNaN(macdLine.points)
  })
})

describe('stochastic (golden vector)', () => {
  // kPeriod=2, dPeriod=2. Every bar shares the SAME high=20/low=0, so every
  // 2-bar window's range is fixed at 20 regardless of which bars it spans —
  // %K collapses to exactly 5·close, letting each bar's %K be chosen directly
  // via its close: 10→50, 20→100, 0→0, 15→75.
  const BARS: Bar[] = [
    { time: 10, open: 10, high: 20, low: 0, close: 10, volume: 1 },
    { time: 20, open: 10, high: 20, low: 0, close: 10, volume: 1 },
    { time: 30, open: 20, high: 20, low: 0, close: 20, volume: 1 },
    { time: 40, open: 0, high: 20, low: 0, close: 0, volume: 1 },
    { time: 50, open: 15, high: 20, low: 0, close: 15, volume: 1 },
  ]

  it('matches the hand-computed %K/%D', () => {
    const [k, d] = stochastic(BARS, 2, 2)
    expect(k.points).toEqual([
      { time: 20, value: 50 },
      { time: 30, value: 100 },
      { time: 40, value: 0 },
      { time: 50, value: 75 },
    ])
    expect(d.points).toEqual([
      { time: 30, value: 75 }, // (50+100)/2
      { time: 40, value: 50 }, // (100+0)/2
      { time: 50, value: 37.5 }, // (0+75)/2
    ])
    expectAscendingNoNaN(k.points)
  })
})

describe('vwap (golden vector)', () => {
  // h=l=c so typical price = close directly; volumes chosen for exact
  // cumulative averages: 10, (100+200)/20=15, (300+600)/40=22.5.
  it('matches the hand-computed cumulative volume-weighted average', () => {
    const BARS: Bar[] = [
      { time: 10, open: 10, high: 10, low: 10, close: 10, volume: 10 },
      { time: 20, open: 20, high: 20, low: 20, close: 20, volume: 10 },
      { time: 30, open: 30, high: 30, low: 30, close: 30, volume: 20 },
    ]
    expect(vwap(BARS)).toEqual([
      { time: 10, value: 10 },
      { time: 20, value: 15 },
      { time: 30, value: 22.5 },
    ])
  })
})

describe('momentum / roc (golden vectors)', () => {
  it('momentum is a plain close[i]-close[i-period] difference', () => {
    const pts = momentum(closeBars([10, 20, 35, 40]), 2)
    expect(pts).toEqual([
      { time: 30, value: 25 }, // 35-10
      { time: 40, value: 20 }, // 40-20
    ])
  })

  it('roc is the percentage form of the same difference', () => {
    const pts = roc(closeBars([10, 20, 15, 5]), 2)
    expect(pts).toEqual([
      { time: 30, value: 50 }, // 100*(15-10)/10
      { time: 40, value: -75 }, // 100*(5-20)/20
    ])
  })
})

describe('cci (golden vector)', () => {
  // period=2, h=l=c (tp=close) so every window is exactly 2 typical prices.
  // A 2-element window is always symmetric around its mean, so meanDev is
  // always exactly range/2 and (tp[i]-mean) is always ±range/2 — CCI
  // therefore collapses to a CONSTANT ±1/0.015 = ±200/3 whenever tp[i] is the
  // window's larger (+) or smaller (-) value, regardless of the actual
  // prices. Not a degenerate fixture: a wrong constant (0.015) or a flipped
  // sign would break this immediately.
  it('collapses to ±200/3 by the period=2 structural property', () => {
    const BARS: Bar[] = [10, 20, 12, 26].map((c, i) => ({
      time: (i + 1) * 10,
      open: c,
      high: c,
      low: c,
      close: c,
      volume: 1,
    }))
    const pts = cci(BARS, 2)
    expect(pts[0].value).toBeCloseTo(200 / 3, 10) // window [10,20]: 20 is the max
    expect(pts[1].value).toBeCloseTo(-200 / 3, 10) // window [20,12]: 12 is the min
    expect(pts[2].value).toBeCloseTo(200 / 3, 10) // window [12,26]: 26 is the max
    expect(pts.map((p) => p.time)).toEqual([20, 30, 40])
  })
})

describe('williamsR (golden vector)', () => {
  // period=2. Each window's %R = -100*(hi-close)/(hi-lo).
  const BARS: Bar[] = [
    { time: 10, open: 10, high: 12, low: 8, close: 10, volume: 1 },
    { time: 20, open: 13, high: 14, low: 9, close: 13, volume: 1 },
    { time: 30, open: 8, high: 11, low: 7, close: 8, volume: 1 },
    { time: 40, open: 15, high: 16, low: 10, close: 15, volume: 1 },
  ]
  it('matches the hand-computed %R for each window', () => {
    const pts = williamsR(BARS, 2)
    // window[0,1]: hi=14,lo=8,range=6, close=13 → -100*(14-13)/6
    expect(pts[0].value).toBeCloseTo((-100 * 1) / 6, 10)
    // window[1,2]: hi=14,lo=7,range=7, close=8 → -100*(14-8)/7
    expect(pts[1].value).toBeCloseTo((-100 * 6) / 7, 10)
    // window[2,3]: hi=16,lo=7,range=9, close=15 → -100*(16-15)/9
    expect(pts[2].value).toBeCloseTo(-100 / 9, 10)
    expect(pts.map((p) => p.time)).toEqual([20, 30, 40])
  })
})

describe('obv (golden vector)', () => {
  it('accumulates volume signed by the close-vs-prior-close direction', () => {
    const closes = [10, 15, 12, 12, 20]
    const volumes = [100, 50, 30, 40, 60]
    const BARS: Bar[] = closes.map((c, i) => ({
      time: (i + 1) * 10,
      open: c,
      high: c,
      low: c,
      close: c,
      volume: volumes[i],
    }))
    expect(obv(BARS)).toEqual([
      { time: 10, value: 0 }, // no prior bar
      { time: 20, value: 50 }, // 15>10: +50
      { time: 30, value: 20 }, // 12<15: -30 → 50-30
      { time: 40, value: 20 }, // 12==12: unchanged
      { time: 50, value: 80 }, // 20>12: +60 → 20+60
    ])
  })
})

describe('awesome (golden vector)', () => {
  // fast=2, slow=3, median=(h+l)/2 forming a linear ramp [10,20,30,40,50] —
  // same "EMA/SMA on a ramp settles to a constant" property as the macd test,
  // but for SMA: diff = step·(slow-1)/2 - step·(fast-1)/2 = 10·(3-1)/2 -
  // 10·(2-1)/2 = 10-5 = 5, constant at every valid point.
  it('the fast-minus-slow median SMA settles to a constant on a linear ramp', () => {
    const BARS: Bar[] = [10, 20, 30, 40, 50].map((m, i) => ({
      time: (i + 1) * 10,
      open: m,
      high: m,
      low: m,
      close: m,
      volume: 1,
    }))
    const [ao] = awesome(BARS, 2, 3)
    expect(ao.points).toEqual([
      { time: 30, value: 5 },
      { time: 40, value: 5 },
      { time: 50, value: 5 },
    ])
  })
})

describe('ultimate (golden vector)', () => {
  // p1=2, p2=3, p3=4. BP/TR hand-traced bar by bar:
  //  i=1: pc=10, low=min(9,10)=9 → bp=13-9=4,  tr=max(14,10)-9=5
  //  i=2: pc=13, low=min(7,13)=7 → bp=8-7=1,   tr=max(11,13)-7=6
  //  i=3: pc=8,  low=min(10,8)=8 → bp=15-8=7,  tr=max(16,8)-8=8
  //  i=4: pc=15, low=min(11,15)=11→ bp=12-11=1,tr=max(15,15)-11=4
  // maxP=4 → only i=4 emits:
  //  avg(p1=2)=(7+1)/(8+4)=8/12;  avg(p2=3)=(1+7+1)/(6+8+4)=9/18;
  //  avg(p3=4)=(4+1+7+1)/(5+6+8+4)=13/23
  //  UO = 100·(4·8/12 + 2·9/18 + 13/23)/7
  it('matches the hand-traced buying-pressure/true-range averages', () => {
    const BARS: Bar[] = [
      { time: 10, open: 10, high: 12, low: 8, close: 10, volume: 1 },
      { time: 20, open: 13, high: 14, low: 9, close: 13, volume: 1 },
      { time: 30, open: 8, high: 11, low: 7, close: 8, volume: 1 },
      { time: 40, open: 15, high: 16, low: 10, close: 15, volume: 1 },
      { time: 50, open: 12, high: 15, low: 11, close: 12, volume: 1 },
    ]
    const pts = ultimate(BARS, 2, 3, 4)
    const expected = (100 * (4 * (8 / 12) + 2 * (9 / 18) + 13 / 23)) / 7
    expect(pts).toHaveLength(1)
    expect(pts[0].time).toBe(50)
    expect(pts[0].value).toBeCloseTo(expected, 10)
  })
})

// Golden vectors for the three most stateful indicators (Wilder-recursive
// ADX, ratchet+flip Supertrend, accelerating-AF PSAR) — previously verified
// correct by independent hand-trace but with zero regression coverage, so a
// future refactor could silently reintroduce a bug (as happened once with
// DPO) and nothing would catch it.
describe('adx (stateful golden vector)', () => {
  // period=2. Deltas chosen so DX collapses to clean fractions at every step:
  //  bars[1..5] TR=[3,4,5,3,5], +DM=[2,0,2,0,3], -DM=[0,2,0,0,0].
  //  Seed (k=0,1): trS=7,pS=2,mS=2 → emit(1): pdi=mdi=200/7 → DX=0.
  //  k=2: trS=8.5,pS=3,mS=1 → DX=100*|3-1|/(3+1)=50.
  //  k=3: trS=7.25,pS=1.5,mS=0.5 → DX=100*|1.5-0.5|/2=50.
  //  k=4: trS=8.625,pS=3.75,mS=0.25 → DX=100*3.5/4=87.5.
  //  ADX seeds at mean(DX[0],DX[1])=(0+50)/2=25, then Wilder-recurs:
  //   (25*1+50)/2=37.5, (37.5*1+87.5)/2=62.5.
  const BARS: Bar[] = [
    { time: 10, open: 9, high: 10, low: 8, close: 9, volume: 1 },
    { time: 20, open: 11, high: 12, low: 9, close: 11, volume: 1 },
    { time: 30, open: 8, high: 11, low: 7, close: 8, volume: 1 },
    { time: 40, open: 12, high: 13, low: 8, close: 12, volume: 1 },
    { time: 50, open: 10, high: 12, low: 9, close: 10, volume: 1 },
    { time: 60, open: 14, high: 15, low: 10, close: 14, volume: 1 },
  ]

  it('matches the hand-computed Wilder-smoothed DI/DX/ADX values', () => {
    const [plusDI, minusDI, adxLine] = adx(BARS, 2)
    expect(plusDI.points.map((p) => p.value)).toEqual([
      200 / 7,
      300 / 8.5,
      150 / 7.25,
      375 / 8.625,
    ])
    expect(minusDI.points.map((p) => p.value)).toEqual([200 / 7, 100 / 8.5, 50 / 7.25, 25 / 8.625])
    expect(plusDI.points.map((p) => p.time)).toEqual([30, 40, 50, 60])
    // ADX itself: 0/50/50/87.5 → 25/37.5/62.5 in real-number arithmetic; the
    // last step accumulates a sub-1e-13 float residue through the chained
    // Wilder recursion, so compare with tolerance rather than exact toEqual.
    expect(adxLine.points.map((p) => p.time)).toEqual([40, 50, 60])
    expect(adxLine.points[0].value).toBeCloseTo(25, 10)
    expect(adxLine.points[1].value).toBeCloseTo(37.5, 10)
    expect(adxLine.points[2].value).toBeCloseTo(62.5, 10)
    expectAscendingNoNaN(plusDI.points)
    expectAscendingNoNaN(adxLine.points)
  })
})

describe('supertrend (stateful golden vector)', () => {
  // period=2, mult=1. Bars chosen to exercise: initial seed (upper band,
  // close below it), the "ratchet" narrowing of the upper band while still
  // tracking it (ties ride bUB down but never loosen against the trend), and
  // a flip to the lower band once close breaks above the tightened upper band.
  const BARS: Bar[] = [
    { time: 10, open: 9.5, high: 10, low: 9, close: 9.5, volume: 1 },
    { time: 20, open: 10.5, high: 11, low: 9.5, close: 10.5, volume: 1 },
    { time: 30, open: 9.5, high: 10.5, low: 9, close: 9.5, volume: 1 },
    { time: 40, open: 7.5, high: 9, low: 7, close: 7.5, volume: 1 },
    { time: 50, open: 10.5, high: 11, low: 8, close: 10.5, volume: 1 },
  ]

  it('matches the hand-computed band ratchet and trend flip', () => {
    // ATR(2) (Wilder, seeded from TR[1],TR[2]) = [null,null,1.5,2,2.75].
    // bar2: hl2=9.75, bUB=11.25, bLB=8.25 — seed: close 9.5<=11.25 → st=11.25.
    // bar3: bUB=10 (tightens, 10<11.25) → finalUB=10; finalLB stays 8.25
    //   (prior-track: prevST===prevUB → close 7.5<=10 → st=finalUB=10.
    // bar4: finalUB stays 10 (bUB=12.25 not tighter, close 7.5 not above
    //   prevUB); finalLB moves to bLB=6.75 (prevClose 7.5 < prevLB 8.25) →
    //   prevST(10)===prevUB(10) → close 10.5 > finalUB(10) → FLIP → st=finalLB=6.75.
    const pts = supertrend(BARS, 2, 1)
    expect(pts).toEqual([
      { time: 30, value: 11.25 },
      { time: 40, value: 10 },
      { time: 50, value: 6.75 },
    ])
    expectAscendingNoNaN(pts)
  })
})

describe('psar (stateful golden vector)', () => {
  // step=0.1, maxStep=0.2. Bars trace: two up-bars (AF increments 0.1→0.2,
  // EP tracks the rising high), a break below SAR (bullish→bearish reversal:
  // SAR jumps to the old EP, EP resets to the new low, AF resets to step),
  // then two down-bars (AF re-increments once, EP tracks the falling low,
  // SAR clamped by the max of the trailing two highs).
  const BARS: Bar[] = [
    { time: 10, open: 9.5, high: 10, low: 9, close: 9.5, volume: 1 },
    { time: 20, open: 10.5, high: 11, low: 10, close: 10.5, volume: 1 },
    { time: 30, open: 11.25, high: 12, low: 10.5, close: 11.25, volume: 1 },
    { time: 40, open: 10.25, high: 11.5, low: 9, close: 10.25, volume: 1 },
    { time: 50, open: 9, high: 10, low: 8, close: 9, volume: 1 },
    { time: 60, open: 8, high: 9, low: 7, close: 8, volume: 1 },
  ]

  it('matches the hand-computed AF/EP progression and a bull→bear reversal', () => {
    const pts = psar(BARS, 0.1, 0.2)
    expect(pts).toEqual([
      { time: 20, value: 9 },
      { time: 30, value: 9 },
      { time: 40, value: 12 },
      { time: 50, value: 12 },
      { time: 60, value: 11.5 },
    ])
    expectAscendingNoNaN(pts)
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

  // Bandwidth on the SAME fixture as %B above: sd=5 (population) every window,
  // so band width = 2·mult·sd = 20 throughout; middle is each window's mean.
  //  window [10,20]: middle=15 → 20/15·100 = 133.333…
  //  window [20,30]: middle=25 → 20/25·100 = 80
  //  window [30,40]: middle=35 → 20/35·100 = 57.142857…
  it('bollingerBandwidth matches hand-computed values', () => {
    const pts = bollingerBandwidth(closeBars([10, 20, 30, 40]), 2, 2)
    expect(pts.map((p) => p.value)[0]).toBeCloseTo(400 / 3, 6)
    expect(pts.map((p) => p.value)[1]).toBeCloseTo(80, 10)
    expect(pts.map((p) => p.value)[2]).toBeCloseTo(400 / 7, 6)
    expect(pts[0].time).toBe(20)
    expectAscendingNoNaN(pts)
  })

  // StochRSI rsiLen=2 stochLen=2 smoothK=1 smoothD=1, closes [10,12,11,14,13,16].
  // RSI(2) Wilder at bars[2..5]: 66.667, 88.889, 61.538, 86.486 — each 2-bar
  // %K window's close sits at that window's own extremum, so the ratio is
  // mathematically 0 or 1 regardless of the RSI decimals (the 100-cases use
  // toBeCloseTo: `(100 * (a-b)) / (a-b)` isn't bit-exact 100 in float64 — the
  // `100 *` rounds before the division cancels — but the 0-case is exact
  // since 100*0 is exactly 0 regardless):
  //  window [66.667,88.889]: close=88.889 is the window max → %K≈100
  //  window [88.889,61.538]: close=61.538 is the window min → %K=0 (exact)
  //  window [61.538,86.486]: close=86.486 is the window max → %K≈100
  // smoothK=smoothD=1 is a no-op SMA (period-1 sum), so k/d equal kRaw exactly.
  it('stochRsi matches hand-computed values (extrema collapse to 0/100)', () => {
    const series = stochRsi(closeBars([10, 12, 11, 14, 13, 16]), 2, 2, 1, 1)
    const k = series.find((s) => s.key === 'k')!.points
    const d = series.find((s) => s.key === 'd')!.points
    const kVals = k.map((p) => p.value)
    const dVals = d.map((p) => p.value)
    expect(kVals[0]).toBeCloseTo(100, 10)
    expect(kVals[1]).toBe(0)
    expect(kVals[2]).toBeCloseTo(100, 10)
    expect(dVals).toEqual(kVals) // smoothD=1 is a no-op, so d === k exactly
    expect(k.map((p) => p.time)).toEqual([40, 50, 60])
    expectAscendingNoNaN(k)
    expectAscendingNoNaN(d)
  })

  // Fisher Transform: trigger must lag fisher by exactly one bar (TradingView's
  // convention: trigger[i] = fisher[i-1], trigger[0] = the initial seed 0).
  // This locks in the exact subtlety a review flagged: the source pushes
  // `fishPrev` onto trigger BEFORE updating fishPrev to the new value — swap
  // that order and this test catches it without needing hand-computed
  // logarithms (which the transform's math otherwise requires).
  it('fisher trigger lags fisher by exactly one bar', () => {
    const series = fisher(closeBars([10, 20, 30, 40, 32, 25]), 2)
    const fish = series.find((s) => s.key === 'fisher')!.points
    const trigger = series.find((s) => s.key === 'trigger')!.points
    expect(trigger.length).toBe(fish.length)
    expect(trigger[0].value).toBe(0) // seeded fishPrev, before any bar
    for (let i = 1; i < trigger.length; i++) expect(trigger[i].value).toBe(fish[i - 1].value)
    expectAscendingNoNaN(fish)
  })

  // Coppock wmaLen=2, roc1=1, roc2=2, closes [100,200,300,400,500,600] (each
  // +100 so ROC% comes out in clean fractions). ROC(1) at bars[1..5]:
  // [100,50,100/3,25,20]; ROC(2) at bars[2..5]: [200,100,200/3,50]. Summed
  // where both exist (bars 2..5): [250, 400/3+100=... ] — see the exact
  // fraction chain below (WMA denom = period·(period+1)/2 = 3):
  //  sv = [250, 100/3+100, 25+200/3, 70] = [250, 400/3, 275/3, 70]
  //  wma[1] = (250·1 + 400/3·2)/3 = 1550/9 ≈ 172.222
  //  wma[2] = (400/3·1 + 275/3·2)/3 = 950/9  ≈ 105.556
  //  wma[3] = (275/3·1 + 70·2)/3   = 695/9  ≈  77.222
  it('coppock matches hand-computed values (asymmetric roc1/roc2 periods)', () => {
    const pts = coppock(closeBars([100, 200, 300, 400, 500, 600]), 2, 1, 2)
    const vals = pts.map((p) => p.value)
    expect(vals[0]).toBeCloseTo(1550 / 9, 6)
    expect(vals[1]).toBeCloseTo(950 / 9, 6)
    expect(vals[2]).toBeCloseTo(695 / 9, 6)
    expect(pts.map((p) => p.time)).toEqual([40, 50, 60])
    expectAscendingNoNaN(pts)
  })

  it('all batch-2 indicators emit nothing on too-short data', () => {
    expect(cmo(closeBars([10]), 2)).toEqual([])
    expect(dema(closeBars([10, 20]), 5)).toEqual([])
    expect(tema(closeBars([10, 20]), 5)).toEqual([])
    expect(bollingerPercentB(closeBars([10]), 2, 2)).toEqual([])
    expect(bollingerBandwidth(closeBars([10]), 2, 2)).toEqual([])
    expect(stochRsi(closeBars([10, 20]), 5, 5, 3, 3)).toEqual([
      { key: 'k', color: expect.any(String), points: [] },
      { key: 'd', color: expect.any(String), points: [] },
    ])
    expect(fisher(closeBars([10]), 5)).toEqual([
      { key: 'fisher', color: expect.any(String), points: [] },
      { key: 'trigger', color: expect.any(String), points: [] },
    ])
    expect(coppock(closeBars([10, 20]), 10, 14, 11)).toEqual([])
  })
})

// Bars used by the invalid-period tolerance suite below (distinct fixture:
// 30 bars of realistic OHLC, not the golden-vector closeBars() shape).
const invalidPeriodBars: Bar[] = Array.from({ length: 30 }, (_, i) => ({
  time: 1_700_000_000 + i * 60,
  open: 100 + i,
  high: 105 + i,
  low: 95 + i,
  close: 100 + i,
  volume: 10,
}))

// An invalid period (0 / negative / non-integer / NaN) previously made these
// composite indicators start their loop at `bars[-1]` and throw — which, with no
// error boundary, blanked the whole terminal. safePeriod clamps at the compute
// entry, so they must return safely instead.
describe('indicators tolerate an invalid period without throwing', () => {
  const bad = [0, -5, 1.5, NaN]

  it('bollinger', () => {
    for (const p of bad) expect(() => bollinger(invalidPeriodBars, p, 2)).not.toThrow()
  })
  it('stochastic (both periods)', () => {
    for (const p of bad) expect(() => stochastic(invalidPeriodBars, p, p)).not.toThrow()
  })
  it('cci / williamsR / stdev / donchian', () => {
    for (const p of bad) {
      expect(() => cci(invalidPeriodBars, p)).not.toThrow()
      expect(() => williamsR(invalidPeriodBars, p)).not.toThrow()
      expect(() => stdev(invalidPeriodBars, p)).not.toThrow()
      expect(() => donchian(invalidPeriodBars, p)).not.toThrow()
    }
  })
  it('momentum / roc (a NEGATIVE period indexes bars[i-period] out of range)', () => {
    for (const p of bad) {
      expect(() => momentum(invalidPeriodBars, p)).not.toThrow()
      expect(() => roc(invalidPeriodBars, p)).not.toThrow()
    }
  })
  it('atr / adx (a NEGATIVE period dereferences bars[-1].time)', () => {
    for (const p of bad) {
      expect(() => atr(invalidPeriodBars, p)).not.toThrow()
      expect(() => adx(invalidPeriodBars, p)).not.toThrow()
    }
  })
  it('ultimate (a negative maxP starts the emit loop at a negative index)', () => {
    for (const p of bad) expect(() => ultimate(invalidPeriodBars, p, p, p)).not.toThrow()
  })
  it('mfi / cmf (missing the safePeriod guard other volume indicators already have)', () => {
    for (const p of bad) {
      expect(() => mfi(invalidPeriodBars, p)).not.toThrow()
      expect(() => cmf(invalidPeriodBars, p)).not.toThrow()
    }
  })

  it('still produces correct-length output for a valid period', () => {
    // period 5 over 30 bars -> 26 points (warmup of period-1).
    const [mid] = bollinger(invalidPeriodBars, 5, 2).filter((s) => s.key === 'middle')
    expect(mid.points).toHaveLength(26)
  })
})

describe('stdev / donchian (golden vectors)', () => {
  it('stdev matches the population-sd fixture shared with bollinger', () => {
    // Same fixture as the bollinger golden test: closes [10,20,30,40] period=2
    // — every 2-bar window has population sd=5.
    expect(stdev(closeBars([10, 20, 30, 40]), 2)).toEqual([
      { time: 20, value: 5 },
      { time: 30, value: 5 },
      { time: 40, value: 5 },
    ])
  })

  it('donchian matches the hand-computed rolling high/low/mid', () => {
    const BARS: Bar[] = [
      { time: 10, open: 10, high: 12, low: 8, close: 10, volume: 1 },
      { time: 20, open: 12, high: 14, low: 9, close: 12, volume: 1 },
      { time: 30, open: 9, high: 11, low: 7, close: 9, volume: 1 },
      { time: 40, open: 13, high: 16, low: 10, close: 13, volume: 1 },
    ]
    const [upper, middle, lower] = donchian(BARS, 2)
    // window[0,1]: hi=max(12,14)=14 lo=min(8,9)=8 mid=11
    // window[1,2]: hi=max(14,11)=14 lo=min(9,7)=7 mid=10.5
    // window[2,3]: hi=max(11,16)=16 lo=min(7,10)=7 mid=11.5
    expect(upper.points.map((p) => p.value)).toEqual([14, 14, 16])
    expect(lower.points.map((p) => p.value)).toEqual([8, 7, 7])
    expect(middle.points.map((p) => p.value)).toEqual([11, 10.5, 11.5])
    expect(upper.points.map((p) => p.time)).toEqual([20, 30, 40])
  })
})

describe('keltner (golden vector)', () => {
  // period=2, mult=1. Same 5-bar fixture as the supertrend golden test —
  // ATR(2) there was hand-traced as [null,null,1.5,2,2.75]; EMA(2) of the
  // closes [9.5,10.5,9.5,7.5,10.5] (k=2/3) traced below.
  const BARS: Bar[] = [
    { time: 10, open: 9.5, high: 10, low: 9, close: 9.5, volume: 1 },
    { time: 20, open: 10.5, high: 11, low: 9.5, close: 10.5, volume: 1 },
    { time: 30, open: 9.5, high: 10.5, low: 9, close: 9.5, volume: 1 },
    { time: 40, open: 7.5, high: 9, low: 7, close: 7.5, volume: 1 },
    { time: 50, open: 10.5, high: 11, low: 8, close: 10.5, volume: 1 },
  ]

  it('matches the hand-computed EMA-middle ± mult·ATR', () => {
    // EMA(2), k=2/3, seed=(9.5+10.5)/2=10 @bar1:
    //  bar2: 9.5·⅔+10·⅓ = 29/3;  bar3: 7.5·⅔+29/3·⅓ = 74/9;  bar4: 10.5·⅔+74/9·⅓ = 263/27
    // ATR(2) valid from bar2: [1.5, 2, 2.75] (from the supertrend test).
    // Both valid only from bar2 on (EMA needs bar1+, ATR needs bar2+).
    const [upper, middle, lower] = keltner(BARS, 2, 1)
    expect(middle.points.map((p) => p.value)[0]).toBeCloseTo(29 / 3, 10)
    expect(middle.points.map((p) => p.value)[1]).toBeCloseTo(74 / 9, 10)
    expect(middle.points.map((p) => p.value)[2]).toBeCloseTo(263 / 27, 10)
    expect(upper.points.map((p) => p.value)[0]).toBeCloseTo(29 / 3 + 1.5, 10)
    expect(lower.points.map((p) => p.value)[0]).toBeCloseTo(29 / 3 - 1.5, 10)
    expect(upper.points.map((p) => p.value)[2]).toBeCloseTo(263 / 27 + 2.75, 10)
    expect(lower.points.map((p) => p.value)[2]).toBeCloseTo(263 / 27 - 2.75, 10)
    expect(middle.points.map((p) => p.time)).toEqual([30, 40, 50])
  })
})

describe('aroon (golden vector)', () => {
  // length=2 → a 3-bar window [i-2,i-1,i] per the function's own convention.
  const BARS: Bar[] = [
    { time: 10, open: 10, high: 10, low: 5, close: 10, volume: 1 },
    { time: 20, open: 15, high: 15, low: 8, close: 15, volume: 1 },
    { time: 30, open: 12, high: 12, low: 6, close: 12, volume: 1 },
    { time: 40, open: 20, high: 20, low: 10, close: 20, volume: 1 },
    { time: 50, open: 14, high: 14, low: 9, close: 14, volume: 1 },
  ]

  it('matches the hand-computed bars-since-extreme, scaled to 0..100', () => {
    const [up, down] = aroon(BARS, 2)
    // i=2 window[0,1,2]: high max is bar1(15), 1 bar back → up=100·(2-1)/2=50
    //                    low min is bar0(5), 2 bars back → down=100·(2-2)/2=0
    // i=3 window[1,2,3]: high max is bar3(20), 0 back → up=100
    //                    low min is bar2(6), 1 back → down=100·(2-1)/2=50
    // i=4 window[2,3,4]: high max is bar3(20), 1 back → up=50
    //                    low min is bar2(6), 2 back → down=0
    expect(up.points.map((p) => p.value)).toEqual([50, 100, 50])
    expect(down.points.map((p) => p.value)).toEqual([0, 50, 0])
    expect(up.points.map((p) => p.time)).toEqual([30, 40, 50])
  })
})

describe('vortex (golden vector)', () => {
  // length=2. Built so VI+ and VI- differ at every point (a plus/minus
  // label swap would be caught, unlike a fixture where they coincide).
  const BARS: Bar[] = [
    { time: 10, open: 9, high: 10, low: 8, close: 9, volume: 1 },
    { time: 20, open: 11, high: 13, low: 9, close: 11, volume: 1 },
    { time: 30, open: 8, high: 11, low: 6, close: 8, volume: 1 },
    { time: 40, open: 12, high: 14, low: 7, close: 12, volume: 1 },
  ]
  it('matches the hand-traced +VM/-VM/TR sums', () => {
    // i=1: vmP=|13-8|=5  vmM=|9-10|=1  tr=max(13-9,|13-9|,|9-9|)=4
    // i=2: vmP=|11-9|=2  vmM=|6-13|=7  tr=max(11-6,|11-11|,|6-11|)=5
    // i=3: vmP=|14-6|=8  vmM=|7-11|=4  tr=max(14-7,|14-8|,|7-8|)=7
    // window i=2 (j=1,2): sp=5+2=7 sm=1+7=8 st=4+5=9 → VI+=7/9 VI-=8/9
    // window i=3 (j=2,3): sp=2+8=10 sm=7+4=11 st=5+7=12 → VI+=10/12 VI-=11/12
    const [plus, minus] = vortex(BARS, 2)
    expect(plus.points.map((p) => p.value)[0]).toBeCloseTo(7 / 9, 10)
    expect(minus.points.map((p) => p.value)[0]).toBeCloseTo(8 / 9, 10)
    expect(plus.points.map((p) => p.value)[1]).toBeCloseTo(10 / 12, 10)
    expect(minus.points.map((p) => p.value)[1]).toBeCloseTo(11 / 12, 10)
    expect(plus.points.map((p) => p.time)).toEqual([30, 40])
  })
})

describe('envelopes (golden vector)', () => {
  it('matches SMA basis ± percent bands', () => {
    // period=2 percent=10, closes [10,20,30,40]: SMA windows are 15,25,35.
    const [upper, basis, lower] = envelopes(closeBars([10, 20, 30, 40]), 2, 10)
    expect(basis.points.map((p) => p.value)).toEqual([15, 25, 35])
    // upper/lower go through `m * (1 ± 0.1)`, which isn't exact for m=25
    // (25*1.1 = 27.500000000000004) — compare with tolerance, not toEqual.
    const upperVals = upper.points.map((p) => p.value)
    const lowerVals = lower.points.map((p) => p.value)
    ;[16.5, 27.5, 38.5].forEach((v, i) => expect(upperVals[i]).toBeCloseTo(v, 10))
    ;[13.5, 22.5, 31.5].forEach((v, i) => expect(lowerVals[i]).toBeCloseTo(v, 10))
  })
})

describe('hma (golden vector)', () => {
  it('reproduces a linear ramp exactly (the well-known HMA-on-a-line identity)', () => {
    // period=4 → half=2, sqrtN=2. On a perfectly linear input, HMA has zero
    // lag and exactly reproduces the ramp — the same identity already used
    // to verify HMA by hand-trace in an earlier finder pass; this locks it
    // in as a regression test instead of just a one-off manual check.
    const pts = hma(closeBars([1, 2, 3, 4, 5, 6, 7, 8]), 4)
    expect(pts.map((p) => p.value)).toEqual([5, 6, 7, 8])
  })
})

describe('zigzag (golden vector)', () => {
  it('matches the hand-traced pivot sequence at a 10% deviation threshold', () => {
    // Flat bars (high=low=close) tracing: down leg to bar1 (90, -10% from
    // 100), up leg to bar2 (110, +22% from 90), down leg to bar3 (95, -14%
    // from 110), up leg to bar4 (120, +26% from 95) — every leg exceeds the
    // 10% deviation, so every extreme becomes a confirmed pivot, plus the
    // final open leg flushed at the end (trend=1 → push the last high).
    const BARS: Bar[] = [100, 90, 110, 95, 120].map((p, i) => ({
      time: (i + 1) * 10,
      open: p,
      high: p,
      low: p,
      close: p,
      volume: 1,
    }))
    expect(zigzag(BARS, 10)).toEqual([
      { time: 10, value: 100 },
      { time: 20, value: 90 },
      { time: 30, value: 110 },
      { time: 40, value: 95 },
      { time: 50, value: 120 },
    ])
  })
})
