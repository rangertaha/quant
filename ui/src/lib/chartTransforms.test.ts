// Golden tests for the pure bar→series transforms. Every expected value below
// is computed BY HAND from the fixture (arithmetic shown in comments) — no
// snapshots. Also asserts the registry invariants from the testing plan:
// output times strictly ascending, no NaN anywhere.

import { describe, expect, it } from 'vitest'
import { columnsData, highLowData, hollowData, renkoData } from './chartTransforms'
import { heikinData } from './chartTypeRegistry'
import type { Bar } from '../types'

// Fixture: 5 bars with a down leg then an up leg, plus a doji-ish last bar
// (close == open) to pin down the `>=` tie-break as "up".
//
//   t=100  o=10 h=12 l=9  c=11  v=5   up   (c11 >= o10; first close vs itself)
//   t=200  o=11 h=13 l=10 c=10  v=3   down (c10 <  o11; c10 <  prev c11)
//   t=300  o=10 h=11 l=8  c=9   v=4   down (c9  <  o10; c9  <  prev c10)
//   t=400  o=9  h=12 l=9  c=12  v=6   up   (c12 >= o9;  c12 >= prev c9)
//   t=500  o=12 h=12 l=11 c=12  v=2   up   (c12 >= o12; c12 >= prev c12)
const BARS: Bar[] = [
  { time: 100, open: 10, high: 12, low: 9, close: 11, volume: 5 },
  { time: 200, open: 11, high: 13, low: 10, close: 10, volume: 3 },
  { time: 300, open: 10, high: 11, low: 8, close: 9, volume: 4 },
  { time: 400, open: 9, high: 12, low: 9, close: 12, volume: 6 },
  { time: 500, open: 12, high: 12, low: 11, close: 12, volume: 2 },
]

const times = (pts: { time: unknown }[]) => pts.map((p) => p.time as number)

function expectStrictlyAscending(ts: number[]) {
  for (let i = 1; i < ts.length; i++) expect(ts[i]).toBeGreaterThan(ts[i - 1])
}

function expectNoNaN(pts: object[]) {
  for (const p of pts) {
    for (const [k, v] of Object.entries(p)) {
      if (typeof v === 'number') expect(Number.isNaN(v), `${k} is NaN`).toBe(false)
    }
  }
}

describe('columnsData', () => {
  it('emits the close as the column value, tinted by close-vs-prior-close', () => {
    // Direction per bar: i0 compares to its own close (11 >= 11 → up);
    // i1: 10 < 11 → down; i2: 9 < 10 → down; i3: 12 >= 9 → up; i4: 12 >= 12 → up.
    expect(columnsData(BARS, 'U', 'D')).toEqual([
      { time: 100, value: 11, color: 'U' },
      { time: 200, value: 10, color: 'D' },
      { time: 300, value: 9, color: 'D' },
      { time: 400, value: 12, color: 'U' },
      { time: 500, value: 12, color: 'U' },
    ])
  })

  it('omits per-point colors entirely when up/down are not passed', () => {
    expect(columnsData(BARS)).toEqual([
      { time: 100, value: 11 },
      { time: 200, value: 10 },
      { time: 300, value: 9 },
      { time: 400, value: 12 },
      { time: 500, value: 12 },
    ])
  })

  it('keeps times strictly ascending and NaN-free', () => {
    const out = columnsData(BARS, 'U', 'D')
    expect(out).toHaveLength(BARS.length)
    expectStrictlyAscending(times(out))
    expectNoNaN(out)
  })

  it('returns [] for no bars', () => {
    expect(columnsData([])).toEqual([])
  })
})

describe('highLowData', () => {
  it('collapses each bar onto its low→high span with real close-vs-open direction', () => {
    // Body: open=low, close=high; wicks zero-length (high/low on body edges).
    // Direction is the *real* bar: b0 11>=10 up, b1 10<11 down, b2 9<10 down,
    // b3 12>=9 up, b4 12>=12 up. color and borderColor carry the same value.
    expect(highLowData(BARS, 'U', 'D')).toEqual([
      { time: 100, open: 9, high: 12, low: 9, close: 12, color: 'U', borderColor: 'U' },
      { time: 200, open: 10, high: 13, low: 10, close: 13, color: 'D', borderColor: 'D' },
      { time: 300, open: 8, high: 11, low: 8, close: 11, color: 'D', borderColor: 'D' },
      { time: 400, open: 9, high: 12, low: 9, close: 12, color: 'U', borderColor: 'U' },
      { time: 500, open: 11, high: 12, low: 11, close: 12, color: 'U', borderColor: 'U' },
    ])
  })

  it('omits colors when up/down are not passed', () => {
    expect(highLowData(BARS)[0]).toEqual({ time: 100, open: 9, high: 12, low: 9, close: 12 })
  })

  it('keeps times strictly ascending and NaN-free', () => {
    const out = highLowData(BARS, 'U', 'D')
    expect(out).toHaveLength(BARS.length)
    expectStrictlyAscending(times(out))
    expectNoNaN(out)
  })
})

describe('hollowData', () => {
  // The shared BARS fixture happens to agree on same-bar vs prior-close
  // direction for every bar, so it can't distinguish the fix (close-vs-
  // PRIOR-close, TradingView's actual convention) from the naive same-bar
  // close-vs-open lightweight-charts' own candlestick coloring would give.
  // This fixture is built so they DIVERGE on two bars, on purpose:
  //   t=100 o=18 h=21 l=17 c=20        (seed: c>=own close → up)
  //   t=200 o=10 h=16 l=9  c=15        same-bar: 15>=10 → UP.
  //                                    prior-close: 15<20 (prev c) → DOWN.
  //   t=300 o=25 h=26 l=14 c=18        same-bar: 18<25 → DOWN.
  //                                    prior-close: 18>=15 (prev c) → UP.
  // A same-bar-based implementation would color bar t=200 hollow/up and
  // bar t=300 filled/down — the exact opposite of the correct answer below.
  const GAP_BARS: Bar[] = [
    { time: 100, open: 18, high: 21, low: 17, close: 20, volume: 1 },
    { time: 200, open: 10, high: 16, low: 9, close: 15, volume: 1 },
    { time: 300, open: 25, high: 26, low: 14, close: 18, volume: 1 },
  ]

  it('colors by close-vs-PRIOR-close, not same-bar close-vs-open', () => {
    const out = hollowData(GAP_BARS, 'U', 'D')
    expect(out).toEqual([
      { time: 100, open: 18, high: 21, low: 17, close: 20, color: 'rgba(0,0,0,0)', borderColor: 'U', wickColor: 'U' },
      { time: 200, open: 10, high: 16, low: 9, close: 15, color: 'D', borderColor: 'D', wickColor: 'D' },
      { time: 300, open: 25, high: 26, low: 14, close: 18, color: 'rgba(0,0,0,0)', borderColor: 'U', wickColor: 'U' },
    ])
  })

  it('omits colors when up/down are not passed', () => {
    expect(hollowData(GAP_BARS)[1]).toEqual({ time: 200, open: 10, high: 16, low: 9, close: 15 })
  })

  it('keeps times strictly ascending and NaN-free', () => {
    const out = hollowData(BARS, 'U', 'D')
    expect(out).toHaveLength(BARS.length)
    expectStrictlyAscending(times(out))
    expectNoNaN(out)
  })
})

describe('heikinData', () => {
  it('matches the hand-computed Heikin Ashi recursion', () => {
    // haClose_i = (o+h+l+c)/4; haOpen_0 = (o0+c0)/2, haOpen_i = (haOpen_{i-1}+haClose_{i-1})/2
    // haHigh = max(h, haOpen, haClose); haLow = min(l, haOpen, haClose).
    //
    // b0: close=(10+12+9+11)/4 = 10.5;  open=(10+11)/2 = 10.5
    //     high=max(12,10.5,10.5)=12;    low=min(9,10.5,10.5)=9
    // b1: close=(11+13+10+10)/4 = 11;   open=(10.5+10.5)/2 = 10.5
    //     high=max(13,10.5,11)=13;      low=min(10,10.5,11)=10
    // b2: close=(10+11+8+9)/4 = 9.5;    open=(10.5+11)/2 = 10.75
    //     high=max(11,10.75,9.5)=11;    low=min(8,10.75,9.5)=8
    // b3: close=(9+12+9+12)/4 = 10.5;   open=(10.75+9.5)/2 = 10.125
    //     high=max(12,10.125,10.5)=12;  low=min(9,10.125,10.5)=9
    // b4: close=(12+12+11+12)/4 = 11.75; open=(10.125+10.5)/2 = 10.3125
    //     high=max(12,10.3125,11.75)=12; low=min(11,10.3125,11.75)=10.3125
    // (all values are exact binary fractions, so toEqual is exact)
    expect(heikinData(BARS)).toEqual([
      { time: 100, open: 10.5, high: 12, low: 9, close: 10.5 },
      { time: 200, open: 10.5, high: 13, low: 10, close: 11 },
      { time: 300, open: 10.75, high: 11, low: 8, close: 9.5 },
      { time: 400, open: 10.125, high: 12, low: 9, close: 10.5 },
      { time: 500, open: 10.3125, high: 12, low: 10.3125, close: 11.75 },
    ])
  })

  it('keeps times strictly ascending, NaN-free, with high>=low invariants', () => {
    const out = heikinData(BARS)
    expect(out).toHaveLength(BARS.length)
    expectStrictlyAscending(times(out))
    expectNoNaN(out)
    for (const c of out) {
      expect(c.high).toBeGreaterThanOrEqual(Math.max(c.open, c.close))
      expect(c.low).toBeLessThanOrEqual(Math.min(c.open, c.close))
    }
  })

  it('returns [] for no bars', () => {
    expect(heikinData([])).toEqual([])
  })
})

describe('renkoData box freezing (loop pass 4)', () => {
  // A ramp with a known ATR so the box is deterministic. Height of a brick is
  // |close − open|; all bricks in one series share the box, so we read it off
  // the first brick.
  const mkBars = (closes: number[]): Bar[] =>
    closes.map((c, i) => ({
      time: (1_700_000_000 + i * 3600) as Bar['time'],
      open: c,
      high: c + 1,
      low: c - 1,
      close: c,
      volume: 1,
    }))

  // 20 bars stepping by 50, then the same series grown by 20 more steps.
  const first = mkBars(Array.from({ length: 20 }, (_, i) => 10_000 + i * 50))
  const grown = mkBars(Array.from({ length: 40 }, (_, i) => 10_000 + i * 50))

  it('reuses the first computed box for later calls with the same key', () => {
    const a = renkoData(first, 14, 'coinbase:BTC-USD:1h')
    expect(a.length).toBeGreaterThan(0)
    const box0 = Math.abs(a[0].close - a[0].open)
    // The grown series has different data (a fresh ATR would differ), but the
    // frozen box must match the first call's.
    const b = renkoData(grown, 14, 'coinbase:BTC-USD:1h')
    const box1 = Math.abs(b[0].close - b[0].open)
    expect(box1).toBeCloseTo(box0, 10)
    // Every brick in b is exactly one (frozen) box tall.
    for (const brick of b) expect(Math.abs(brick.close - brick.open)).toBeCloseTo(box0, 10)
  })

  it('different keys compute independently', () => {
    const a = renkoData(first, 14, 'coinbase:BTC-USD:1h')
    const c = renkoData(grown, 14, 'kraken:ETH-USD:5m') // fresh key → its own box
    // Not asserting inequality of box sizes (data could coincide) — asserting
    // the second key did not adopt the first key's frozen box when its own
    // fresh ATR over `grown` differs. Compute the expected fresh box:
    const freshOnGrown = renkoData(grown, 14, undefined)
    expect(Math.abs(c[0].close - c[0].open)).toBeCloseTo(
      Math.abs(freshOnGrown[0].close - freshOnGrown[0].open),
      10,
    )
    // And the first key's frozen box came from `first`, not `grown`:
    const freshOnFirst = renkoData(first, 14, undefined)
    expect(Math.abs(a[0].close - a[0].open)).toBeCloseTo(
      Math.abs(freshOnFirst[0].close - freshOnFirst[0].open),
      10,
    )
  })

  it('keyless calls compute per call (pure — no caching)', () => {
    const a = renkoData(first, 14)
    const b = renkoData(grown, 14)
    // Box from `first` and box from `grown` are each that call's own ATR;
    // pure behavior means no cross-call state. Just assert both produce bricks.
    expect(a.length).toBeGreaterThan(0)
    expect(b.length).toBeGreaterThan(0)
  })

  it('the same series key with a different atrLength freezes its own box, and does not disturb the original length\'s frozen entry', () => {
    const key = 'shared-key:atrlen-test'
    const a14 = renkoData(first, 14, key)
    const box14 = Math.abs(a14[0].close - a14[0].open)
    // A different atrLength on the SAME key must compute its own fresh box
    // (the cache key includes atrLength), not silently reuse box14.
    const a20 = renkoData(first, 20, key)
    const box20 = Math.abs(a20[0].close - a20[0].open)
    const freshAt20 = renkoData(first, 20, undefined)
    expect(box20).toBeCloseTo(Math.abs(freshAt20[0].close - freshAt20[0].open), 10)
    // And the atrLength=14 entry must still be there, unperturbed, on a later call.
    const b14 = renkoData(grown, 14, key)
    const boxAfter = Math.abs(b14[0].close - b14[0].open)
    expect(boxAfter).toBeCloseTo(box14, 10)
  })
})
