import { useEffect, useRef, useState, type MouseEvent as ReactMouseEvent } from 'react'
import {
  ColorType,
  CrosshairMode,
  HistogramSeries,
  LineSeries,
  PriceScaleMode,
  createChart,
  type Coordinate,
  type IChartApi,
  type ISeriesApi,
  type Logical,
  type MouseEventParams,
  type UTCTimestamp,
} from 'lightweight-charts'
import type { Bar } from '../types'
import type {
  ChartSettings,
  ChartType,
  Crosshair,
  DrawTool,
  DrawToggles,
  Drawing,
  IndicatorConfig,
} from '../lib/chartConfig'
import type { LinePoint } from '../lib/indicators'
import { computeIndicator, indicatorById, instanceLabel } from '../lib/indicatorRegistry'
import { anchorsFor, crosshairModeFor, kindFor } from '../lib/drawToolRegistry'
import { chartTypeById } from '../lib/chartTypeRegistry'
import { buildContextMenu, type CtxMenuContext } from '../lib/contextMenuRegistry'
import { ChartContextMenu } from './tv/ChartContextMenu'
import {
  ANCHORS_FOR,
  anchorHandleAt,
  hitTest,
  renderDrawing,
  snapToOHLC,
  type Anchor,
  type Drawing as DrawingModel,
  type DrawingKind,
  type Viewport,
} from '../lib/drawings'
import type { Palette } from '../lib/themes'

const toLine = (pts: LinePoint[]) => pts.map((p) => ({ time: p.time as UTCTimestamp, value: p.value }))

interface Props {
  bars: Bar[]
  chartType: ChartType
  indicators: IndicatorConfig
  tool: DrawTool
  onToolChange: (t: DrawTool) => void
  drawings: Drawing[]
  onDrawings: (d: Drawing[]) => void
  toggles: DrawToggles
  settings: ChartSettings
  palette: Palette
  onCrosshair?: (c: Crosshair | undefined) => void
  /** Fires with the selected drawing's id (or null) so a style bar can attach. */
  onSelect?: (id: string | null) => void
  /** Open the chart-settings dialog (from the right-click menu). */
  onOpenChartSettings: () => void
  /** Create a price alert at the given price (from the right-click menu). */
  onCreateAlert: (price: number) => void
  /** When set, scroll the chart to center this time (unix seconds). */
  goToTime?: number | null
  /** Identity of the current series (venue:symbol:timeframe). The view is
   * auto-fit only when this changes — not on every data refresh. */
  seriesKey: string
  /** Filled with a snapshot function compositing the chart + drawings overlay
   * into one canvas (F1 screenshot export). Null while unmounted. */
  screenshotRef?: React.MutableRefObject<(() => HTMLCanvasElement | null) | null>
}

// A hex color with an alpha suffix, for translucent fills/volume bars.
const alpha = (hex: string, a: string) => `${hex}${a}`

export function Chart({
  bars,
  chartType,
  indicators,
  tool,
  onToolChange,
  drawings,
  onDrawings,
  toggles,
  settings,
  palette,
  onCrosshair,
  onSelect,
  onOpenChartSettings,
  onCreateAlert,
  goToTime,
  seriesKey,
  screenshotRef,
}: Props) {
  const containerRef = useRef<HTMLDivElement | null>(null)
  // The series this chart last auto-fit to. The view is fit only when the series
  // changes (symbol/timeframe/venue), so a live data refresh does not snap the
  // user's pan/zoom back to "show all".
  const fittedSeriesRef = useRef<string | null>(null)
  const overlayRef = useRef<HTMLCanvasElement | null>(null)
  const chartRef = useRef<IChartApi | null>(null)
  const mainRef = useRef<ISeriesApi<'Candlestick' | 'Line' | 'Area' | 'Bar' | 'Baseline'> | null>(
    null,
  )
  const volumeRef = useRef<ISeriesApi<'Histogram'> | null>(null)
  // The main series' last-set data — the logical index space for goToTime on
  // synthetic-time chart types (bricks/lines, not raw bars).
  const mainDataRef = useRef<{ time: number }[]>([])
  // Every indicator series (overlay or lower-pane), rebuilt from the registry.
  // Composite indicators contribute several series (lines + histograms).
  const indicatorSeriesRef = useRef<ISeriesApi<'Line' | 'Histogram'>[]>([])

  // Latest props for imperative subscriptions/handlers, without re-subscribing.
  const toolRef = useRef(tool)
  toolRef.current = tool
  const chartTypeRef = useRef(chartType)
  chartTypeRef.current = chartType
  const barsRef = useRef(bars)
  barsRef.current = bars
  const paletteRef = useRef(palette)
  paletteRef.current = palette
  const drawingsRef = useRef(drawings)
  drawingsRef.current = drawings
  const togglesRef = useRef(toggles)
  togglesRef.current = toggles
  const onDrawingsRef = useRef(onDrawings)
  onDrawingsRef.current = onDrawings
  const onToolChangeRef = useRef(onToolChange)
  onToolChangeRef.current = onToolChange
  const onSelectRef = useRef(onSelect)
  onSelectRef.current = onSelect
  const onOpenChartSettingsRef = useRef(onOpenChartSettings)
  onOpenChartSettingsRef.current = onOpenChartSettings
  const onCreateAlertRef = useRef(onCreateAlert)
  onCreateAlertRef.current = onCreateAlert

  // Right-click context menu (position + the price under the cursor).
  const [ctxMenu, setCtxMenu] = useState<{ x: number; y: number; price: number | null } | null>(
    null,
  )

  // Drawing interaction state (imperative — never triggers a React render).
  const selectedRef = useRef<string | null>(null)
  const draftRef = useRef<Drawing | null>(null)
  // For 3-anchor tools (channels): after the opening drag sets anchors 0&1, the
  // draft stays alive in this phase while a move+click places the 3rd anchor.
  const collectingThirdRef = useRef(false)
  // An in-progress move/reshape of an existing drawing. `handle` is the anchor
  // index being dragged (−1 = translate the whole drawing); `preview` holds the
  // live-edited copy drawn instead of the committed one until the drag lands.
  const editRef = useRef<{
    id: string
    handle: number
    startTime: number
    startPrice: number
    orig: Anchor[]
    preview: DrawingModel | null
  } | null>(null)

  // Set the selection and notify React (for the floating style bar).
  function select(id: string | null) {
    selectedRef.current = id
    onSelectRef.current?.(id)
  }

  // A symbol/timeframe/venue switch (seriesKey change) must drop any in-flight
  // gesture — none of draftRef/collectingThirdRef/editRef were tied to
  // anything keyed on the series, so a switch mid-gesture (e.g. a Cmd+K symbol
  // jump while a mouse button is still down) left a stale draft/edit that
  // would finalize against the NEW symbol's drawings on the next mouseup,
  // built from anchors resolved through two different price/time scales.
  useEffect(() => {
    draftRef.current = null
    collectingThirdRef.current = false
    editRef.current = null
    select(null)
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [seriesKey])

  // ── Coordinate viewport: data (time/price) ⇄ pixels, rebuilt each frame ─────
  // Drawings are anchored in time+price so they stay pinned to candles. Time ⇄
  // pixel goes through logical (fractional bar) indices, interpolated against
  // the loaded bars so anchors survive pan, zoom, and range changes.
  function buildViewport(): Viewport | null {
    const chart = chartRef.current
    const series = mainRef.current
    const overlay = overlayRef.current
    const el = containerRef.current
    if (!chart || !series || !overlay || !el) return null
    const ts = chart.timeScale()
    const bs = barsRef.current
    const width = el.clientWidth
    const height = el.clientHeight

    const timeToLogical = (time: number): number => {
      const n = bs.length
      if (n === 0) return 0
      if (n === 1) return 0
      if (time <= bs[0].time) {
        const span = bs[1].time - bs[0].time || 1
        return (time - bs[0].time) / span
      }
      if (time >= bs[n - 1].time) {
        const span = bs[n - 1].time - bs[n - 2].time || 1
        return n - 1 + (time - bs[n - 1].time) / span
      }
      // Binary search for the bracketing bars.
      let lo = 0
      let hi = n - 1
      while (hi - lo > 1) {
        const mid = (lo + hi) >> 1
        if (bs[mid].time <= time) lo = mid
        else hi = mid
      }
      const span = bs[hi].time - bs[lo].time || 1
      return lo + (time - bs[lo].time) / span
    }

    const logicalToTime = (logical: number): number => {
      const n = bs.length
      if (n === 0) return logical
      if (n === 1) return bs[0].time
      const i = Math.floor(logical)
      const f = logical - i
      if (i < 0) {
        const span = bs[1].time - bs[0].time || 1
        return bs[0].time + logical * span
      }
      if (i >= n - 1) {
        const span = bs[n - 1].time - bs[n - 2].time || 1
        return bs[n - 1].time + (logical - (n - 1)) * span
      }
      return bs[i].time + f * (bs[i + 1].time - bs[i].time)
    }

    return {
      width,
      height,
      timeToX: (t) => ts.logicalToCoordinate(timeToLogical(t) as Logical),
      priceToY: (p) => series.priceToCoordinate(p),
      xToTime: (x) => logicalToTime((ts.coordinateToLogical(x as Coordinate) ?? 0) as number),
      yToPrice: (y) => (series.coordinateToPrice(y as Coordinate) ?? 0) as number,
    }
  }

  // Resize the overlay backing store to the container (DPR-aware) and redraw.
  function resizeOverlay() {
    const overlay = overlayRef.current
    const el = containerRef.current
    if (!overlay || !el) return
    const dpr = window.devicePixelRatio || 1
    overlay.width = el.clientWidth * dpr
    overlay.height = el.clientHeight * dpr
    overlay.style.width = `${el.clientWidth}px`
    overlay.style.height = `${el.clientHeight}px`
    const ctx = overlay.getContext('2d')
    if (ctx) ctx.setTransform(dpr, 0, 0, dpr, 0, 0)
    redraw()
  }

  // Repaint every drawing (plus any in-progress draft) onto the overlay.
  function redraw() {
    const overlay = overlayRef.current
    const ctx = overlay?.getContext('2d')
    const vp = buildViewport()
    if (!overlay || !ctx || !vp) return
    ctx.clearRect(0, 0, vp.width, vp.height)
    // Synthetic-time types: the viewport's time↔logical mapping is keyed to
    // raw bars, but the axis is brick/line positions — every drawing would
    // render (and hit-test) at the wrong x. Suppressed until the synthetic
    // index axis lands; the hint chip in the JSX says so.
    if (chartTypeById(chartTypeRef.current).syntheticTime) return
    if (togglesRef.current.hidden) return
    const edit = editRef.current
    for (const d of drawingsRef.current) {
      if (d.hidden) continue
      // While dragging, draw the live preview in place of the committed drawing.
      const shown = edit && edit.preview && edit.id === d.id ? edit.preview : d
      renderDrawing(ctx, shown, vp, shown.id === selectedRef.current)
    }
    if (draftRef.current) renderDrawing(ctx, draftRef.current, vp, false)
  }

  // Build an anchor from a pixel point, snapping to OHLC when magnet is on.
  function anchorAt(x: number, y: number): Anchor {
    const vp = buildViewport()!
    const raw: Anchor = { time: vp.xToTime(x), price: vp.yToPrice(y) }
    return togglesRef.current.magnet ? snapToOHLC(raw, barsRef.current) : raw
  }

  // Create the chart once.
  useEffect(() => {
    const el = containerRef.current
    if (!el) return
    const p = paletteRef.current

    const chart = createChart(el, {
      layout: {
        background: { type: ColorType.Solid, color: p['--bg'] },
        textColor: p['--text-dim'],
        fontFamily: "-apple-system, BlinkMacSystemFont, 'Trebuchet MS', Roboto, Ubuntu, sans-serif",
        panes: { separatorColor: p['--border'] },
      },
      grid: {
        vertLines: { color: p['--bg-2'] },
        horzLines: { color: p['--bg-2'] },
      },
      crosshair: { mode: CrosshairMode.Normal },
      rightPriceScale: { borderColor: p['--border'] },
      timeScale: { borderColor: p['--border'], timeVisible: true, secondsVisible: false },
      autoSize: true,
    })
    chartRef.current = chart

    // Exact match for time-true types; for synthetic-time types (Renko's
    // nudged brick times match no raw bar) fall back to the latest bar at or
    // before the hovered time, so the Data Window shows the completing bar
    // instead of going blank.
    const findBar = (t: unknown): Bar | undefined => {
      if (typeof t !== 'number') return undefined
      const bs = barsRef.current
      const exact = bs.find((b) => b.time === t)
      if (exact || !chartTypeById(chartTypeRef.current).syntheticTime) return exact
      let lo = 0
      let hi = bs.length - 1
      if (hi < 0 || bs[0].time > t) return undefined
      while (lo < hi) {
        const mid = (lo + hi + 1) >> 1
        if (bs[mid].time <= t) lo = mid
        else hi = mid - 1
      }
      return bs[lo]
    }

    chart.subscribeCrosshairMove((param: MouseEventParams) => {
      if (!onCrosshair) return
      const b = findBar(param.time)
      onCrosshair(
        b
          ? { time: b.time, open: b.open, high: b.high, low: b.low, close: b.close, volume: b.volume }
          : undefined,
      )
    })

    // Cursor-mode selection: with a pure cursor the overlay is click-through, so
    // the chart's own click gives us the point to hit-test drawings against.
    chart.subscribeClick((param: MouseEventParams) => {
      if (anchorsFor(toolRef.current) > 0 || togglesRef.current.locked || !param.point) return
      const vp = buildViewport()
      if (!vp) return
      select(hitTest(drawingsRef.current, vp, param.point.x, param.point.y))
      redraw()
    })

    // Redraw drawings whenever the visible range changes (pan/zoom).
    chart.timeScale().subscribeVisibleLogicalRangeChange(() => redraw())

    const ro = new ResizeObserver(() => resizeOverlay())
    ro.observe(el)
    resizeOverlay()

    return () => {
      ro.disconnect()
      chart.remove()
      chartRef.current = null
      mainRef.current = null
      volumeRef.current = null
      indicatorSeriesRef.current = []
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [])

  // Reflect the active tool's crosshair mode and the overlay's click-through
  // state: a drawing tool captures pointer events; a cursor lets them fall to
  // the chart (so pan/zoom/crosshair keep working).
  useEffect(() => {
    const chart = chartRef.current
    const overlay = overlayRef.current
    if (chart) chart.applyOptions({ crosshair: { mode: crosshairModeFor(tool) } })
    if (overlay) {
      const drawing = anchorsFor(tool) > 0
      overlay.style.pointerEvents = drawing ? 'auto' : 'none'
      overlay.style.cursor = drawing ? 'crosshair' : 'default'
    }
  }, [tool])

  // Overlay pointer interaction: create drawings (click for 1-anchor tools,
  // drag for 2-anchor). Attached once; reads latest props via refs.
  useEffect(() => {
    const overlay = overlayRef.current
    if (!overlay) return

    const relative = (e: MouseEvent) => {
      const r = overlay.getBoundingClientRect()
      return { x: e.clientX - r.left, y: e.clientY - r.top }
    }

    const onDown = (e: MouseEvent) => {
      // No drawing on synthetic-time types — anchors would capture wrong times
      // (see redraw's guard); the hint chip explains the suppression.
      if (chartTypeById(chartTypeRef.current).syntheticTime) return
      const t = toolRef.current
      const kind = kindFor(t)
      if (!kind) return
      const { x, y } = relative(e)
      const a = anchorAt(x, y)
      // A channel awaiting its final anchor: this click drops the 3rd point.
      if (collectingThirdRef.current && draftRef.current) {
        draftRef.current.anchors[2] = a
        const done = draftRef.current
        draftRef.current = null
        collectingThirdRef.current = false
        finalize(done)
        return
      }
      if (ANCHORS_FOR[kind] === 1) {
        finalize(makeDrawing(kind, [a]))
      } else {
        // Begin a multi-anchor draft; the drag extends the second anchor. A
        // 3-anchor tool seeds a third so the later move+click has a slot to fill.
        draftRef.current = makeDrawing(kind, ANCHORS_FOR[kind] === 3 ? [a, a, a] : [a, a])
        redraw()
      }
    }

    const onMove = (e: MouseEvent) => {
      const draft = draftRef.current
      if (!draft) return
      const { x, y } = relative(e)
      // While collecting a channel's 3rd anchor the (button-up) move steers the
      // parallel offset; otherwise the drag extends the 2nd anchor.
      if (collectingThirdRef.current) draft.anchors[2] = anchorAt(x, y)
      else draft.anchors[1] = anchorAt(x, y)
      redraw()
    }

    const onUp = () => {
      const draft = draftRef.current
      if (!draft) return
      const [p0, p1] = draft.anchors
      const moved = p0.time !== p1.time || p0.price !== p1.price
      // A 3-anchor tool ends its first phase here: keep the draft and switch to
      // collecting the 3rd anchor via move+click. A zero-length drag cancels it.
      if (ANCHORS_FOR[draft.kind] === 3 && !collectingThirdRef.current) {
        if (moved) {
          collectingThirdRef.current = true
          draft.anchors[2] = { ...p1 } // start the parallel flush with the baseline
          redraw()
        } else {
          draftRef.current = null
          redraw()
          afterPlace()
        }
        return
      }
      draftRef.current = null
      // Measure is ephemeral (shown only while dragging); everything else lands.
      // A zero-length drag is treated as a cancel.
      if (draft.kind !== 'measure' && moved) finalize(draft)
      else {
        redraw()
        afterPlace()
      }
    }

    overlay.addEventListener('mousedown', onDown)
    window.addEventListener('mousemove', onMove)
    window.addEventListener('mouseup', onUp)
    return () => {
      overlay.removeEventListener('mousedown', onDown)
      window.removeEventListener('mousemove', onMove)
      window.removeEventListener('mouseup', onUp)
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [])

  // Cursor-mode editing: drag a selected drawing to move it, or drag one of its
  // endpoint handles to reshape it. The mousedown runs in the capture phase on
  // the container so we can intercept a grab *before* the chart starts a pan; a
  // mousedown on empty space is left untouched, so panning still works.
  useEffect(() => {
    const el = containerRef.current
    if (!el) return

    const relative = (e: MouseEvent) => {
      const r = el.getBoundingClientRect()
      return { x: e.clientX - r.left, y: e.clientY - r.top }
    }

    const onDown = (e: MouseEvent) => {
      // Only when a cursor tool is active (not while placing a new drawing), and
      // never when drawings are locked or hidden — or on synthetic-time types,
      // where drawings are suppressed entirely (hit-tests would be offset).
      if (chartTypeById(chartTypeRef.current).syntheticTime) return
      if (anchorsFor(toolRef.current) > 0 || togglesRef.current.locked || togglesRef.current.hidden)
        return
      if (e.button !== 0) return
      const vp = buildViewport()
      if (!vp) return
      const { x, y } = relative(e)

      // Prefer grabbing an endpoint handle of the already-selected drawing.
      const sel = drawingsRef.current.find((d) => d.id === selectedRef.current)
      let target: Drawing | undefined
      let handle = -1
      if (sel) {
        handle = anchorHandleAt(sel, vp, x, y)
        if (handle >= 0) target = sel
      }
      // Otherwise grab the body of whichever drawing sits under the cursor.
      if (!target) {
        const id = hitTest(drawingsRef.current, vp, x, y)
        if (id) target = drawingsRef.current.find((d) => d.id === id)
      }
      if (!target) return // Empty space — let the chart pan.

      // Take over: stop the chart from panning and begin the edit drag.
      e.preventDefault()
      e.stopPropagation()
      select(target.id)
      editRef.current = {
        id: target.id,
        handle,
        startTime: vp.xToTime(x),
        startPrice: vp.yToPrice(y),
        orig: target.anchors.map((a) => ({ ...a })),
        preview: null,
      }
      redraw()
    }

    const onMove = (e: MouseEvent) => {
      const ed = editRef.current
      if (!ed) return
      const vp = buildViewport()
      if (!vp) return
      const { x, y } = relative(e)
      const base = drawingsRef.current.find((d) => d.id === ed.id)
      if (!base) return
      let anchors: Anchor[]
      if (ed.handle >= 0) {
        // Reshape: move just the grabbed anchor (magnet snaps it to OHLC).
        const raw: Anchor = { time: vp.xToTime(x), price: vp.yToPrice(y) }
        const moved = togglesRef.current.magnet ? snapToOHLC(raw, barsRef.current) : raw
        anchors = ed.orig.map((a, i) => (i === ed.handle ? moved : { ...a }))
      } else {
        // Move: translate every anchor by the drag delta, in data space.
        const dt = vp.xToTime(x) - ed.startTime
        const dp = vp.yToPrice(y) - ed.startPrice
        anchors = ed.orig.map((a) => ({ time: a.time + dt, price: a.price + dp }))
      }
      ed.preview = { ...base, anchors }
      redraw()
    }

    const onUp = () => {
      const ed = editRef.current
      if (!ed) return
      editRef.current = null
      // Commit the reshape/move to React state (only if it actually changed).
      if (ed.preview) {
        onDrawingsRef.current(drawingsRef.current.map((d) => (d.id === ed.id ? ed.preview! : d)))
      } else {
        redraw()
      }
    }

    el.addEventListener('mousedown', onDown, true)
    window.addEventListener('mousemove', onMove)
    window.addEventListener('mouseup', onUp)
    return () => {
      el.removeEventListener('mousedown', onDown, true)
      window.removeEventListener('mousemove', onMove)
      window.removeEventListener('mouseup', onUp)
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [])

  // Keyboard: Delete removes the selection, Escape cancels a draft/selection.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        draftRef.current = null
        collectingThirdRef.current = false
        editRef.current = null
        select(null)
        onToolChangeRef.current('cursor')
        redraw()
      } else if (
        (e.key === 'Delete' || e.key === 'Backspace') &&
        selectedRef.current &&
        !togglesRef.current.locked
      ) {
        const id = selectedRef.current
        select(null)
        onDrawingsRef.current(drawingsRef.current.filter((d) => d.id !== id))
      }
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [])

  function makeDrawing(kind: DrawingKind, anchors: Anchor[]): Drawing {
    const p = paletteRef.current
    const color = kind === 'measure' ? p['--accent'] : p['--accent']
    let text: string | undefined
    if (kind === 'text' || kind === 'callout') {
      const dflt = kind === 'callout' ? 'Callout' : 'Text'
      text = typeof window.prompt === 'function' ? window.prompt('Text', dflt) || dflt : dflt
    }
    return { id: crypto.randomUUID(), kind, anchors, color, width: 2, text }
  }

  // Commit a finished drawing and, unless keep-drawing is on, revert to cursor.
  function finalize(d: Drawing) {
    onDrawingsRef.current([...drawingsRef.current, d])
    afterPlace()
  }

  function afterPlace() {
    if (!togglesRef.current.keepDrawing) onToolChangeRef.current('cursor')
  }

  // Right-click → open the context menu with the price under the cursor.
  //
  // `vp.yToPrice` reads the MAIN series' price scale (`series.coordinateToPrice`,
  // see buildViewport above), which is only valid for a y within the main
  // pane's own height — a container-relative y that lands in a stacked lower
  // indicator pane (RSI/MACD/Stochastic/etc., rendered below the main pane by
  // lightweight-charts' multi-pane layout) is well past the main pane's actual
  // bottom and produces an extrapolated, meaningless price with no bounds
  // check. Bounding against the main pane's own height (not the full
  // container height `vp.height`) makes `price` correctly null in that case,
  // which contextMenuRegistry.ts already gates "Create alert"/"Copy price"/
  // "Add horizontal line" behind (`ctx.price != null`).
  function onContextMenu(e: ReactMouseEvent) {
    const el = containerRef.current
    const vp = buildViewport()
    const chart = chartRef.current
    if (!el || !vp || !chart) return
    e.preventDefault()
    const r = el.getBoundingClientRect()
    const x = e.clientX - r.left
    const y = e.clientY - r.top
    const mainPaneHeight = chart.panes()[0]?.getHeight() ?? vp.height
    const price = y >= 0 && y <= mainPaneHeight ? vp.yToPrice(y) : null
    setCtxMenu({ x, y, price })
  }

  // Build the menu's action context from the current cursor position.
  function menuContext(): CtxMenuContext | null {
    if (!ctxMenu) return null
    const vp = buildViewport()
    return {
      price: ctxMenu.price,
      resetView: () => chartRef.current?.timeScale().fitContent(),
      copyPrice: () => {
        if (ctxMenu.price != null) void navigator.clipboard?.writeText(String(ctxMenu.price))
      },
      addHLine: () => {
        if (ctxMenu.price == null || !vp) return
        const time = vp.xToTime(ctxMenu.x)
        finalize(makeDrawing('hline', [{ time, price: ctxMenu.price }]))
      },
      clearDrawings: () => onDrawingsRef.current([]),
      hasDrawings: drawingsRef.current.length > 0,
      saveImage: saveChartImage,
      openSettings: () => onOpenChartSettingsRef.current(),
      addAlert: () => {
        if (ctxMenu.price != null) onCreateAlertRef.current(ctxMenu.price)
      },
      syntheticTime: chartTypeById(chartTypeRef.current).syntheticTime === true,
    }
  }

  // Export the chart (with drawings composited on top) as a PNG download.
  function saveChartImage() {
    const chart = chartRef.current
    if (!chart) return
    const shot = chart.takeScreenshot()
    const overlay = overlayRef.current
    const octx = shot.getContext('2d')
    if (overlay && octx && !togglesRef.current.hidden) {
      octx.drawImage(overlay, 0, 0, shot.width, shot.height)
    }
    shot.toBlob((blob) => {
      if (!blob) return
      const url = URL.createObjectURL(blob)
      const a = document.createElement('a')
      a.href = url
      a.download = 'chart.png'
      a.click()
      URL.revokeObjectURL(url)
    })
  }

  // (Re)create the main price series when the chart type OR palette changes, so
  // a theme switch recolors the candles/line and redraws.
  useEffect(() => {
    const chart = chartRef.current
    if (!chart) return
    if (mainRef.current) {
      chart.removeSeries(mainRef.current)
      mainRef.current = null
    }
    // The registry owns how each chart type's series is built and colored.
    mainRef.current = chartTypeById(chartType).addTo(chart, palette)
    syncData()
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [chartType, palette])

  // Recolor the chart frame (background, grid, axes) on a theme change.
  useEffect(() => {
    const chart = chartRef.current
    if (!chart) return
    chart.applyOptions({
      layout: {
        background: { type: ColorType.Solid, color: palette['--bg'] },
        textColor: palette['--text-dim'],
        panes: { separatorColor: palette['--border'] },
      },
      grid: {
        vertLines: { color: palette['--bg-2'] },
        horzLines: { color: palette['--bg-2'] },
      },
      rightPriceScale: { borderColor: palette['--border'] },
      timeScale: { borderColor: palette['--border'] },
    })
  }, [palette])

  // Apply chart settings (scale mode, precision, grid) via chart/series options
  // — no series rebuild. Re-runs on settings change and after a series recreate.
  useEffect(() => {
    const chart = chartRef.current
    if (!chart) return
    const mode =
      settings.scaleMode === 'log'
        ? PriceScaleMode.Logarithmic
        : settings.scaleMode === 'percent'
          ? PriceScaleMode.Percentage
          : PriceScaleMode.Normal
    chart.priceScale('right').applyOptions({ mode })
    chart.applyOptions({
      grid: {
        vertLines: { visible: settings.grid },
        horzLines: { visible: settings.grid },
      },
    })
    if (mainRef.current) {
      mainRef.current.applyOptions(
        settings.precision > 0
          ? { priceFormat: { type: 'price', precision: settings.precision, minMove: 1 / 10 ** settings.precision } }
          : { priceFormat: { type: 'price' } },
      )
    }
  }, [settings, chartType])

  // Snapshot: expose a composite of the chart render + the drawings overlay.
  // Both canvases are device-pixel sized against the same container, so the
  // overlay maps onto the screenshot 1:1 (stretched defensively to its dims).
  useEffect(() => {
    if (!screenshotRef) return
    screenshotRef.current = () => {
      const chart = chartRef.current
      if (!chart) return null
      const shot = chart.takeScreenshot()
      const overlay = overlayRef.current
      if (!overlay || overlay.width === 0) return shot
      const out = document.createElement('canvas')
      out.width = shot.width
      out.height = shot.height
      const ctx = out.getContext('2d')
      if (!ctx) return shot
      ctx.drawImage(shot, 0, 0)
      ctx.drawImage(overlay, 0, 0, out.width, out.height)
      return out
    }
    return () => {
      screenshotRef.current = null
    }
  }, [screenshotRef])

  // Go-to-date: center the chart on the point nearest the requested time.
  // The logical index space is the MAIN SERIES' data — for synthetic-time
  // types (Renko/Line Break) that is bricks/lines, not raw bars, so the
  // search runs over what the series actually shows (searching raw bars gave
  // a raw-bar index applied as a brick index: wrong region or blank view).
  useEffect(() => {
    const chart = chartRef.current
    if (!chart || goToTime == null) return
    const pts = chartTypeById(chartTypeRef.current).syntheticTime
      ? mainDataRef.current
      : barsRef.current
    if (pts.length < 2) return
    let idx = 0
    let best = Infinity
    for (let i = 0; i < pts.length; i++) {
      const d = Math.abs(pts[i].time - goToTime)
      if (d < best) {
        best = d
        idx = i
      }
    }
    chart.timeScale().setVisibleLogicalRange({
      from: (idx - 40) as Logical,
      to: (idx + 40) as Logical,
    })
  }, [goToTime])

  // Push data whenever bars or indicator config change.
  useEffect(() => {
    syncData()
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [bars, indicators, seriesKey])

  // Repaint drawings when the drawing set or toggles change.
  useEffect(() => {
    redraw()
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [drawings, toggles])

  function syncData() {
    const chart = chartRef.current
    const main = mainRef.current
    if (!chart || !main) return

    // Main series — the registry owns each type's data mapping (OHLC passthrough,
    // close-only value, or the Heikin Ashi transform) and any post-set tuning.
    const def = chartTypeById(chartType)
    // seriesKey identifies this venue:symbol:timeframe, so synthetic-time types
    // (Renko) can freeze per-series parameters like the box across polls.
    const data = def.toData(bars, seriesKey)
    // eslint-disable-next-line @typescript-eslint/no-explicit-any
    main.setData(data as any)
    def.onData?.(main, bars)
    mainDataRef.current = data as { time: number }[]

    // Price-derived types (Renko / Line Break) put the main series on
    // synthetic/sparse times. Any other series added at raw bar times would
    // land at different x-positions AND distort the shared axis's logical
    // space — so volume and indicators are suppressed until the synthetic
    // index axis lands (see chartTypeRegistry's caveat + the F6 plan).
    const synthetic = def.syntheticTime === true

    // Volume.
    if (volumeRef.current) {
      chart.removeSeries(volumeRef.current)
      volumeRef.current = null
    }
    if (indicators.showVolume && !synthetic) {
      const vol = chart.addSeries(HistogramSeries, {
        priceFormat: { type: 'volume' },
        priceScaleId: '',
      })
      chart.priceScale('').applyOptions({ scaleMargins: { top: 0.82, bottom: 0 } })
      vol.setData(
        bars.map((b) => ({
          time: b.time as UTCTimestamp,
          value: b.volume,
          color: alpha(paletteRef.current[b.close >= b.open ? '--up' : '--down'], '55'),
        })),
      )
      volumeRef.current = vol
    }

    // Indicators, from the registry. Overlays draw on the price pane (0);
    // each lower-pane indicator gets its own pane (1, 2, …). A composite
    // indicator (MACD, Bollinger…) returns several series that all share its
    // pane. Adding an indicator to the app is adding a registry entry — the
    // multi-series shape means nothing changes here.
    for (const s of indicatorSeriesRef.current) chart.removeSeries(s)
    indicatorSeriesRef.current = []
    let lowerPane = 0
    for (const item of indicators.items) {
      if (synthetic) break // suppressed on synthetic-time types (see above)
      if (item.hidden) continue
      const iDef = indicatorById(item.defId)
      if (!iDef) continue
      const paneIndex = iDef.pane === 'lower' ? ++lowerPane : 0
      const seriesList = computeIndicator(iDef, bars, item.params)
      seriesList.forEach((s, i) => {
        const title = i === 0 ? instanceLabel(iDef, item.params) : ''
        if (s.style === 'histogram') {
          const hist = chart.addSeries(
            HistogramSeries,
            { color: s.color, priceLineVisible: false, lastValueVisible: false, title },
            paneIndex,
          )
          hist.setData(
            s.points.map((pt) => ({
              time: pt.time as UTCTimestamp,
              value: pt.value,
              color: alpha(
                pt.value >= 0 ? paletteRef.current['--up'] : paletteRef.current['--down'],
                '99',
              ),
            })),
          )
          indicatorSeriesRef.current.push(hist)
        } else {
          const line = chart.addSeries(
            LineSeries,
            {
              color: s.color,
              lineWidth: (s.lineWidth ?? 1) as 1 | 2 | 3 | 4,
              priceLineVisible: false,
              lastValueVisible: false,
              title,
            },
            paneIndex,
          )
          line.setData(toLine(s.points))
          indicatorSeriesRef.current.push(line)
        }
      })
    }

    // Auto-fit only on a genuinely new series — not on every poll, which would
    // discard a pan/zoom the user set. A live append to the same series keeps
    // the current view; `resetView` (and switching symbol/timeframe) re-fits.
    if (bars.length && fittedSeriesRef.current !== seriesKey) {
      chart.timeScale().fitContent()
      fittedSeriesRef.current = seriesKey
    }
    redraw()
  }

  const menuCtx = ctxMenu ? menuContext() : null
  const synthetic = chartTypeById(chartType).syntheticTime === true
  return (
    <div ref={containerRef} className="chart-canvas" onContextMenu={onContextMenu}>
      <canvas ref={overlayRef} className="draw-overlay" />
      {synthetic && (
        <div className="synthetic-hint" title="Renko / Line Break re-time the x-axis, so bar-anchored overlays would render at wrong positions. A synthetic index axis is planned (F6).">
          price-derived chart — drawings, volume &amp; indicators hidden
        </div>
      )}
      {ctxMenu && menuCtx && (
        <ChartContextMenu
          x={ctxMenu.x}
          y={ctxMenu.y}
          items={buildContextMenu(menuCtx)}
          onClose={() => setCtxMenu(null)}
        />
      )}
    </div>
  )
}
