// Drawing engine — the model + geometry behind the chart's drawing overlay.
//
// lightweight-charts ships no drawing tools, so we render them ourselves on a
// canvas laid over the chart. Every drawing is anchored in DATA space (time +
// price), not pixels, so it stays pinned to the same candles as you pan and
// zoom; the chart's own coordinate helpers convert to pixels each frame (see
// the Viewport built in Chart.tsx). This module is pure — no React, no DOM —
// so the interaction layer and the renderer share one source of truth.

/** An anchor in data space: a point on the chart independent of pan/zoom. */
export interface Anchor {
  time: number
  price: number
}

/** The kinds of drawing the engine can place. Mirrors the drawToolRegistry. */
export type DrawingKind =
  | 'trend'
  | 'ray'
  | 'extended'
  | 'hline'
  | 'vline'
  | 'hray'
  | 'rect'
  | 'ellipse'
  | 'circle'
  | 'arrow'
  | 'pricerange'
  | 'parallel'
  | 'flat'
  | 'fib'
  | 'measure'
  | 'text'
  | 'pricelabel'
  | 'callout'
  | 'flag'
  | 'arrowup'
  | 'arrowdown'

export interface Drawing {
  id: string
  kind: DrawingKind
  anchors: Anchor[]
  color: string
  width: number
  text?: string
  /** Hidden from the chart (Object Tree eye toggle) without deleting it. */
  hidden?: boolean
}

// How many anchors a kind collects before it's complete: 1 = single click,
// 2 = press-drag, 3 = press-drag (anchors 0&1) then a move+click (anchor 2).
export const ANCHORS_FOR: Record<DrawingKind, 1 | 2 | 3> = {
  hline: 1,
  vline: 1,
  hray: 1,
  text: 1,
  pricelabel: 1,
  callout: 1,
  flag: 1,
  arrowup: 1,
  arrowdown: 1,
  trend: 2,
  ray: 2,
  extended: 2,
  rect: 2,
  ellipse: 2,
  circle: 2,
  arrow: 2,
  pricerange: 2,
  fib: 2,
  measure: 2,
  parallel: 3,
  flat: 3,
}

/** Fibonacci retracement levels (ratio → drawn as a horizontal band). */
export const FIB_LEVELS = [0, 0.236, 0.382, 0.5, 0.618, 0.786, 1]

/**
 * Pixel/data conversion for the current view, rebuilt each render from the
 * chart. `null` from time/price conversion means "off-screen"; callers skip it.
 */
export interface Viewport {
  timeToX: (time: number) => number | null
  priceToY: (price: number) => number | null
  xToTime: (x: number) => number
  yToPrice: (y: number) => number
  width: number
  height: number
}

// ── Geometry ─────────────────────────────────────────────────────────────────

/** Distance from point (px,py) to the segment (x1,y1)–(x2,y2). */
function distToSegment(px: number, py: number, x1: number, y1: number, x2: number, y2: number) {
  const dx = x2 - x1
  const dy = y2 - y1
  const len2 = dx * dx + dy * dy
  if (len2 === 0) return Math.hypot(px - x1, py - y1)
  let t = ((px - x1) * dx + (py - y1) * dy) / len2
  t = Math.max(0, Math.min(1, t))
  return Math.hypot(px - (x1 + t * dx), py - (y1 + t * dy))
}

/** Extend the ray a→b to the viewport edge, returning the far endpoint. */
function extend(ax: number, ay: number, bx: number, by: number, w: number, h: number) {
  const dx = bx - ax
  const dy = by - ay
  const far = Math.hypot(w, h) * 2
  const len = Math.hypot(dx, dy) || 1
  return { x: ax + (dx / len) * far, y: ay + (dy / len) * far }
}

/**
 * Parallel-channel geometry: given the baseline a→b and a third point c, return
 * the segment parallel to a→b that passes through c. c is offset *perpendicular*
 * to the baseline so the parallel line spans the same x-extent as the baseline
 * (its position along the line doesn't matter — only the channel width does).
 */
function parallelSegment(
  ax: number,
  ay: number,
  bx: number,
  by: number,
  cx: number,
  cy: number,
) {
  const dx = bx - ax
  const dy = by - ay
  const len2 = dx * dx + dy * dy || 1
  // Component of (c−a) along the baseline; the remainder is the perpendicular
  // offset we translate both endpoints by.
  const proj = ((cx - ax) * dx + (cy - ay) * dy) / len2
  const ox = cx - ax - proj * dx
  const oy = cy - ay - proj * dy
  return { x1: ax + ox, y1: ay + oy, x2: bx + ox, y2: by + oy }
}

/** Stroke an arrowhead at (x2,y2) pointing along the (x1,y1)→(x2,y2) direction. */
function arrowHead(ctx: CanvasRenderingContext2D, x1: number, y1: number, x2: number, y2: number) {
  const ang = Math.atan2(y2 - y1, x2 - x1)
  const len = 11
  const spread = Math.PI / 7
  ctx.beginPath()
  ctx.moveTo(x2, y2)
  ctx.lineTo(x2 - len * Math.cos(ang - spread), y2 - len * Math.sin(ang - spread))
  ctx.moveTo(x2, y2)
  ctx.lineTo(x2 - len * Math.cos(ang + spread), y2 - len * Math.sin(ang + spread))
  ctx.stroke()
}

// ── Rendering ────────────────────────────────────────────────────────────────

const HIT_TOLERANCE = 6 // px

/** Draw one drawing. `selected` adds anchor handles + a brighter stroke. */
export function renderDrawing(
  ctx: CanvasRenderingContext2D,
  d: Drawing,
  vp: Viewport,
  selected: boolean,
) {
  const pts = d.anchors.map((a) => ({ x: vp.timeToX(a.time), y: vp.priceToY(a.price) }))
  if (pts.some((p) => p.x == null || p.y == null)) return
  const P = pts as { x: number; y: number }[]

  ctx.save()
  ctx.strokeStyle = d.color
  ctx.fillStyle = d.color
  ctx.lineWidth = d.width * (selected ? 1.5 : 1)
  ctx.font = '11px -apple-system, system-ui, sans-serif'

  const line = (x1: number, y1: number, x2: number, y2: number) => {
    ctx.beginPath()
    ctx.moveTo(x1, y1)
    ctx.lineTo(x2, y2)
    ctx.stroke()
  }

  switch (d.kind) {
    case 'trend':
    case 'measure':
      line(P[0].x, P[0].y, P[1].x, P[1].y)
      if (d.kind === 'measure') renderMeasureLabel(ctx, d, P, vp)
      break
    case 'ray': {
      const e = extend(P[0].x, P[0].y, P[1].x, P[1].y, vp.width, vp.height)
      line(P[0].x, P[0].y, e.x, e.y)
      break
    }
    case 'extended': {
      const a = extend(P[1].x, P[1].y, P[0].x, P[0].y, vp.width, vp.height)
      const b = extend(P[0].x, P[0].y, P[1].x, P[1].y, vp.width, vp.height)
      line(a.x, a.y, b.x, b.y)
      break
    }
    case 'hline':
      line(0, P[0].y, vp.width, P[0].y)
      priceTag(ctx, vp.width, P[0].y, d.anchors[0].price, d.color)
      break
    case 'hray':
      line(P[0].x, P[0].y, vp.width, P[0].y)
      break
    case 'vline':
      line(P[0].x, 0, P[0].x, vp.height)
      break
    case 'rect': {
      const x = Math.min(P[0].x, P[1].x)
      const y = Math.min(P[0].y, P[1].y)
      const w = Math.abs(P[1].x - P[0].x)
      const hgt = Math.abs(P[1].y - P[0].y)
      ctx.globalAlpha = 0.12
      ctx.fillRect(x, y, w, hgt)
      ctx.globalAlpha = 1
      ctx.strokeRect(x, y, w, hgt)
      break
    }
    case 'ellipse': {
      // Ellipse inscribed in the two-anchor bounding box.
      const cx = (P[0].x + P[1].x) / 2
      const cy = (P[0].y + P[1].y) / 2
      const rx = Math.abs(P[1].x - P[0].x) / 2
      const ry = Math.abs(P[1].y - P[0].y) / 2
      ctx.beginPath()
      ctx.ellipse(cx, cy, rx, ry, 0, 0, Math.PI * 2)
      ctx.globalAlpha = 0.12
      ctx.fill()
      ctx.globalAlpha = 1
      ctx.stroke()
      break
    }
    case 'circle': {
      // First anchor is the centre; the second sets the radius.
      const r = Math.hypot(P[1].x - P[0].x, P[1].y - P[0].y)
      ctx.beginPath()
      ctx.arc(P[0].x, P[0].y, r, 0, Math.PI * 2)
      ctx.globalAlpha = 0.12
      ctx.fill()
      ctx.globalAlpha = 1
      ctx.stroke()
      break
    }
    case 'arrow':
      line(P[0].x, P[0].y, P[1].x, P[1].y)
      arrowHead(ctx, P[0].x, P[0].y, P[1].x, P[1].y)
      break
    case 'pricerange': {
      const x = Math.min(P[0].x, P[1].x)
      const y = Math.min(P[0].y, P[1].y)
      const w = Math.abs(P[1].x - P[0].x)
      const hgt = Math.abs(P[1].y - P[0].y)
      ctx.globalAlpha = 0.12
      ctx.fillRect(x, y, w, hgt)
      ctx.globalAlpha = 1
      ctx.strokeRect(x, y, w, hgt)
      renderPriceRangeLabel(ctx, d, P)
      break
    }
    case 'parallel': {
      // Baseline through anchors 0→1, plus a parallel line through anchor 2.
      const s = parallelSegment(P[0].x, P[0].y, P[1].x, P[1].y, P[2].x, P[2].y)
      // Fill the parallelogram between the two lines.
      ctx.globalAlpha = 0.1
      ctx.beginPath()
      ctx.moveTo(P[0].x, P[0].y)
      ctx.lineTo(P[1].x, P[1].y)
      ctx.lineTo(s.x2, s.y2)
      ctx.lineTo(s.x1, s.y1)
      ctx.closePath()
      ctx.fill()
      ctx.globalAlpha = 1
      line(P[0].x, P[0].y, P[1].x, P[1].y)
      line(s.x1, s.y1, s.x2, s.y2)
      break
    }
    case 'flat': {
      // Horizontal band: top line at anchor 0's price, bottom at anchor 2's,
      // both spanning the x-range between anchors 0 and 1.
      const xL = Math.min(P[0].x, P[1].x)
      const xR = Math.max(P[0].x, P[1].x)
      const yA = P[0].y
      const yB = P[2].y
      ctx.globalAlpha = 0.1
      ctx.fillRect(xL, Math.min(yA, yB), xR - xL, Math.abs(yB - yA))
      ctx.globalAlpha = 1
      line(xL, yA, xR, yA)
      line(xL, yB, xR, yB)
      break
    }
    case 'fib':
      renderFib(ctx, d, P, vp)
      break
    case 'text':
      renderText(ctx, d, P[0])
      break
    case 'pricelabel':
      renderPriceLabel(ctx, d, P[0])
      break
    case 'callout':
      renderCallout(ctx, d, P[0])
      break
    case 'flag':
      renderFlag(ctx, P[0], d.color)
      break
    case 'arrowup':
    case 'arrowdown':
      renderArrowMarker(ctx, P[0], d.color, d.kind === 'arrowup')
      break
  }

  if (selected) {
    ctx.fillStyle = '#ffffff'
    ctx.strokeStyle = d.color
    ctx.lineWidth = 1
    for (const p of P) {
      ctx.beginPath()
      ctx.rect(p.x - 3, p.y - 3, 6, 6)
      ctx.fill()
      ctx.stroke()
    }
  }
  ctx.restore()
}

function priceTag(ctx: CanvasRenderingContext2D, xRight: number, y: number, price: number, color: string) {
  const label = price.toLocaleString(undefined, { maximumFractionDigits: 2 })
  ctx.save()
  ctx.font = '10px -apple-system, system-ui, sans-serif'
  const w = ctx.measureText(label).width + 8
  ctx.fillStyle = color
  ctx.fillRect(xRight - w, y - 7, w, 14)
  ctx.fillStyle = '#0a0a0a'
  ctx.textAlign = 'left'
  ctx.textBaseline = 'middle'
  ctx.fillText(label, xRight - w + 4, y)
  ctx.restore()
}

function renderFib(
  ctx: CanvasRenderingContext2D,
  d: Drawing,
  P: { x: number; y: number }[],
  vp: Viewport,
) {
  const [a, b] = [d.anchors[0], d.anchors[1]]
  const xL = Math.min(P[0].x, P[1].x)
  const xR = Math.max(P[0].x, P[1].x)
  const top = a.price
  const bottom = b.price
  ctx.textAlign = 'left'
  ctx.textBaseline = 'middle'
  for (const lvl of FIB_LEVELS) {
    const price = top + (bottom - top) * lvl
    // Map the level's PRICE through the viewport so it sits at the right height
    // on log / percent scales — pixel interpolation is only correct on a linear
    // axis, and would put the line at a different place than its own price label.
    const y = vp.priceToY(price) ?? P[0].y + (P[1].y - P[0].y) * lvl
    ctx.globalAlpha = 0.85
    ctx.beginPath()
    ctx.moveTo(xL, y)
    ctx.lineTo(xR, y)
    ctx.stroke()
    ctx.globalAlpha = 1
    ctx.fillText(
      `${(lvl * 100).toFixed(1)}  ${price.toLocaleString(undefined, { maximumFractionDigits: 2 })}`,
      xR + 4,
      y,
    )
  }
}

function renderText(ctx: CanvasRenderingContext2D, d: Drawing, p: { x: number; y: number }) {
  const label = d.text || 'Text'
  ctx.font = '13px -apple-system, system-ui, sans-serif'
  ctx.textAlign = 'left'
  ctx.textBaseline = 'top'
  ctx.fillText(label, p.x, p.y)
}

/** A price label: a small tag showing the anchor's price, centred on the point. */
function renderPriceLabel(ctx: CanvasRenderingContext2D, d: Drawing, p: { x: number; y: number }) {
  const label = d.anchors[0].price.toLocaleString(undefined, { maximumFractionDigits: 2 })
  ctx.save()
  ctx.font = '11px -apple-system, system-ui, sans-serif'
  const w = ctx.measureText(label).width + 12
  ctx.fillStyle = d.color
  ctx.fillRect(p.x - w / 2, p.y - 9, w, 18)
  ctx.fillStyle = '#0a0a0a'
  ctx.textAlign = 'center'
  ctx.textBaseline = 'middle'
  ctx.fillText(label, p.x, p.y)
  ctx.restore()
}

/** A callout: a text box offset up-right from the anchor, with a pointer to it. */
function renderCallout(ctx: CanvasRenderingContext2D, d: Drawing, p: { x: number; y: number }) {
  const label = d.text || 'Callout'
  // The box floats above-right of the anchored point it annotates.
  const boxX = p.x + 24
  const boxY = p.y - 44
  ctx.save()
  ctx.font = '12px -apple-system, system-ui, sans-serif'
  const w = ctx.measureText(label).width + 16
  const h = 24
  // Pointer from the box's lower-left corner down to the anchor.
  ctx.beginPath()
  ctx.moveTo(boxX, boxY + h)
  ctx.lineTo(p.x, p.y)
  ctx.stroke()
  // Box.
  ctx.globalAlpha = 0.12
  ctx.fillRect(boxX, boxY, w, h)
  ctx.globalAlpha = 1
  ctx.strokeRect(boxX, boxY, w, h)
  ctx.fillStyle = d.color
  ctx.textAlign = 'left'
  ctx.textBaseline = 'middle'
  ctx.fillText(label, boxX + 8, boxY + h / 2)
  ctx.restore()
}

/** A flag marker: a small pennant on a short pole rooted at the anchor. */
function renderFlag(ctx: CanvasRenderingContext2D, p: { x: number; y: number }, color: string) {
  ctx.save()
  ctx.strokeStyle = color
  ctx.fillStyle = color
  // Pole.
  ctx.beginPath()
  ctx.moveTo(p.x, p.y)
  ctx.lineTo(p.x, p.y - 20)
  ctx.stroke()
  // Pennant.
  ctx.beginPath()
  ctx.moveTo(p.x, p.y - 20)
  ctx.lineTo(p.x + 14, p.y - 16)
  ctx.lineTo(p.x, p.y - 12)
  ctx.closePath()
  ctx.fill()
  ctx.restore()
}

/** An up/down arrow glyph marker centred on the anchor point. */
function renderArrowMarker(
  ctx: CanvasRenderingContext2D,
  p: { x: number; y: number },
  color: string,
  up: boolean,
) {
  const half = 11
  const tipY = up ? p.y - half : p.y + half // the head end
  const tailY = up ? p.y + half : p.y - half
  const back = up ? 8 : -8 // from the tip back toward the tail, for the head base
  ctx.save()
  ctx.strokeStyle = color
  ctx.fillStyle = color
  ctx.lineWidth = 2
  // Stem.
  ctx.beginPath()
  ctx.moveTo(p.x, tailY)
  ctx.lineTo(p.x, tipY)
  ctx.stroke()
  // Filled head at the tip.
  ctx.beginPath()
  ctx.moveTo(p.x, tipY)
  ctx.lineTo(p.x - 6, tipY + back)
  ctx.lineTo(p.x + 6, tipY + back)
  ctx.closePath()
  ctx.fill()
  ctx.restore()
}

function renderMeasureLabel(
  ctx: CanvasRenderingContext2D,
  d: Drawing,
  P: { x: number; y: number }[],
  vp: Viewport,
) {
  const [a, b] = d.anchors
  const dPrice = b.price - a.price
  const pct = a.price !== 0 ? (dPrice / a.price) * 100 : 0
  const label = `${dPrice >= 0 ? '+' : ''}${dPrice.toLocaleString(undefined, {
    maximumFractionDigits: 2,
  })}  (${pct >= 0 ? '+' : ''}${pct.toFixed(2)}%)`
  const mx = (P[0].x + P[1].x) / 2
  const my = Math.min(P[0].y, P[1].y) - 10
  ctx.save()
  ctx.font = '11px -apple-system, system-ui, sans-serif'
  const w = ctx.measureText(label).width + 10
  ctx.fillStyle = dPrice >= 0 ? 'rgba(38,166,154,0.9)' : 'rgba(239,83,80,0.9)'
  ctx.fillRect(mx - w / 2, my - 8, w, 16)
  ctx.fillStyle = '#fff'
  ctx.textAlign = 'center'
  ctx.textBaseline = 'middle'
  ctx.fillText(label, mx, my)
  ctx.restore()
  void vp
}

/** Centre label for a price range: the price delta and % between the anchors. */
function renderPriceRangeLabel(
  ctx: CanvasRenderingContext2D,
  d: Drawing,
  P: { x: number; y: number }[],
) {
  const [a, b] = d.anchors
  const dPrice = b.price - a.price
  const pct = a.price !== 0 ? (dPrice / a.price) * 100 : 0
  const label = `${dPrice >= 0 ? '+' : ''}${dPrice.toLocaleString(undefined, {
    maximumFractionDigits: 2,
  })}  (${pct >= 0 ? '+' : ''}${pct.toFixed(2)}%)`
  const mx = (P[0].x + P[1].x) / 2
  const my = (P[0].y + P[1].y) / 2
  ctx.save()
  ctx.font = '11px -apple-system, system-ui, sans-serif'
  const w = ctx.measureText(label).width + 10
  ctx.fillStyle = dPrice >= 0 ? 'rgba(38,166,154,0.9)' : 'rgba(239,83,80,0.9)'
  ctx.fillRect(mx - w / 2, my - 8, w, 16)
  ctx.fillStyle = '#fff'
  ctx.textAlign = 'center'
  ctx.textBaseline = 'middle'
  ctx.fillText(label, mx, my)
  ctx.restore()
}

// ── Hit testing ──────────────────────────────────────────────────────────────

/** The id of the topmost drawing under (x,y), or null. Ignores hidden layers. */
export function hitTest(drawings: Drawing[], vp: Viewport, x: number, y: number): string | null {
  // Topmost first: later drawings render on top, so test in reverse.
  for (let i = drawings.length - 1; i >= 0; i--) {
    if (drawings[i].hidden) continue
    if (hits(drawings[i], vp, x, y)) return drawings[i].id
  }
  return null
}

/** Index of the anchor handle of `d` under (x,y) within `tol` px, or -1.
 * Picks the NEAREST in-tolerance anchor — first-match made anchor 0 win
 * whenever two anchors overlapped (a drawing dragged tiny), leaving the
 * other anchor permanently ungrabbable. */
export function anchorHandleAt(d: Drawing, vp: Viewport, x: number, y: number, tol = 8): number {
  let bestIdx = -1
  let bestDist = Infinity
  for (let i = 0; i < d.anchors.length; i++) {
    const px = vp.timeToX(d.anchors[i].time)
    const py = vp.priceToY(d.anchors[i].price)
    if (px == null || py == null) continue
    const dist = Math.hypot(x - px, y - py)
    if (dist <= tol && dist < bestDist) {
      bestDist = dist
      bestIdx = i
    }
  }
  return bestIdx
}

function hits(d: Drawing, vp: Viewport, x: number, y: number): boolean {
  const P = d.anchors.map((a) => ({ x: vp.timeToX(a.time), y: vp.priceToY(a.price) }))
  if (P.some((p) => p.x == null || p.y == null)) return false
  const p = P as { x: number; y: number }[]
  const t = HIT_TOLERANCE
  switch (d.kind) {
    case 'trend':
    case 'measure':
      return distToSegment(x, y, p[0].x, p[0].y, p[1].x, p[1].y) <= t
    case 'ray': {
      const e = extend(p[0].x, p[0].y, p[1].x, p[1].y, vp.width, vp.height)
      return distToSegment(x, y, p[0].x, p[0].y, e.x, e.y) <= t
    }
    case 'extended': {
      const a = extend(p[1].x, p[1].y, p[0].x, p[0].y, vp.width, vp.height)
      const b = extend(p[0].x, p[0].y, p[1].x, p[1].y, vp.width, vp.height)
      return distToSegment(x, y, a.x, a.y, b.x, b.y) <= t
    }
    case 'hline':
    case 'hray':
      return Math.abs(y - p[0].y) <= t && (d.kind === 'hline' || x >= p[0].x - t)
    case 'vline':
      return Math.abs(x - p[0].x) <= t
    case 'rect': {
      const x0 = Math.min(p[0].x, p[1].x)
      const x1 = Math.max(p[0].x, p[1].x)
      const y0 = Math.min(p[0].y, p[1].y)
      const y1 = Math.max(p[0].y, p[1].y)
      const nearV = (Math.abs(x - x0) <= t || Math.abs(x - x1) <= t) && y >= y0 - t && y <= y1 + t
      const nearH = (Math.abs(y - y0) <= t || Math.abs(y - y1) <= t) && x >= x0 - t && x <= x1 + t
      return nearV || nearH
    }
    case 'pricerange': {
      const x0 = Math.min(p[0].x, p[1].x)
      const x1 = Math.max(p[0].x, p[1].x)
      const y0 = Math.min(p[0].y, p[1].y)
      const y1 = Math.max(p[0].y, p[1].y)
      const nearV = (Math.abs(x - x0) <= t || Math.abs(x - x1) <= t) && y >= y0 - t && y <= y1 + t
      const nearH = (Math.abs(y - y0) <= t || Math.abs(y - y1) <= t) && x >= x0 - t && x <= x1 + t
      return nearV || nearH
    }
    case 'arrow':
      return distToSegment(x, y, p[0].x, p[0].y, p[1].x, p[1].y) <= t
    case 'parallel': {
      // Near the baseline or the parallel line.
      const s = parallelSegment(p[0].x, p[0].y, p[1].x, p[1].y, p[2].x, p[2].y)
      return (
        distToSegment(x, y, p[0].x, p[0].y, p[1].x, p[1].y) <= t ||
        distToSegment(x, y, s.x1, s.y1, s.x2, s.y2) <= t
      )
    }
    case 'flat': {
      // Near either horizontal edge, within the band's x-range.
      const xL = Math.min(p[0].x, p[1].x)
      const xR = Math.max(p[0].x, p[1].x)
      if (x < xL - t || x > xR + t) return false
      return Math.abs(y - p[0].y) <= t || Math.abs(y - p[2].y) <= t
    }
    case 'pricelabel':
      // The tag box centred on the anchor (approximate half-width).
      return Math.abs(x - p[0].x) <= 42 && Math.abs(y - p[0].y) <= 10
    case 'callout': {
      // The floating box (offset up-right) or the anchor point itself.
      const inBox = x >= p[0].x + 24 - t && x <= p[0].x + 120 && y >= p[0].y - 46 && y <= p[0].y - 18
      const nearAnchor = Math.hypot(x - p[0].x, y - p[0].y) <= t + 2
      return inBox || nearAnchor
    }
    case 'flag':
      // The pole + pennant sit above the anchor.
      return x >= p[0].x - t && x <= p[0].x + 16 && y >= p[0].y - 22 && y <= p[0].y + t
    case 'arrowup':
    case 'arrowdown':
      return Math.abs(x - p[0].x) <= 8 && Math.abs(y - p[0].y) <= 13
    case 'ellipse': {
      const cx = (p[0].x + p[1].x) / 2
      const cy = (p[0].y + p[1].y) / 2
      const rx = Math.abs(p[1].x - p[0].x) / 2
      const ry = Math.abs(p[1].y - p[0].y) / 2
      if (rx < 1 || ry < 1) return false
      // Distance to the unit circle in normalized space, scaled back to px.
      const k = Math.hypot((x - cx) / rx, (y - cy) / ry)
      return Math.abs(k - 1) * Math.min(rx, ry) <= t
    }
    case 'circle': {
      const r = Math.hypot(p[1].x - p[0].x, p[1].y - p[0].y)
      return Math.abs(Math.hypot(x - p[0].x, y - p[0].y) - r) <= t
    }
    case 'fib': {
      const xL = Math.min(p[0].x, p[1].x)
      const xR = Math.max(p[0].x, p[1].x)
      if (x < xL - t || x > xR + t) return false
      // Match the scale-aware render: hit-test each level at its price's height.
      const top = d.anchors[0].price
      const bottom = d.anchors[1].price
      return FIB_LEVELS.some((lvl) => {
        const ly = vp.priceToY(top + (bottom - top) * lvl) ?? p[0].y + (p[1].y - p[0].y) * lvl
        return Math.abs(y - ly) <= t
      })
    }
    case 'text':
      return x >= p[0].x - t && x <= p[0].x + 80 && Math.abs(y - p[0].y - 6) <= 12
  }
}

// ── Magnet snapping ──────────────────────────────────────────────────────────

/** Snap an anchor's price to the nearest OHLC of the bar under it (magnet mode). */
export function snapToOHLC(
  anchor: Anchor,
  bars: { time: number; open: number; high: number; low: number; close: number }[],
): Anchor {
  if (!bars.length) return anchor
  // Nearest bar by time.
  let best = bars[0]
  let bestDist = Infinity
  for (const b of bars) {
    const dt = Math.abs(b.time - anchor.time)
    if (dt < bestDist) {
      bestDist = dt
      best = b
    }
  }
  const candidates = [best.open, best.high, best.low, best.close]
  let price = candidates[0]
  let pd = Infinity
  for (const c of candidates) {
    const d = Math.abs(c - anchor.price)
    if (d < pd) {
      pd = d
      price = c
    }
  }
  return { time: best.time, price }
}
