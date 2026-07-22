import { describe, expect, it } from 'vitest'
import { ALL_BOTS_SENTINEL, decodeTarget, encodeTarget } from './orderTarget'

// Regression for a bot literally named "__all__" colliding with the "all
// bots" sentinel — the sentinel used to be the bare bot name, so selecting a
// bot named "__all__" decoded to "all bots" and silently broadened a
// kill/flatten to the whole fleet. Every real bot's option value now carries
// a "bot:" prefix the sentinel can never match.
describe('OrderPanel target encode/decode', () => {
  it('null (all bots) round-trips through the sentinel', () => {
    expect(decodeTarget(encodeTarget(null))).toBeNull()
    expect(encodeTarget(null)).toBe(ALL_BOTS_SENTINEL)
  })

  it('an ordinary bot name round-trips to itself', () => {
    expect(decodeTarget(encodeTarget('alpha-btc'))).toBe('alpha-btc')
  })

  it('a bot literally named "__all__" round-trips to itself, NOT to null', () => {
    const encoded = encodeTarget(ALL_BOTS_SENTINEL)
    expect(encoded).not.toBe(ALL_BOTS_SENTINEL) // must be prefix-disambiguated
    expect(decodeTarget(encoded)).toBe(ALL_BOTS_SENTINEL)
  })

  it('the raw sentinel string always decodes to "all bots"', () => {
    expect(decodeTarget(ALL_BOTS_SENTINEL)).toBeNull()
  })
})
