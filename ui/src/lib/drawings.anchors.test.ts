// Regression tests for anchor-handle picking (loop pass 2): when two anchors
// fall inside the grab tolerance, the NEAREST must win — the old first-match
// scan always returned anchor 0, leaving anchor 1 ungrabbable on drawings
// dragged small enough for their handles to overlap.
import { describe, expect, it } from 'vitest'
import { anchorHandleAt, type Drawing, type Viewport } from './drawings'

// A viewport mapping time→x and price→y one-to-one, so test geometry is plain.
const vp = {
  timeToX: (t: number) => t,
  priceToY: (p: number) => p,
  xToTime: (x: number) => x,
  yToPrice: (y: number) => y,
  width: 1000,
  height: 1000,
} as unknown as Viewport

const tiny: Drawing = {
  id: 'd1',
  kind: 'trend',
  color: '#fff',
  width: 1,
  anchors: [
    { time: 100, price: 100 }, // anchor 0
    { time: 106, price: 100 }, // anchor 1 — 6px away, both within tol=8 of x=104
  ],
} as unknown as Drawing

describe('anchorHandleAt', () => {
  it('picks the nearest anchor when several are within tolerance', () => {
    // x=104 is 4px from anchor 0 and 2px from anchor 1 → nearest is 1.
    expect(anchorHandleAt(tiny, vp, 104, 100)).toBe(1)
    // x=101 is 1px from anchor 0 and 5px from anchor 1 → nearest is 0.
    expect(anchorHandleAt(tiny, vp, 101, 100)).toBe(0)
  })

  it('returns -1 outside tolerance', () => {
    expect(anchorHandleAt(tiny, vp, 130, 100)).toBe(-1)
    expect(anchorHandleAt(tiny, vp, 103, 120)).toBe(-1)
  })
})
