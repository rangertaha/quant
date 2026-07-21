import { describe, it, expect } from 'vitest'

import { rangeToFrom } from './RangeBar'

// A local-midnight date, matching how rangeToFrom reads/formats local parts.
const at = (y: number, m: number, d: number) => new Date(y, m - 1, d)

describe('rangeToFrom', () => {
  it('subtracts whole months with day-clamping (no month-end overflow)', () => {
    // Mar 31 − 1M must be Feb 28, not "Feb 31" → Mar 3.
    expect(rangeToFrom('1M', at(2026, 3, 31))).toBe('2026-02-28')
    expect(rangeToFrom('3M', at(2026, 7, 20))).toBe('2026-04-20')
    expect(rangeToFrom('6M', at(2026, 7, 20))).toBe('2026-01-20')
    // −12M correctly rolls the year back.
    expect(rangeToFrom('1Y', at(2026, 7, 20))).toBe('2025-07-20')
    expect(rangeToFrom('5Y', at(2026, 7, 20))).toBe('2021-07-20')
  })

  it('handles day ranges, YTD, and All', () => {
    expect(rangeToFrom('1D', at(2026, 7, 20))).toBe('2026-07-19')
    expect(rangeToFrom('5D', at(2026, 7, 20))).toBe('2026-07-15')
    expect(rangeToFrom('YTD', at(2026, 7, 20))).toBe('2026-01-01')
    expect(rangeToFrom('All', at(2026, 7, 20))).toBeUndefined()
  })

  it('formats from local parts (zero-padded)', () => {
    expect(rangeToFrom('1D', at(2026, 1, 2))).toBe('2026-01-01')
  })
})
