// Drawing-tool registry — the left rail's tools and the chart's per-tool
// behavior both derive from this one list, mirroring the indicator/panel
// registries. A tool declares how it looks (glyph/title/order), whether it's
// wired up (`ready`), and its behavior semantics the Chart reads: what a click
// places (`place`), whether selecting it clears drawings (`clears`), and which
// crosshair mode it implies. Adding a tool = one entry here.

import { CrosshairMode } from 'lightweight-charts'

export type DrawToolId = 'cursor' | 'crosshair' | 'hline' | 'trend' | 'clear'

export interface DrawToolDef {
  id: DrawToolId
  glyph: string
  title: string
  /** Lower sorts higher on the rail. */
  order: number
  /** False = placeholder (dimmed, not yet wired). */
  ready: boolean
  /** A click on the chart places this kind of drawing while the tool is active. */
  place?: 'hline'
  /** Selecting the tool clears existing drawings. */
  clears?: boolean
  /** Crosshair mode this tool implies (magnet snaps to bar values). */
  crosshair?: 'normal' | 'magnet'
}

export const DRAW_TOOLS: DrawToolDef[] = [
  { id: 'cursor', glyph: '⤢', title: 'Cursor (magnet)', order: 10, ready: true, crosshair: 'magnet' },
  { id: 'crosshair', glyph: '✛', title: 'Crosshair', order: 20, ready: true, crosshair: 'normal' },
  { id: 'trend', glyph: '╱', title: 'Trend line (soon)', order: 30, ready: false },
  {
    id: 'hline',
    glyph: '━',
    title: 'Horizontal line — click to place',
    order: 40,
    ready: true,
    place: 'hline',
  },
  { id: 'clear', glyph: '🗑', title: 'Clear drawings', order: 50, ready: true, clears: true },
]

const BY_ID = new Map(DRAW_TOOLS.map((t) => [t.id, t]))

export function drawToolById(id: DrawToolId): DrawToolDef | undefined {
  return BY_ID.get(id)
}

/** Rail tools in display order. */
export function railTools(): DrawToolDef[] {
  return [...DRAW_TOOLS].sort((a, b) => a.order - b.order)
}

/** The lightweight-charts CrosshairMode implied by a tool (defaults to Normal). */
export function crosshairModeFor(id: DrawToolId): CrosshairMode {
  return drawToolById(id)?.crosshair === 'magnet' ? CrosshairMode.Magnet : CrosshairMode.Normal
}
