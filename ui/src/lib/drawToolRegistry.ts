// Drawing-tool registry — the left rail's tools derive entirely from this list.
// Tools are organized into TradingView's flyout GROUPS (cursors, lines, fib,
// shapes, annotation); the rail shows one button per group and opens a flyout
// with that group's tools. A tool declares which drawing `kind` it places (see
// drawings.ts) and how many anchors it collects. Control toggles (magnet,
// keep-drawing, lock, hide) and the clear action live in TOOL_CONTROLS.
//
// Adding a tool = one entry here; the rail and the Chart's interaction layer
// both read this registry, so nothing else changes.

import { CrosshairMode } from 'lightweight-charts'
import { ANCHORS_FOR, type DrawingKind } from './drawings'

export type DrawToolId =
  | 'cursor'
  | 'crosshair'
  | 'dot'
  | 'trend'
  | 'ray'
  | 'extended'
  | 'hline'
  | 'hray'
  | 'vline'
  | 'parallel'
  | 'flat'
  | 'fib'
  | 'rect'
  | 'ellipse'
  | 'circle'
  | 'arrow'
  | 'arrowup'
  | 'arrowdown'
  | 'pricerange'
  | 'text'
  | 'pricelabel'
  | 'callout'
  | 'flag'
  | 'measure'

export type ToolGroup = 'cursors' | 'lines' | 'fib' | 'shapes' | 'annotation' | 'tools'

export interface DrawToolDef {
  id: DrawToolId
  glyph: string
  title: string
  group: ToolGroup
  /** The drawing this tool places. Omitted for pure cursors (no drawing). */
  kind?: DrawingKind
  /** Crosshair mode this tool implies while active. */
  crosshair?: 'normal' | 'magnet'
}

export const DRAW_TOOLS: DrawToolDef[] = [
  // Cursors
  { id: 'cursor', glyph: '↖', title: 'Cursor', group: 'cursors', crosshair: 'normal' },
  { id: 'crosshair', glyph: '✛', title: 'Crosshair', group: 'cursors', crosshair: 'normal' },
  { id: 'dot', glyph: '·', title: 'Dot cursor', group: 'cursors', crosshair: 'magnet' },
  // Lines
  { id: 'trend', glyph: '╱', title: 'Trend line', group: 'lines', kind: 'trend' },
  { id: 'ray', glyph: '⟋', title: 'Ray', group: 'lines', kind: 'ray' },
  { id: 'extended', glyph: '⤢', title: 'Extended line', group: 'lines', kind: 'extended' },
  { id: 'hline', glyph: '━', title: 'Horizontal line', group: 'lines', kind: 'hline' },
  { id: 'hray', glyph: '╾', title: 'Horizontal ray', group: 'lines', kind: 'hray' },
  { id: 'vline', glyph: '│', title: 'Vertical line', group: 'lines', kind: 'vline' },
  { id: 'parallel', glyph: '⫽', title: 'Parallel channel', group: 'lines', kind: 'parallel' },
  { id: 'flat', glyph: '☰', title: 'Flat channel', group: 'lines', kind: 'flat' },
  // Fibonacci
  { id: 'fib', glyph: '𝆑', title: 'Fib retracement', group: 'fib', kind: 'fib' },
  // Shapes
  { id: 'rect', glyph: '▭', title: 'Rectangle', group: 'shapes', kind: 'rect' },
  { id: 'ellipse', glyph: '⬭', title: 'Ellipse', group: 'shapes', kind: 'ellipse' },
  { id: 'circle', glyph: '◯', title: 'Circle', group: 'shapes', kind: 'circle' },
  { id: 'arrow', glyph: '↗', title: 'Arrow', group: 'shapes', kind: 'arrow' },
  { id: 'arrowup', glyph: '↑', title: 'Arrow up', group: 'shapes', kind: 'arrowup' },
  { id: 'arrowdown', glyph: '↓', title: 'Arrow down', group: 'shapes', kind: 'arrowdown' },
  // Annotation
  { id: 'text', glyph: 'T', title: 'Text', group: 'annotation', kind: 'text' },
  { id: 'pricelabel', glyph: '🏷', title: 'Price label', group: 'annotation', kind: 'pricelabel' },
  { id: 'callout', glyph: '💬', title: 'Callout', group: 'annotation', kind: 'callout' },
  { id: 'flag', glyph: '⚑', title: 'Flag', group: 'annotation', kind: 'flag' },
  // Tools
  { id: 'measure', glyph: '⤡', title: 'Measure', group: 'tools', kind: 'measure' },
  { id: 'pricerange', glyph: '⇕', title: 'Price range', group: 'tools', kind: 'pricerange' },
]

/** Group display order and the label shown for the group's flyout. */
export const TOOL_GROUPS: { group: ToolGroup; title: string }[] = [
  { group: 'cursors', title: 'Cursors' },
  { group: 'lines', title: 'Trend lines' },
  { group: 'fib', title: 'Fibonacci' },
  { group: 'shapes', title: 'Shapes' },
  { group: 'annotation', title: 'Annotation' },
  { group: 'tools', title: 'Measure & tools' },
]

/**
 * Sticky, chart-wide toggles/actions rendered below the tool groups.
 *
 * The toggle ids MUST match the `DrawToggles` keys exactly — `App.onToggle`
 * writes `toggles[id]` and the Chart reads `toggles.locked` / `toggles.hidden`.
 * Using `'lock'`/`'hide'` here (while the state keys are `locked`/`hidden`) wrote
 * phantom properties and left Lock/Hide dead while still appearing toggled.
 */
export type ToolControlId = 'magnet' | 'keepDrawing' | 'locked' | 'hidden' | 'remove'

export const TOOL_CONTROLS: { id: ToolControlId; glyph: string; title: string }[] = [
  { id: 'magnet', glyph: '🧲', title: 'Magnet — snap to OHLC' },
  { id: 'keepDrawing', glyph: '✎', title: 'Keep drawing mode' },
  { id: 'locked', glyph: '🔒', title: 'Lock all drawings' },
  { id: 'hidden', glyph: '🚫', title: 'Hide all drawings' },
  { id: 'remove', glyph: '🗑', title: 'Remove all drawings' },
]

const BY_ID = new Map(DRAW_TOOLS.map((t) => [t.id, t]))

export function drawToolById(id: DrawToolId): DrawToolDef | undefined {
  return BY_ID.get(id)
}

/** Tools belonging to a group, in registry order. */
export function toolsInGroup(group: ToolGroup): DrawToolDef[] {
  return DRAW_TOOLS.filter((t) => t.group === group)
}

/** The drawing kind a tool places, if any. */
export function kindFor(id: DrawToolId): DrawingKind | undefined {
  return BY_ID.get(id)?.kind
}

/** How many anchors the active tool collects (0 for pure cursors). */
export function anchorsFor(id: DrawToolId): 0 | 1 | 2 | 3 {
  const kind = kindFor(id)
  return kind ? ANCHORS_FOR[kind] : 0
}

/** The lightweight-charts CrosshairMode implied by a tool (defaults to Normal). */
export function crosshairModeFor(id: DrawToolId): CrosshairMode {
  return drawToolById(id)?.crosshair === 'magnet' ? CrosshairMode.Magnet : CrosshairMode.Normal
}
