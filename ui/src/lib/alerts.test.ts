import { describe, it, expect, beforeEach, vi } from 'vitest'
import { renderHook, act } from '@testing-library/react'

import { useAlerts } from './alerts'
import { ApiError, type AlertDef, type QuantClient } from './api'

function deferred<T>() {
  let resolve!: (v: T) => void
  const promise = new Promise<T>((r) => {
    resolve = r
  })
  return { promise, resolve }
}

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

describe('useAlerts server-sync races', () => {
  it('deleting an alert while the mount-time hydration GET is still in flight does not resurrect it', async () => {
    localStorage.setItem(
      'quant.alerts',
      JSON.stringify([
        { id: 'srv-1', symbol: 'BTC-USD', price: 100, condition: 'above', createdAt: Date.now(), triggered: false },
      ]),
    )
    const hydrate = deferred<AlertDef[]>()
    const client = {
      alerts: () => hydrate.promise,
      createAlert: () => Promise.reject(new Error('offline')),
      deleteAlert: () => Promise.resolve(),
    } as unknown as QuantClient

    const { result } = renderHook(() => useAlerts(client))
    // Loaded synchronously from localStorage, visible before hydration resolves.
    expect(result.current.alerts.map((a) => a.id)).toEqual(['srv-1'])

    act(() => result.current.remove('srv-1'))
    expect(result.current.alerts).toEqual([])

    // The in-flight GET resolves with a stale snapshot fetched before the
    // delete — it still lists the alert the user just removed.
    await act(async () => {
      hydrate.resolve([
        {
          id: 'srv-1',
          symbol: 'BTC-USD',
          op: 'above',
          price: 100,
          active: true,
          created_at: new Date().toISOString(),
        },
      ])
    })

    expect(result.current.alerts).toEqual([])
  })

  it('removing an alert before its createAlert round-trip resolves deletes the server record instead of resurrecting it', async () => {
    const create = deferred<{ id: string; created_at: string }>()
    const deleteAlert = vi.fn(() => Promise.resolve())
    const client = {
      alerts: () => Promise.resolve([]),
      createAlert: () => create.promise,
      deleteAlert,
    } as unknown as QuantClient

    const { result } = renderHook(() => useAlerts(client))
    await act(async () => {}) // flush mount hydration

    act(() => result.current.add('BTC-USD', 100, 'above'))
    const tempId = result.current.alerts[0].id
    act(() => result.current.remove(tempId))
    expect(result.current.alerts).toEqual([])

    // The create round-trips AFTER the user already removed the temp row.
    await act(async () => {
      create.resolve({ id: 'srv-99', created_at: new Date().toISOString() })
    })

    // No ghost re-added locally, and the now-orphaned server record is cleaned up.
    expect(result.current.alerts).toEqual([])
    expect(deleteAlert).toHaveBeenCalledWith('srv-99')
  })
})

describe('useAlerts authError', () => {
  it('is set when the mount-time hydration GET rejects with NO_TOKEN, and alerts still work locally', async () => {
    const client = {
      alerts: () => Promise.reject(new ApiError(0, 'NO_TOKEN', 'No API token configured')),
      createAlert: () => Promise.reject(new Error('offline')),
      deleteAlert: () => Promise.resolve(),
    } as unknown as QuantClient

    const { result } = renderHook(() => useAlerts(client))
    await act(async () => {}) // flush the rejected hydration
    expect(result.current.authError).toBe(true)

    // Still fully usable — just local-only, per the file's own contract.
    act(() => result.current.add('BTC-USD', 100, 'above'))
    expect(result.current.alerts).toHaveLength(1)
  })

  it('is set when createAlert rejects with a 401, not just NO_TOKEN', async () => {
    const client = {
      alerts: () => Promise.resolve([]),
      createAlert: () => Promise.reject(new ApiError(401, 'AUTH.INVALID_TOKEN', 'token rejected')),
      deleteAlert: () => Promise.resolve(),
    } as unknown as QuantClient

    const { result } = renderHook(() => useAlerts(client))
    await act(async () => {})
    expect(result.current.authError).toBe(false) // hydration succeeded, no auth issue yet

    await act(async () => {
      result.current.add('BTC-USD', 100, 'above')
    })
    expect(result.current.authError).toBe(true)
  })

  it('stays false for a plain network failure (not an auth problem)', async () => {
    const client = {
      alerts: () => Promise.reject(new Error('network down')),
      createAlert: () => Promise.reject(new Error('offline')),
      deleteAlert: () => Promise.resolve(),
    } as unknown as QuantClient
    const { result } = renderHook(() => useAlerts(client))
    await act(async () => {})
    expect(result.current.authError).toBe(false)
  })
})
