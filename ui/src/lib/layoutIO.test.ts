import { describe, expect, it } from 'vitest'
import { parseImportedLayoutDoc } from './layoutIO'
import type { LayoutDoc } from './layouts'

const VALID_PANE = {
  symbol: 'BTC-USD',
  timeframe: '1h',
  venue: 'coinbase',
  chartType: 'candles',
  indicators: {},
  range: '1M',
}

const VALID_DOC: LayoutDoc = {
  v: 1,
  id: 'doc-1',
  name: 'My Layout',
  grid: '1',
  activeIndex: 0,
  panes: [VALID_PANE as LayoutDoc['panes'][number]],
  updatedAt: '2026-07-01T00:00:00.000Z',
}

describe('parseImportedLayoutDoc', () => {
  it('accepts a well-formed layout doc', () => {
    expect(parseImportedLayoutDoc(JSON.stringify(VALID_DOC))).toEqual(VALID_DOC)
  })

  it('rejects text that is not valid JSON', () => {
    expect(parseImportedLayoutDoc('{not json')).toBeNull()
  })

  it('rejects valid JSON that is not an object (e.g. a bare array or string)', () => {
    expect(parseImportedLayoutDoc('[1,2,3]')).toBeNull()
    expect(parseImportedLayoutDoc('"hello"')).toBeNull()
  })

  it('rejects a doc missing required fields', () => {
    const { name: _name, ...rest } = VALID_DOC
    expect(parseImportedLayoutDoc(JSON.stringify(rest))).toBeNull()
  })

  it('rejects a doc with an empty panes array', () => {
    expect(parseImportedLayoutDoc(JSON.stringify({ ...VALID_DOC, panes: [] }))).toBeNull()
  })

  it('rejects a doc whose panes are missing required pane fields', () => {
    const bad = { ...VALID_DOC, panes: [{ symbol: 'BTC-USD' }] }
    expect(parseImportedLayoutDoc(JSON.stringify(bad))).toBeNull()
  })

  it('rejects a doc missing updatedAt', () => {
    const { updatedAt: _updatedAt, ...rest } = VALID_DOC
    expect(parseImportedLayoutDoc(JSON.stringify(rest))).toBeNull()
  })
})
