import { describe, it, expect } from 'vitest'

import {
  bollinger,
  stochastic,
  cci,
  williamsR,
  donchian,
  stdev,
  momentum,
  roc,
  atr,
  adx,
  ultimate,
} from './indicators'
import type { Bar } from '../types'

const bars: Bar[] = Array.from({ length: 30 }, (_, i) => ({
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
    for (const p of bad) expect(() => bollinger(bars, p, 2)).not.toThrow()
  })
  it('stochastic (both periods)', () => {
    for (const p of bad) expect(() => stochastic(bars, p, p)).not.toThrow()
  })
  it('cci / williamsR / stdev / donchian', () => {
    for (const p of bad) {
      expect(() => cci(bars, p)).not.toThrow()
      expect(() => williamsR(bars, p)).not.toThrow()
      expect(() => stdev(bars, p)).not.toThrow()
      expect(() => donchian(bars, p)).not.toThrow()
    }
  })
  it('momentum / roc (a NEGATIVE period indexes bars[i-period] out of range)', () => {
    for (const p of bad) {
      expect(() => momentum(bars, p)).not.toThrow()
      expect(() => roc(bars, p)).not.toThrow()
    }
  })
  it('atr / adx (a NEGATIVE period dereferences bars[-1].time)', () => {
    for (const p of bad) {
      expect(() => atr(bars, p)).not.toThrow()
      expect(() => adx(bars, p)).not.toThrow()
    }
  })
  it('ultimate (a negative maxP starts the emit loop at a negative index)', () => {
    for (const p of bad) expect(() => ultimate(bars, p, p, p)).not.toThrow()
  })

  it('still produces correct-length output for a valid period', () => {
    // period 5 over 30 bars -> 26 points (warmup of period-1).
    const [mid] = bollinger(bars, 5, 2).filter((s) => s.key === 'middle')
    expect(mid.points).toHaveLength(26)
  })
})
