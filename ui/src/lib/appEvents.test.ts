// appEvents bus tests — node env, with a fake BroadcastChannel installed so the
// cross-window transport is exercised without a browser.
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { emit, on, _reset, type AppEvents } from './appEvents'

// A minimal in-process BroadcastChannel: every instance on the same name
// shares one registry, and postMessage delivers to the OTHER instances (the
// real API never echoes to the sender).
class FakeChannel {
  static registry = new Map<string, Set<FakeChannel>>()
  onmessage: ((e: { data: unknown }) => void) | null = null
  name: string
  constructor(name: string) {
    this.name = name
    let s = FakeChannel.registry.get(name)
    if (!s) {
      s = new Set()
      FakeChannel.registry.set(name, s)
    }
    s.add(this)
  }
  postMessage(data: unknown): void {
    for (const c of FakeChannel.registry.get(this.name) ?? []) {
      if (c !== this) c.onmessage?.({ data })
    }
  }
  close(): void {
    FakeChannel.registry.get(this.name)?.delete(this)
  }
}

beforeEach(() => {
  FakeChannel.registry.clear()
  ;(globalThis as unknown as { BroadcastChannel: typeof FakeChannel }).BroadcastChannel = FakeChannel
})

afterEach(() => {
  _reset()
  delete (globalThis as unknown as { BroadcastChannel?: unknown }).BroadcastChannel
})

describe('appEvents local delivery', () => {
  it('delivers a typed payload to a subscriber', () => {
    const seen: AppEvents['symbol-changed'][] = []
    on('symbol-changed', (p) => seen.push(p))
    emit('symbol-changed', { symbol: 'BTC-USD' })
    expect(seen).toEqual([{ symbol: 'BTC-USD' }])
  })

  it('fires every subscriber of a type', () => {
    const a = vi.fn()
    const b = vi.fn()
    on('interval-changed', a)
    on('interval-changed', b)
    emit('interval-changed', { timeframe: '1h' })
    expect(a).toHaveBeenCalledWith({ timeframe: '1h' })
    expect(b).toHaveBeenCalledWith({ timeframe: '1h' })
  })

  it('unsubscribe stops delivery', () => {
    const cb = vi.fn()
    const off = on('theme-changed', cb)
    emit('theme-changed', { themeId: 'dark' })
    off()
    emit('theme-changed', { themeId: 'light' })
    expect(cb).toHaveBeenCalledTimes(1)
  })

  it('a handler unsubscribing mid-dispatch does not disturb the current emit', () => {
    const order: string[] = []
    const off2 = on('symbol-changed', () => order.push('two'))
    on('symbol-changed', () => {
      order.push('one')
      off2() // remove a sibling during dispatch
    })
    // Registration order: two, one. The copy-before-iterate means both still fire.
    emit('symbol-changed', { symbol: 'X' })
    expect(order.sort()).toEqual(['one', 'two'])
  })

  it('a throwing subscriber does not block delivery to siblings or escape emit()', () => {
    const consoleErr = vi.spyOn(console, 'error').mockImplementation(() => {})
    const after = vi.fn()
    on('symbol-changed', () => {
      throw new Error('boom')
    })
    on('symbol-changed', after)
    expect(() => emit('symbol-changed', { symbol: 'X' })).not.toThrow()
    expect(after).toHaveBeenCalledWith({ symbol: 'X' })
    consoleErr.mockRestore()
  })
})

describe('appEvents BroadcastChannel transport', () => {
  it('broadcast-flagged types cross to another window; local delivery still happens', () => {
    // A second channel instance stands in for another window's bus.
    const other = new FakeChannel('quant.appEvents')
    const received: unknown[] = []
    other.onmessage = (e) => received.push(e.data)

    const local = vi.fn()
    on('symbol-changed', local)
    emit('symbol-changed', { symbol: 'ETH-USD' })

    expect(local).toHaveBeenCalledWith({ symbol: 'ETH-USD' }) // local still fires
    expect(received).toEqual([{ type: 'symbol-changed', payload: { symbol: 'ETH-USD' } }])
  })

  it('non-broadcast types do NOT cross windows', () => {
    const other = new FakeChannel('quant.appEvents')
    const received: unknown[] = []
    other.onmessage = (e) => received.push(e.data)

    emit('drawing-added', { symbol: 'BTC-USD', kind: 'trend' })
    emit('alert-fired', { symbol: 'BTC-USD', price: 42000 })
    expect(received).toEqual([])
  })

  it('an incoming channel message dispatches locally exactly once and is not re-broadcast', () => {
    // Local bus opens its channel by emitting a broadcast type first.
    emit('theme-changed', { themeId: 'x' })

    const local = vi.fn()
    on('symbol-changed', local)

    // A sibling window posts an event; only its peers receive it.
    const sibling = new FakeChannel('quant.appEvents')
    const echo: unknown[] = []
    sibling.onmessage = (e) => echo.push(e.data)
    sibling.postMessage({ type: 'symbol-changed', payload: { symbol: 'SOL-USD' } })

    expect(local).toHaveBeenCalledTimes(1)
    expect(local).toHaveBeenCalledWith({ symbol: 'SOL-USD' })
    // The local bus must NOT re-post the incoming message back onto the channel.
    expect(echo).toEqual([])
  })

  it('ignores malformed incoming messages', () => {
    emit('theme-changed', { themeId: 'x' }) // open the channel
    const local = vi.fn()
    on('symbol-changed', local)

    const sibling = new FakeChannel('quant.appEvents')
    sibling.postMessage(null)
    sibling.postMessage({ nope: true })
    sibling.postMessage({ type: 'not-an-event', payload: {} })
    sibling.postMessage('a string')
    expect(local).not.toHaveBeenCalled()
  })
})
