import { describe, it, expect } from 'vitest'

import { hitTest, anchorHandleAt, type Viewport, type Drawing } from './drawings'

// A linear viewport: time maps 1:1 to x, price maps to y inverted (chart-style).
const vp: Viewport = {
  timeToX: (t) => t,
  priceToY: (p) => 1000 - p,
  xToTime: (x) => x,
  yToPrice: (y) => 1000 - y,
  width: 800,
  height: 600,
}

// A horizontal trend line from (t=100, price=500) to (t=300, price=500):
// on screen that is the segment (100, 500)–(300, 500).
const trend: Drawing = {
  id: 'd1',
  kind: 'trend',
  anchors: [
    { time: 100, price: 500 },
    { time: 300, price: 500 },
  ],
  color: '#fff',
  width: 1,
}

describe('hitTest', () => {
  it('hits a point on the trend segment (within 6px tolerance)', () => {
    expect(hitTest([trend], vp, 200, 500)).toBe('d1')
    expect(hitTest([trend], vp, 200, 503)).toBe('d1') // 3px off — still within tol
  })

  it('misses a point off the segment', () => {
    expect(hitTest([trend], vp, 200, 520)).toBeNull() // 20px off
    expect(hitTest([trend], vp, 500, 500)).toBeNull() // past the segment end
  })

  it('returns the TOPMOST drawing when two overlap', () => {
    const other: Drawing = { ...trend, id: 'd2' }
    // d2 is later in the array → rendered on top → hit first.
    expect(hitTest([trend, other], vp, 200, 500)).toBe('d2')
  })

  it('does not hit when the viewport cannot map an anchor (null coord)', () => {
    const noMap: Viewport = { ...vp, priceToY: () => null }
    expect(hitTest([trend], noMap, 200, 500)).toBeNull()
  })
})

describe('anchorHandleAt', () => {
  it('finds the anchor under the cursor within tolerance', () => {
    expect(anchorHandleAt(trend, vp, 102, 503)).toBe(0) // near anchor 0 (100,500)
    expect(anchorHandleAt(trend, vp, 300, 500)).toBe(1) // exactly anchor 1
  })

  it('returns -1 when no anchor is under the cursor', () => {
    expect(anchorHandleAt(trend, vp, 200, 500)).toBe(-1) // mid-segment, not an anchor
  })
})
