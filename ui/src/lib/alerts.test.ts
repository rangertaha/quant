import { describe, it, expect, beforeEach } from 'vitest'
import { renderHook, act } from '@testing-library/react'

import { useAlerts } from './alerts'
import type { QuantClient } from './api'

// A client that stays "offline": mount-hydrate returns no server alerts, and
// createAlert/deleteAlert reject/resolve so an added alert lives locally. This
// isolates the client-side crossing logic (the server owns definitions only).
const offlineClient = {
  alerts: () => Promise.resolve([]),
  createAlert: () => Promise.reject(new Error('offline')),
  deleteAlert: () => Promise.resolve(),
} as unknown as QuantClient

beforeEach(() => {
  localStorage.clear()
})

async function mounted() {
  const hook = renderHook(() => useAlerts(offlineClient))
  // Flush the mount hydrate effect (api.alerts().then(...)).
  await act(async () => {})
  return hook
}

describe('useAlerts crossing detection', () => {
  it('fires only on a CROSSING, not merely sitting past the level', async () => {
    const { result } = await mounted()
    act(() => result.current.add('BTC-USD', 100, 'above'))

    // First tick establishes a baseline below the level — no crossing yet.
    act(() => result.current.evaluate({ 'BTC-USD': 95 }))
    expect(result.current.alerts[0].triggered).toBe(false)

    // Crossing upward through 100 fires it.
    act(() => result.current.evaluate({ 'BTC-USD': 105 }))
    expect(result.current.alerts[0].triggered).toBe(true)
  })

  it('does not fire when the price starts already past the level', async () => {
    const { result } = await mounted()
    act(() => result.current.add('BTC-USD', 100, 'above'))
    // Baseline is already above 100; a further rise is not a crossing.
    act(() => result.current.evaluate({ 'BTC-USD': 110 }))
    act(() => result.current.evaluate({ 'BTC-USD': 120 }))
    expect(result.current.alerts[0].triggered).toBe(false)
  })

  it('handles a below-crossing symmetrically and fires notify once', async () => {
    // notify() only constructs a Notification when permitted; jsdom has none, so
    // it safely no-ops — but assert the alert marks exactly once regardless.
    const { result } = await mounted()
    act(() => result.current.add('ETH-USD', 50, 'below'))
    act(() => result.current.evaluate({ 'ETH-USD': 60 })) // baseline above
    act(() => result.current.evaluate({ 'ETH-USD': 40 })) // cross down
    expect(result.current.alerts[0].triggered).toBe(true)

    // A subsequent tick does not un-trigger or double-mark.
    act(() => result.current.evaluate({ 'ETH-USD': 30 }))
    expect(result.current.alerts.filter((a) => a.triggered)).toHaveLength(1)
  })

  it('never fires an alert for a different symbol', async () => {
    const { result } = await mounted()
    act(() => result.current.add('BTC-USD', 100, 'above'))
    act(() => result.current.evaluate({ 'ETH-USD': 95 }))
    act(() => result.current.evaluate({ 'ETH-USD': 105 }))
    expect(result.current.alerts[0].triggered).toBe(false)
  })
})
