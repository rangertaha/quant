// LayoutDoc store tests — pure logic against an in-memory localStorage shim.
// vitest runs these in a plain node environment (no jsdom), so the shim below
// *is* the storage; each test starts from an empty store.

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import {
  bootLayoutDoc,
  deleteLayoutDoc,
  getLayoutDoc,
  listLayoutDocs,
  saveLayoutDoc,
  makePane,
  type LayoutDoc,
} from './layouts'

const DOCS_KEY = 'quant.layouts'
const LAST_KEY = 'quant.layouts.last'
const LEGACY_KEY = 'quant.layout'

/** Tiny in-memory Storage shim — node has no localStorage. */
class MemStorage {
  private m = new Map<string, string>()
  getItem(k: string): string | null {
    return this.m.has(k) ? this.m.get(k)! : null
  }
  setItem(k: string, v: string): void {
    this.m.set(k, String(v))
  }
  removeItem(k: string): void {
    this.m.delete(k)
  }
  clear(): void {
    this.m.clear()
  }
  key(i: number): string | null {
    return [...this.m.keys()][i] ?? null
  }
  get length(): number {
    return this.m.size
  }
}

/** A minimal valid doc body (saveLayoutDoc stamps `v` and `updatedAt`). */
function docBody(id: string, name = id): Omit<LayoutDoc, 'updatedAt' | 'v'> {
  return {
    id,
    name,
    grid: '1',
    activeIndex: 0,
    panes: [makePane('BTC-USD', 'coinbase')],
  }
}

beforeEach(() => {
  globalThis.localStorage = new MemStorage() as unknown as Storage
  // Deterministic clocks: saveLayoutDoc/bootLayoutDoc stamp new Date().
  vi.useFakeTimers()
  vi.setSystemTime(new Date('2026-01-01T00:00:00.000Z'))
})

afterEach(() => {
  vi.useRealTimers()
})

describe('saveLayoutDoc / getLayoutDoc / listLayoutDocs / deleteLayoutDoc', () => {
  it('round-trips save → get → list → delete', () => {
    const saved = saveLayoutDoc(docBody('a', 'Alpha'))
    expect(saved.v).toBe(1)
    expect(saved.updatedAt).toBe('2026-01-01T00:00:00.000Z')

    expect(getLayoutDoc('a')).toEqual(saved)
    expect(listLayoutDocs()).toEqual([saved])

    deleteLayoutDoc('a')
    expect(getLayoutDoc('a')).toBeUndefined()
    expect(listLayoutDocs()).toEqual([])
  })

  it('stamps updatedAt on every save and marks the doc last-used', () => {
    saveLayoutDoc(docBody('a'))
    expect(localStorage.getItem(LAST_KEY)).toBe('a')

    vi.setSystemTime(new Date('2026-01-01T00:00:05.000Z'))
    const again = saveLayoutDoc(docBody('a', 'Renamed'))
    expect(again.updatedAt).toBe('2026-01-01T00:00:05.000Z')
    // Overwrite, not duplicate.
    expect(listLayoutDocs()).toHaveLength(1)
    expect(getLayoutDoc('a')?.name).toBe('Renamed')
  })

  it('lists most recently updated first', () => {
    saveLayoutDoc(docBody('old'))
    vi.setSystemTime(new Date('2026-01-01T00:01:00.000Z'))
    saveLayoutDoc(docBody('mid'))
    vi.setSystemTime(new Date('2026-01-01T00:02:00.000Z'))
    saveLayoutDoc(docBody('new'))
    expect(listLayoutDocs().map((d) => d.id)).toEqual(['new', 'mid', 'old'])
  })

  it('delete clears the last-used pointer only when it pointed at the deleted doc', () => {
    saveLayoutDoc(docBody('a'))
    saveLayoutDoc(docBody('b')) // last-used = b
    deleteLayoutDoc('a')
    expect(localStorage.getItem(LAST_KEY)).toBe('b')
    deleteLayoutDoc('b')
    expect(localStorage.getItem(LAST_KEY)).toBeNull()
  })

  it('filters malformed entries out of the docs record instead of crashing', () => {
    const good = saveLayoutDoc(docBody('good'))
    const raw = JSON.parse(localStorage.getItem(DOCS_KEY)!)
    raw.bad = { id: 'bad', name: 'no panes', panes: [] } // empty panes → invalid
    raw.worse = 42
    localStorage.setItem(DOCS_KEY, JSON.stringify(raw))
    expect(listLayoutDocs()).toEqual([good])
    expect(getLayoutDoc('bad')).toBeUndefined()
  })

  // Regression: a doc whose panes lack the fields every consumer dereferences
  // (symbol/timeframe/venue/chartType/indicators) used to pass the guard —
  // boot then seeded `symbol: undefined` and the app silently fetched
  // /bars?symbol=undefined. Such docs are now filtered like any malformed one.
  it('rejects a doc whose panes are missing required fields', () => {
    const good = saveLayoutDoc(docBody('good'))
    const raw = JSON.parse(localStorage.getItem(DOCS_KEY)!)
    raw.broken = {
      ...docBody('broken'),
      v: 1,
      updatedAt: '2026-01-01T00:00:00.000Z',
      panes: [{}], // empty pane object — no symbol/timeframe/venue/type
    }
    raw.halfPane = {
      ...docBody('half'),
      v: 1,
      updatedAt: '2026-01-01T00:00:00.000Z',
      panes: [{ symbol: 'BTC-USD' }], // symbol alone is not a usable pane
    }
    localStorage.setItem(DOCS_KEY, JSON.stringify(raw))
    expect(listLayoutDocs()).toEqual([good])
    expect(getLayoutDoc('broken')).toBeUndefined()
    expect(getLayoutDoc('halfPane')).toBeUndefined()
  })

  // Regression: a doc missing updatedAt used to pass the guard and then crash
  // the recency sort (`b.updatedAt.localeCompare`) — a hand-edited or
  // partially-written entry would take down boot.
  it('rejects a doc without updatedAt instead of crashing the recency sort', () => {
    const good = saveLayoutDoc(docBody('good'))
    const raw = JSON.parse(localStorage.getItem(DOCS_KEY)!)
    raw.stale = { ...docBody('stale'), v: 1 } // valid shape, but no updatedAt
    localStorage.setItem(DOCS_KEY, JSON.stringify(raw))
    expect(() => listLayoutDocs()).not.toThrow()
    expect(listLayoutDocs()).toEqual([good])
    expect(getLayoutDoc('stale')).toBeUndefined()
  })
})

describe('bootLayoutDoc precedence', () => {
  // Regression (pass-2 adversarial): the legacy quant.layout migration built
  // its doc straight from raw panes, bypassing the isPane guard — a
  // hand-edited legacy {"panes":[{}]} booted symbol=undefined. Panes are now
  // filtered; a legacy value with no valid panes falls to the fresh default.
  it('filters invalid panes out of the legacy migration', () => {
    localStorage.setItem('quant.layout', JSON.stringify({ layout: '1', panes: [{}] }))
    const doc = bootLayoutDoc('ETH-USD', 'kraken')
    expect(doc.name).toBe('Default')
    expect(doc.panes[0].symbol).toBe('ETH-USD') // fresh default, not undefined
  })

  it('keeps the valid panes of a partially-broken legacy value', () => {
    const good = { symbol: 'BTC-USD', timeframe: '1h', venue: 'coinbase', chartType: 'candles', indicators: { items: [], showVolume: true }, range: 'All', id: 'p1' }
    localStorage.setItem('quant.layout', JSON.stringify({ layout: '2h', activeIndex: 1, panes: [good, {}] }))
    const doc = bootLayoutDoc('ETH-USD', 'kraken')
    expect(doc.panes).toHaveLength(1)
    expect(doc.panes[0].symbol).toBe('BTC-USD')
    expect(doc.activeIndex).toBe(0) // clamped: index 1 no longer exists
  })

  it('prefers the last-used doc', () => {
    const a = saveLayoutDoc(docBody('a'))
    vi.setSystemTime(new Date('2026-01-01T00:01:00.000Z'))
    saveLayoutDoc(docBody('b'))
    localStorage.setItem(LAST_KEY, 'a') // point back at the older doc
    expect(bootLayoutDoc('ETH-USD', 'kraken')).toEqual(a)
  })

  it('falls back to the most recently updated doc when the last pointer dangles', () => {
    saveLayoutDoc(docBody('a'))
    vi.setSystemTime(new Date('2026-01-01T00:01:00.000Z'))
    const b = saveLayoutDoc(docBody('b'))
    localStorage.setItem(LAST_KEY, 'gone')
    expect(bootLayoutDoc('ETH-USD', 'kraken')).toEqual(b)
  })

  it('migrates the legacy quant.layout key when no docs exist, without writing storage', () => {
    const panes = [makePane('BTC-USD', 'coinbase'), makePane('ETH-USD', 'coinbase')]
    localStorage.setItem(LEGACY_KEY, JSON.stringify({ layout: '2h', activeIndex: 1, panes }))
    const doc = bootLayoutDoc('SOL-USD', 'binance')
    expect(doc.name).toBe('Default')
    expect(doc.v).toBe(1)
    expect(doc.grid).toBe('2h')
    expect(doc.activeIndex).toBe(1)
    expect(doc.panes).toEqual(panes)
    // Boot never writes: the migrated doc persists only on the first real save.
    expect(localStorage.getItem(DOCS_KEY)).toBeNull()
    expect(localStorage.getItem(LAST_KEY)).toBeNull()
  })

  it('defaults the legacy grid to "1" when the legacy value has none', () => {
    localStorage.setItem(
      LEGACY_KEY,
      JSON.stringify({ activeIndex: 0, panes: [makePane('BTC-USD', 'coinbase')] }),
    )
    expect(bootLayoutDoc('SOL-USD', 'binance').grid).toBe('1')
  })

  it('clamps an out-of-range legacy activeIndex to 0', () => {
    const panes = [makePane('BTC-USD', 'coinbase'), makePane('ETH-USD', 'coinbase')]
    for (const bad of [5, 2, -1]) {
      localStorage.setItem(LEGACY_KEY, JSON.stringify({ layout: '1', activeIndex: bad, panes }))
      expect(bootLayoutDoc('SOL-USD', 'binance').activeIndex).toBe(0)
    }
    // Boundary: the last valid index survives.
    localStorage.setItem(LEGACY_KEY, JSON.stringify({ layout: '1', activeIndex: 1, panes }))
    expect(bootLayoutDoc('SOL-USD', 'binance').activeIndex).toBe(1)
  })

  it('builds a fresh default from the fallbacks when storage is empty', () => {
    const doc = bootLayoutDoc('SOL-USD', 'binance')
    expect(doc.name).toBe('Default')
    expect(doc.grid).toBe('1')
    expect(doc.activeIndex).toBe(0)
    expect(doc.panes).toHaveLength(1)
    expect(doc.panes[0].symbol).toBe('SOL-USD')
    expect(doc.panes[0].venue).toBe('binance')
  })

  it('survives corrupted JSON in every key (returns defaults, never throws)', () => {
    localStorage.setItem(DOCS_KEY, '{not json')
    localStorage.setItem(LEGACY_KEY, '][')
    expect(listLayoutDocs()).toEqual([])
    expect(getLayoutDoc('a')).toBeUndefined()
    const doc = bootLayoutDoc('BTC-USD', 'coinbase')
    expect(doc.panes[0].symbol).toBe('BTC-USD')
    // A non-object docs value is also tolerated.
    localStorage.setItem(DOCS_KEY, '"just a string"')
    expect(listLayoutDocs()).toEqual([])
  })
})
