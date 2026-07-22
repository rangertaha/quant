import { describe, expect, it, vi } from 'vitest'
import { act, renderHook } from '@testing-library/react'
import { useQuotes } from './useQuotes'
import type { QuantClient } from './api'

function deferred<T>() {
  let resolve!: (v: T) => void
  const promise = new Promise<T>((r) => {
    resolve = r
  })
  return { promise, resolve }
}

// Regression: the interval never awaits `load`, so a slow tick can still be
// in flight when the next one fires. Without a per-tick `seq` guard, whichever
// response resolves LAST wins — even if it was issued FIRST — silently
// freezing the watchlist on stale data. usePolling.ts already guarded against
// this; useQuotes.ts did not until this fix.
describe('useQuotes overlapping-tick ordering', () => {
  it('a late-resolving earlier tick does not clobber a faster later tick', async () => {
    vi.useFakeTimers()
    try {
      const calls: ReturnType<typeof deferred<{ bars: { close: number; time: number }[] }>>[] = []
      const client = {
        bars: () => {
          const d = deferred<{ bars: { close: number; time: number }[] }>()
          calls.push(d)
          return d.promise
        },
      } as unknown as QuantClient

      const { result } = renderHook(() => useQuotes(client, ['BTC-USD'], 'coinbase', 1000))
      expect(calls.length).toBe(1) // the mount-time load

      // Advance past the interval to fire tick 2 — tick 1 is still unresolved.
      await act(async () => {
        vi.advanceTimersByTime(1000)
      })
      expect(calls.length).toBe(2)

      // Tick 2 (the more recent, correct data) resolves FIRST...
      await act(async () => {
        calls[1].resolve({ bars: [{ close: 200, time: 2 }] })
      })
      // ...then tick 1 resolves LATE, with stale data. It must not win.
      await act(async () => {
        calls[0].resolve({ bars: [{ close: 100, time: 1 }] })
      })

      expect(result.current['BTC-USD'].last).toBe(200)
    } finally {
      vi.useRealTimers()
    }
  })
})
