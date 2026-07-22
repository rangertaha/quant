import { afterEach, describe, expect, it, vi } from 'vitest'
import { ApiError, QuantClient } from './api'

function client() {
  return new QuantClient({ baseUrl: 'http://test.local', token: 'test-token' })
}

afterEach(() => {
  vi.unstubAllGlobals()
  vi.useRealTimers()
})

describe('QuantClient — empty-body responses', () => {
  it('a 200 with an empty body degrades to an empty list, not a thrown TypeError', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn(async () => new Response('', { status: 200 })),
    )
    await expect(client().symbols('coinbase')).resolves.toEqual([])
    await expect(client().bots()).resolves.toEqual([])
    await expect(client().alerts()).resolves.toEqual([])
  })
})

describe('QuantClient — request timeout', () => {
  it('aborts and throws a clean ApiError when the server never responds', async () => {
    vi.useFakeTimers()
    // A fetch that never resolves on its own, but rejects once the abort
    // signal fires — matching real fetch's abort behavior.
    vi.stubGlobal(
      'fetch',
      vi.fn(
        (_url: string, init?: RequestInit) =>
          new Promise((_resolve, reject) => {
            init?.signal?.addEventListener('abort', () => reject(new DOMException('aborted', 'AbortError')))
          }),
      ),
    )
    const p = client().health()
    const assertion = expect(p).rejects.toMatchObject({ code: 'TIMEOUT' })
    await vi.advanceTimersByTimeAsync(20_000)
    await assertion
    const err = await p.catch((e) => e)
    expect(err).toBeInstanceOf(ApiError)
  })
})
