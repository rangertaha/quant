import { describe, expect, it } from 'vitest'
import { INDICATORS, computeIndicator, indicatorById } from './indicatorRegistry'
import type { Bar } from '../types'

// A ramp with a little wobble so oscillators produce non-trivial values.
function bars(n: number): Bar[] {
  return Array.from({ length: n }, (_, i) => {
    const c = 100 + i + (i % 3) - 1
    return { time: (i + 1) * 10, open: c, high: c + 1, low: c - 1, close: c, volume: 1 + (i % 5) }
  })
}

describe('computeIndicator param sanitizing', () => {
  const data = bars(60)

  // Regression: indicator math indexes bars by an integer offset derived from a
  // period (bars[period - 1], bars[i - period]). A fractional period — reachable
  // from a persisted layout even though the menu clamps live input — indexed at a
  // fractional offset, so bars[19.5] was undefined and undefined.close threw,
  // blanking the whole terminal via the root ErrorBoundary and recurring on
  // reload. computeIndicator floors every non-float param, so it cannot happen.
  const crashers = ['sma', 'rsi', 'ema', 'cmo']
  for (const id of crashers) {
    it(`${id}: a fractional period is floored instead of throwing`, () => {
      const def = indicatorById(id)!
      const key = def.params[0].key
      expect(() => computeIndicator(def, data, { [key]: 20.5 })).not.toThrow()
      // Same result as the floored integer period.
      expect(computeIndicator(def, data, { [key]: 20.5 })).toEqual(
        computeIndicator(def, data, { [key]: 20 }),
      )
    })
  }

  it('every registered indicator survives a fractional value in every param', () => {
    // Belt-and-suspenders across the whole registry: no study may throw on a
    // fractional param, and none may emit a non-finite plotted value.
    for (const def of INDICATORS) {
      const params: Record<string, number> = {}
      for (const p of def.params) params[p.key] = p.default + 0.5
      let series
      expect(() => (series = computeIndicator(def, data, params)), def.id).not.toThrow()
      for (const s of series ?? []) {
        for (const pt of s.points) {
          expect(Number.isFinite(pt.value), `${def.id}.${s.key}`).toBe(true)
        }
      }
    }
  })

  it('a float param (Bollinger StdDev multiplier) is NOT floored', () => {
    const def = indicatorById('bbands')!
    const tight = computeIndicator(def, data, { period: 20, mult: 2 })
    const wide = computeIndicator(def, data, { period: 20, mult: 2.5 })
    // The upper band with mult 2.5 sits strictly above the mult-2 band, proving
    // the multiplier reached the math intact rather than being floored to 2.
    const upperTight = tight.find((s) => s.key === 'upper')!.points
    const upperWide = wide.find((s) => s.key === 'upper')!.points
    const last = upperTight.length - 1
    expect(upperWide[last].value).toBeGreaterThan(upperTight[last].value)
  })

  it('every param with a fractional default is marked float (never floored)', () => {
    // A param whose own DEFAULT is fractional (PSAR step 0.02 / max 0.2, envelopes
    // percent 2.5, ...) must be marked `float`, or computeIndicator would floor
    // even its default to a wrong value (0.02 -> 0 breaks PSAR for everyone).
    // This catches a newly-added fractional param that forgets the flag.
    for (const def of INDICATORS) {
      for (const p of def.params) {
        if (!Number.isInteger(p.default)) {
          expect(p.float, `${def.id}.${p.key} default ${p.default} must be float`).toBe(true)
        }
      }
    }
  })

  it('a fractional value in a float param reaches the math intact (PSAR)', () => {
    // Direct proof the float params are not floored: PSAR with a floored step of 0
    // would never move the SAR, so its output would differ from step 0.02.
    const def = indicatorById('psar')!
    const real = computeIndicator(def, data, { step: 0.02, max: 0.2 })
    const flooredWouldBe = def.compute(data, { step: 0, max: 0 })
    expect(real[0].points).not.toEqual(flooredWouldBe[0].points)
  })

  it('a non-finite param falls back to the spec default', () => {
    const def = indicatorById('sma')!
    expect(computeIndicator(def, data, { period: NaN })).toEqual(
      computeIndicator(def, data, { period: def.params[0].default }),
    )
  })
})
