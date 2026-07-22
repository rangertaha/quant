// Multi-chart layout registry — the grid options the workspace offers. Like the
// other registries, a layout is data: id, label, cell count, and the CSS grid
// template. Adding a layout is one entry here; the LayoutMenu and the grid both
// read it, so nothing else changes.

import type { ChartType, IndicatorConfig } from './chartConfig'
import { DEFAULT_INDICATORS } from './chartConfig'
import type { Range } from '../components/tv/RangeBar'
import type { Timeframe, Venue } from '../types'

export type LayoutId = '1' | '2h' | '2v' | '3' | '4'

export interface LayoutDef {
  id: LayoutId
  label: string
  /** How many chart panes this layout shows. */
  cells: number
  /** CSS grid-template-columns / -rows for the grid container. */
  cols: string
  rows: string
}

export const LAYOUTS: LayoutDef[] = [
  { id: '1', label: 'Single', cells: 1, cols: '1fr', rows: '1fr' },
  { id: '2h', label: 'Two columns', cells: 2, cols: '1fr 1fr', rows: '1fr' },
  { id: '2v', label: 'Two rows', cells: 2, cols: '1fr', rows: '1fr 1fr' },
  { id: '3', label: 'Three', cells: 3, cols: '1fr 1fr 1fr', rows: '1fr' },
  { id: '4', label: 'Grid (2×2)', cells: 4, cols: '1fr 1fr', rows: '1fr 1fr' },
]

export const layoutById = (id: LayoutId): LayoutDef =>
  LAYOUTS.find((l) => l.id === id) ?? LAYOUTS[0]

/** One chart pane's independent state within a layout. */
export interface PaneState {
  id: string
  symbol: string
  timeframe: Timeframe
  venue: Venue
  chartType: ChartType
  indicators: IndicatorConfig
  range: Range
}

/** A fresh pane cloning a symbol/venue (used when a layout grows). */
export function makePane(symbol: string, venue: Venue): PaneState {
  return {
    id: crypto.randomUUID(),
    symbol,
    timeframe: '1h',
    venue,
    chartType: 'candles',
    indicators: DEFAULT_INDICATORS,
    range: 'All',
  }
}

/** Grow/shrink the pane list to a layout's cell count, cloning the last pane. */
export function fitPanes(panes: PaneState[], cells: number): PaneState[] {
  if (panes.length === cells) return panes
  if (panes.length > cells) return panes.slice(0, cells)
  const grown = [...panes]
  const seed = panes[panes.length - 1]
  while (grown.length < cells) grown.push(makePane(seed.symbol, seed.venue))
  return grown
}

// ---------------------------------------------------------------------------
// Layout documents — named, versioned workspace snapshots (the F1 layout
// document from docs/planning/tradingview/07-storage/layouts-api.md). One doc
// = grid + panes + active slot under a user-given name. Documents persist in
// localStorage now (tier 1) and are shaped to round-trip through the future
// `PUT /layouts` route (tier 2, milestone B3) unchanged. Drawings deliberately
// live in their own per-symbol store (TV's "save drawings separately" model).

export interface LayoutDoc {
  /** Schema version — loaders migrate old versions forward in memory. */
  v: 1
  id: string
  name: string
  grid: LayoutId
  activeIndex: number
  panes: PaneState[]
  /** RFC 3339; stamped on every save, echoed by the server once B3 lands. */
  updatedAt: string
}

const DOCS_KEY = 'quant.layouts'
const LAST_KEY = 'quant.layouts.last'
/** Pre-document single-workspace key — migrated into a doc on first boot. */
const LEGACY_KEY = 'quant.layout'

/** One pane is usable if the fields every consumer dereferences are present —
 * otherwise boot seeds `symbol: undefined` and the app fetches
 * `/bars?symbol=undefined` without ever crashing (silently broken). */
function isPane(p: unknown): p is PaneState {
  const pane = p as PaneState
  return (
    !!pane &&
    typeof pane === 'object' &&
    typeof pane.symbol === 'string' &&
    typeof pane.timeframe === 'string' &&
    typeof pane.venue === 'string' &&
    typeof pane.chartType === 'string' &&
    !!pane.indicators &&
    typeof pane.indicators === 'object'
  )
}

/** Minimal shape guard: enough to keep a hand-edited value from crashing boot.
 * Exported for reuse by import paths (file import, future server sync) that
 * need to validate an externally-sourced doc before it reaches the store. */
export function isLayoutDoc(d: unknown): d is LayoutDoc {
  const doc = d as LayoutDoc
  return (
    !!doc &&
    typeof doc === 'object' &&
    typeof doc.id === 'string' &&
    typeof doc.name === 'string' &&
    // Without this, a doc missing updatedAt passes the guard and the recency
    // sort's localeCompare throws — the exact crash the guard exists to stop.
    typeof doc.updatedAt === 'string' &&
    Array.isArray(doc.panes) &&
    doc.panes.length > 0 &&
    doc.panes.every(isPane)
  )
}

function readDocs(): Record<string, LayoutDoc> {
  try {
    const parsed = JSON.parse(localStorage.getItem(DOCS_KEY) ?? '{}')
    if (!parsed || typeof parsed !== 'object') return {}
    const docs: Record<string, LayoutDoc> = {}
    for (const [id, doc] of Object.entries(parsed)) {
      if (isLayoutDoc(doc)) docs[id] = doc
    }
    return docs
  } catch {
    return {}
  }
}

function writeDocs(docs: Record<string, LayoutDoc>): void {
  localStorage.setItem(DOCS_KEY, JSON.stringify(docs))
}

/** All saved layout documents, most recently updated first. */
export function listLayoutDocs(): LayoutDoc[] {
  return Object.values(readDocs()).sort((a, b) =>
    b.updatedAt.localeCompare(a.updatedAt),
  )
}

export function getLayoutDoc(id: string): LayoutDoc | undefined {
  return readDocs()[id]
}

/** Save (create or overwrite) a document; stamps `updatedAt` and marks it last-used. */
export function saveLayoutDoc(doc: Omit<LayoutDoc, 'updatedAt' | 'v'>): LayoutDoc {
  const stamped: LayoutDoc = { ...doc, v: 1, updatedAt: new Date().toISOString() }
  const docs = readDocs()
  docs[stamped.id] = stamped
  writeDocs(docs)
  localStorage.setItem(LAST_KEY, stamped.id)
  return stamped
}

export function deleteLayoutDoc(id: string): void {
  const docs = readDocs()
  delete docs[id]
  writeDocs(docs)
  if (localStorage.getItem(LAST_KEY) === id) localStorage.removeItem(LAST_KEY)
}

/**
 * The document to boot into: last-used → any saved doc → the legacy
 * single-workspace key (migrated to a doc named "Default") → a fresh default.
 * Boot never writes storage; migration persists on the first regular save.
 */
export function bootLayoutDoc(fallbackSymbol: string, fallbackVenue: Venue): LayoutDoc {
  const docs = readDocs()
  const last = localStorage.getItem(LAST_KEY)
  if (last && docs[last]) return docs[last]
  const first = listLayoutDocs()[0]
  if (first) return first
  try {
    const raw = JSON.parse(localStorage.getItem(LEGACY_KEY) ?? 'null')
    // The migration validates panes like every other read path — without the
    // filter a hand-edited legacy `{"panes":[{}]}` booted symbol=undefined
    // straight through the guard the docs path enforces.
    const legacyPanes = raw && Array.isArray(raw.panes) ? raw.panes.filter(isPane) : []
    if (legacyPanes.length) {
      const ai =
        raw.activeIndex >= 0 && raw.activeIndex < legacyPanes.length ? raw.activeIndex : 0
      return {
        v: 1,
        id: crypto.randomUUID(),
        name: 'Default',
        grid: raw.layout ?? '1',
        activeIndex: ai,
        panes: legacyPanes,
        updatedAt: new Date().toISOString(),
      }
    }
  } catch {
    /* fall through to a fresh default */
  }
  return {
    v: 1,
    id: crypto.randomUUID(),
    name: 'Default',
    grid: '1',
    activeIndex: 0,
    panes: [makePane(fallbackSymbol, fallbackVenue)],
    updatedAt: new Date().toISOString(),
  }
}
