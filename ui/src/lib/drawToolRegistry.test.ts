import { describe, it, expect } from 'vitest'

import { TOOL_CONTROLS, DRAW_TOOLS } from './drawToolRegistry'
import { DEFAULT_TOGGLES } from './chartConfig'

describe('tool control ids', () => {
  // The Lock/Hide bug: a toggle control id ('lock'/'hide') that did NOT match a
  // DrawToggles state key ('locked'/'hidden') wrote a phantom property via
  // `setToggles({ [id]: ... })` and left the control dead while still appearing
  // toggled. This invariant catches that entire class of mismatch.
  it('every toggle id is a real DrawToggles key (only `remove` is an action)', () => {
    const toggleKeys = new Set(Object.keys(DEFAULT_TOGGLES))
    for (const c of TOOL_CONTROLS) {
      if (c.id === 'remove') continue
      expect(toggleKeys.has(c.id), `control '${c.id}' must be a DrawToggles key`).toBe(true)
    }
  })

  it('exposes the four expected toggles plus the remove action', () => {
    const ids = TOOL_CONTROLS.map((c) => c.id).sort()
    expect(ids).toEqual(['hidden', 'keepDrawing', 'locked', 'magnet', 'remove'])
  })
})

describe('draw tools', () => {
  it('has unique tool ids', () => {
    const ids = DRAW_TOOLS.map((t) => t.id)
    expect(new Set(ids).size).toBe(ids.length)
  })
})
