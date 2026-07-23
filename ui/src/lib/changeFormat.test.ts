import { describe, expect, it } from 'vitest'
import { changePctSuffix } from './changeFormat'

describe('changePctSuffix', () => {
  it('formats a positive percent with a leading + and space', () => {
    expect(changePctSuffix(1.234)).toBe(' (+1.23%)')
  })

  it('formats a negative percent with its own sign', () => {
    expect(changePctSuffix(-0.5)).toBe(' (-0.50%)')
  })

  it('treats exactly zero as non-negative (+0.00%)', () => {
    expect(changePctSuffix(0)).toBe(' (+0.00%)')
  })

  // The reason this helper exists: when the prior close is exactly 0 the callers
  // guard the division (`prev?.close ? …`) and hand us `undefined`, because
  // percent change from a base of 0 is mathematically undefined. Prediction-market
  // bars can close at 0, so this path is reachable — it must render nothing rather
  // than a malformed "(+%)" around a blank number.
  it('returns an empty suffix for an undefined percent', () => {
    expect(changePctSuffix(undefined)).toBe('')
  })

  it('returns an empty suffix for a non-finite percent', () => {
    expect(changePctSuffix(Infinity)).toBe('')
    expect(changePctSuffix(-Infinity)).toBe('')
    expect(changePctSuffix(NaN)).toBe('')
  })
})
