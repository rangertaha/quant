import { useEffect, useMemo, useRef, useState } from 'react'
import './App.css'
import { QuantClient } from './lib/api'
import type { Connection } from './lib/settings'
import { toggleFullscreen } from './lib/fullscreen'
import { useAuth } from './components/providers/AuthProvider'
import { usePolling } from './lib/usePolling'
import { useQuotes } from './lib/useQuotes'
import { useEventStream } from './lib/useEventStream'
import { useAlerts } from './lib/alerts'
import { useTheme } from './lib/useTheme'
import {
  DEFAULT_CHART_SETTINGS,
  DEFAULT_TOGGLES,
  type ChartSettings,
  type ChartType,
  type Crosshair,
  type Drawing,
  type DrawToggles,
  type DrawTool,
  type IndicatorConfig,
} from './lib/chartConfig'
import type { ToolControlId } from './lib/drawToolRegistry'
import { Chart } from './components/Chart'
import { DrawStyleBar } from './components/tv/DrawStyleBar'
import { TopToolbar } from './components/tv/TopToolbar'
import { ToolRail } from './components/tv/ToolRail'
import { Tabs } from './components/tv/Tabs'
import { SymbolSearch } from './components/tv/SymbolSearch'
import { IndicatorMenu } from './components/tv/IndicatorMenu'
import { ChartLegend } from './components/tv/ChartLegend'
import { RangeBar, rangeToFrom, type Range } from './components/tv/RangeBar'
import { RightRail } from './components/tv/RightRail'
import { ReplayBar } from './components/tv/ReplayBar'
import { ChartSettingsModal } from './components/tv/ChartSettingsModal'
import { CommandPalette } from './components/tv/CommandPalette'
import { SettingsModal } from './components/SettingsModal'
import { ChartPane } from './components/ChartPane'
import { panelsForSlot, type PanelContext } from './lib/panelRegistry'
import { defaultParams, indicatorById } from './lib/indicatorRegistry'
import type { CommandContext } from './lib/commandRegistry'
import {
  bootLayoutDoc,
  deleteLayoutDoc,
  fitPanes,
  getLayoutDoc,
  layoutById,
  listLayoutDocs,
  saveLayoutDoc,
  type LayoutDoc,
  type LayoutId,
  type PaneState,
} from './lib/layouts'
import type { Timeframe, Venue } from './types'
import { emit as emitAppEvent } from './lib/appEvents'
import { exportLayoutDoc, importLayoutDoc } from './lib/layoutIO'
import { listenNativeMenu, type NativeMenuHandlers } from './lib/nativeMenu'
import { checkForUpdates } from './lib/updater'

const WATCH_KEY = 'quant.watchlist'
const DEFAULT_WATCH = ['BTC-USD', 'ETH-USD', 'SOL-USD']

function loadWatch(): string[] {
  try {
    const raw = localStorage.getItem(WATCH_KEY)
    if (!raw) return [...DEFAULT_WATCH]
    const parsed = JSON.parse(raw)
    // Guard the shape: a non-array (a prior bug, or a hand-edited value) would
    // otherwise reach `watch.map`/`.includes` and throw across the whole app.
    return Array.isArray(parsed) ? (parsed as string[]) : [...DEFAULT_WATCH]
  } catch {
    return [...DEFAULT_WATCH]
  }
}

// Drawings persist per symbol so switching symbols swaps the on-chart set (the
// local stand-in for TradingView's `charts-storage` service — see Phase 4).
const DRAW_KEY = 'quant.drawings'

function loadDrawings(): Record<string, Drawing[]> {
  try {
    const parsed = JSON.parse(localStorage.getItem(DRAW_KEY) ?? '{}')
    return parsed && typeof parsed === 'object' ? (parsed as Record<string, Drawing[]>) : {}
  } catch {
    return {}
  }
}

// Restore the last-used layout document (grid + panes + active slot; named,
// versioned — see lib/layouts.ts). The active pane's editable state also seeds
// the App-level chart vars below, so a reload comes back to the same charts.
// The grid id is resolved through the registry (unknown ids fall back) and the
// pane list is fit to the resolved grid's cell count, so a legacy/hand-edited
// doc can't render N panes into an M-cell template.
function bootLayout(): { doc: LayoutDoc; active: PaneState } {
  const raw = bootLayoutDoc(loadWatch()[0] ?? 'BTC-USD', 'coinbase')
  const grid = layoutById(raw.grid)
  const panes = fitPanes(raw.panes, grid.cells)
  const ai = raw.activeIndex >= 0 && raw.activeIndex < panes.length ? raw.activeIndex : 0
  return { doc: { ...raw, grid: grid.id, panes, activeIndex: ai }, active: panes[ai] }
}

export default function App() {
  const boot = bootLayout()
  const auth = useAuth()
  const { connection } = auth
  const [modal, setModal] = useState<
    'settings' | 'search' | 'indicators' | 'command' | 'chartSettings' | null
  >(null)

  const [watch, setWatch] = useState<string[]>(loadWatch)
  // The App-level chart vars ARE the active pane's editable state; secondary
  // panes live in `panes` and are rendered by ChartPane. On activating another
  // pane, these swap (see activatePane).
  const [layout, setLayout] = useState<LayoutId>(boot.doc.grid)
  const [panes, setPanes] = useState<PaneState[]>(boot.doc.panes)
  const [activeIndex, setActiveIndex] = useState(boot.doc.activeIndex)
  // Which named layout document the workspace is (auto)saving into.
  const [layoutDoc, setLayoutDoc] = useState<{ id: string; name: string }>({
    id: boot.doc.id,
    name: boot.doc.name,
  })
  const [symbol, setSymbol] = useState(boot.active.symbol)
  const [timeframe, setTimeframe] = useState<Timeframe>(boot.active.timeframe)
  const [venue, setVenue] = useState<Venue>(boot.active.venue)
  const [chartType, setChartType] = useState<ChartType>(boot.active.chartType)
  const [indicators, setIndicators] = useState<IndicatorConfig>(boot.active.indicators)
  const [tool, setTool] = useState<DrawTool>('cursor')
  const [selectedDrawing, setSelectedDrawing] = useState<string | null>(null)
  const [drawings, setDrawings] = useState<Record<string, Drawing[]>>(loadDrawings)
  const [toggles, setToggles] = useState<DrawToggles>(DEFAULT_TOGGLES)
  const [chartSettings, setChartSettings] = useState<ChartSettings>(() => {
    try {
      return { ...DEFAULT_CHART_SETTINGS, ...JSON.parse(localStorage.getItem('quant.chartSettings') ?? '{}') }
    } catch {
      return DEFAULT_CHART_SETTINGS
    }
  })
  const [hover, setHover] = useState<Crosshair>()
  const [range, setRange] = useState<Range>(boot.active.range)
  const [rightTab, setRightTab] = useState('watch')
  // Recompute the lower bound only when the range changes (stamps "now" then).
  const from = useMemo(() => rangeToFrom(range), [range])

  // Foundation emissions on the app event bus (lib/appEvents). Consumers —
  // link groups, detached windows — arrive with their milestones; this seeds
  // the seam and the cross-window transport. Broadcast-flagged types also
  // reach other windows over the BroadcastChannel.
  useEffect(() => emitAppEvent('symbol-changed', { symbol }), [symbol])
  useEffect(() => emitAppEvent('interval-changed', { timeframe }), [timeframe])
  useEffect(() => emitAppEvent('layout-changed', { docId: layoutDoc.id }), [layoutDoc.id])
  const [bottomOpen, setBottomOpen] = useState(true)
  // Bar replay: a cursor into the loaded bars. null = off. When on, the chart
  // and legend see only bars up to `i`, and `playing` advances it on a timer.
  const [replay, setReplay] = useState<{ i: number; playing: boolean; speed: number } | null>(null)
  // `replay.i` is a raw index into the CURRENT symbol/timeframe/venue/range's
  // `allBars` — it was only reset on pane/layout switches, not on a plain
  // symbol/timeframe/venue/range change from the toolbar/watchlist/command
  // palette/range bar. Switching series mid-replay left the cursor pointing
  // into whatever `allBars` became for the new series (silently showing an
  // arbitrary stale-index prefix, not a crash, but definitely not "replay").
  // Every direct setter for those four is replaced below with a wrapper that
  // also drops replay — `loadPane`'s own internal calls stay raw since its
  // callers (activatePane/openLayoutDoc/importLayoutIntoWorkspace) already
  // reset replay themselves before calling it.
  const changeSymbol = (s: string) => {
    setReplay(null)
    setSymbol(s)
  }
  const changeTimeframe = (t: Timeframe) => {
    setReplay(null)
    setTimeframe(t)
  }
  const changeVenue = (v: Venue) => {
    setReplay(null)
    setVenue(v)
  }
  const changeRange = (r: Range) => {
    setReplay(null)
    setRange(r)
  }
  // Go-to-date target (unix seconds); the chart scrolls to it when it changes.
  const [goToTime, setGoToTime] = useState<number | null>(null)
  const goToDate = (d: string) => setGoToTime(Math.floor(new Date(`${d}T00:00:00Z`).getTime() / 1000))

  // Snapshot (F1): the Chart fills this with a chart+overlay composite fn.
  const screenshotRef = useRef<(() => HTMLCanvasElement | null) | null>(null)
  const takeSnapshot = () => {
    const canvas = screenshotRef.current?.()
    if (!canvas) return
    canvas.toBlob((blob) => {
      if (!blob) return
      const url = URL.createObjectURL(blob)
      const a = document.createElement('a')
      a.href = url
      const stamp = new Date().toISOString().slice(0, 19).replaceAll(':', '-')
      a.download = `${symbol}-${timeframe}-${stamp}.png`
      a.click()
      URL.revokeObjectURL(url)
    }, 'image/png')
  }

  // The active pane's editable state, packed from the App-level chart vars.
  const activePane = (): PaneState => ({
    ...panes[activeIndex],
    symbol,
    timeframe,
    venue,
    chartType,
    indicators,
    range,
  })
  // Load a pane's state into the App-level chart vars (making it active).
  const loadPane = (p: PaneState) => {
    setSymbol(p.symbol)
    setTimeframe(p.timeframe)
    setVenue(p.venue)
    setChartType(p.chartType)
    setIndicators(p.indicators)
    setRange(p.range)
  }
  // Click a grid pane → snapshot the current active pane, make the clicked one
  // active, and load its state into the toolbar-driven vars.
  const activatePane = (k: number) => {
    if (k === activeIndex) return
    const snap = activePane()
    setPanes((ps) => ps.map((p, i) => (i === activeIndex ? snap : p)))
    setActiveIndex(k)
    loadPane(panes[k])
    setReplay(null)
  }
  // Switch the grid layout, growing/shrinking the pane list to fit.
  const changeLayout = (id: LayoutId) => {
    const cells = layoutById(id).cells
    const base = panes.map((p, i) => (i === activeIndex ? activePane() : p))
    const fitted = fitPanes(base, cells)
    setPanes(fitted)
    setLayout(id)
    if (activeIndex >= cells) {
      setActiveIndex(0)
      loadPane(fitted[0])
    }
  }

  const theme = useTheme()
  const client = useMemo(() => new QuantClient(connection), [connection])

  useEffect(() => {
    localStorage.setItem(WATCH_KEY, JSON.stringify(watch))
  }, [watch])

  useEffect(() => {
    localStorage.setItem(DRAW_KEY, JSON.stringify(drawings))
  }, [drawings])

  useEffect(() => {
    localStorage.setItem('quant.chartSettings', JSON.stringify(chartSettings))
  }, [chartSettings])

  // The current workspace folded into a persistable snapshot.
  const workspaceSnap = () =>
    panes.map((p, i) =>
      i === activeIndex
        ? { ...p, symbol, timeframe, venue, chartType, indicators, range }
        : p,
    )

  // Autosave the workspace into its named layout document (grid + panes, with
  // the active pane's live vars folded in) so a reload restores the same
  // charts. Debounced (TV's auto_save_delay): rapid interactions coalesce into
  // one serialize+write instead of hitting localStorage on every state change.
  // The skip is CONTENT-based, not first-run-based: a save whose body equals
  // the last persisted body is a no-op. That keeps boot write-free (the boot
  // doc seeds the baseline) — including under StrictMode, whose double-mount
  // defeated a first-run ref guard — and stops updatedAt re-stamps when
  // nothing changed.
  const currentDocBody = () => ({
    id: layoutDoc.id,
    name: layoutDoc.name,
    grid: layout,
    activeIndex,
    panes: workspaceSnap(),
  })
  const lastSavedRef = useRef(
    JSON.stringify({
      id: boot.doc.id,
      name: boot.doc.name,
      grid: boot.doc.grid,
      activeIndex: boot.doc.activeIndex,
      panes: boot.doc.panes,
    }),
  )
  const persistDoc = (body: ReturnType<typeof currentDocBody>) => {
    lastSavedRef.current = JSON.stringify(body)
    saveLayoutDoc(body)
  }
  useEffect(() => {
    const t = setTimeout(() => {
      const body = currentDocBody()
      if (JSON.stringify(body) === lastSavedRef.current) return
      persistDoc(body)
    }, 500)
    return () => clearTimeout(t)
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [layoutDoc, layout, activeIndex, panes, symbol, timeframe, venue, chartType, indicators, range])

  // Open a saved layout document: flush the outgoing workspace first (the
  // debounced autosave's pending tail would otherwise be cancelled — up to
  // 500ms of edits silently lost), then swap to the target.
  const openLayoutDoc = (id: string) => {
    if (id === layoutDoc.id) return
    const doc = getLayoutDoc(id)
    if (!doc) return
    const outgoing = currentDocBody()
    if (JSON.stringify(outgoing) !== lastSavedRef.current) persistDoc(outgoing)
    const grid = layoutById(doc.grid)
    const fitted = fitPanes(doc.panes, grid.cells)
    const ai = doc.activeIndex >= 0 && doc.activeIndex < fitted.length ? doc.activeIndex : 0
    setLayout(grid.id)
    setPanes(fitted)
    setActiveIndex(ai)
    loadPane(fitted[ai])
    setLayoutDoc({ id: doc.id, name: doc.name })
    setReplay(null)
    // Baseline = the doc as loaded; the post-switch autosave skips unless the
    // user actually changes something.
    lastSavedRef.current = JSON.stringify({
      id: doc.id,
      name: doc.name,
      grid: grid.id,
      activeIndex: ai,
      panes: fitted,
    })
  }
  // Save the current workspace as a new named document (and switch into it).
  // Written immediately — not left to the debounce — so the new doc exists in
  // the store the moment the menu closes.
  const saveLayoutAs = (name: string) => {
    const trimmed = name.trim()
    if (!trimmed) return
    const id = crypto.randomUUID()
    persistDoc({ id, name: trimmed, grid: layout, activeIndex, panes: workspaceSnap() })
    setLayoutDoc({ id, name: trimmed })
  }
  // Rename the current document in place (the autosave effect persists it).
  const renameLayout = (name: string) => {
    const trimmed = name.trim()
    if (trimmed) setLayoutDoc((d) => ({ ...d, name: trimmed }))
  }
  // Delete a saved document (the menu disables deleting the open one).
  const removeLayoutDoc = (id: string) => {
    if (id !== layoutDoc.id) deleteLayoutDoc(id)
  }

  // Export the open document to a standalone .json file (native save dialog
  // in the Tauri build, a browser download otherwise) — the live in-memory
  // workspace, not whatever is last-flushed to storage, so a mid-edit export
  // never misses the debounced autosave's pending tail.
  const exportCurrentLayout = () => {
    void exportLayoutDoc({ ...currentDocBody(), v: 1, updatedAt: new Date().toISOString() })
  }
  // Import a document from a .json file and switch the workspace into it — the
  // same "flush outgoing, then load" sequence as openLayoutDoc, but for a doc
  // that isn't already in the store. A fresh id sidesteps colliding with any
  // existing saved doc, and a taken name is disambiguated rather than merged.
  const importLayoutIntoWorkspace = async () => {
    const doc = await importLayoutDoc()
    if (!doc) return
    const outgoing = currentDocBody()
    if (JSON.stringify(outgoing) !== lastSavedRef.current) persistDoc(outgoing)
    const id = crypto.randomUUID()
    const existingNames = new Set(listLayoutDocs().map((d) => d.name))
    const name = existingNames.has(doc.name) ? `${doc.name} (imported)` : doc.name
    const grid = layoutById(doc.grid)
    const fitted = fitPanes(doc.panes, grid.cells)
    const ai = doc.activeIndex >= 0 && doc.activeIndex < fitted.length ? doc.activeIndex : 0
    persistDoc({ id, name, grid: grid.id, activeIndex: ai, panes: fitted })
    setLayout(grid.id)
    setPanes(fitted)
    setActiveIndex(ai)
    loadPane(fitted[ai])
    setLayoutDoc({ id, name })
    setReplay(null)
  }
  // Native Help → Check for Updates: informational only (the install action
  // lives in Settings → About, a deliberate click). Only ever invoked via the
  // native menu bridge, which is itself a no-op outside the Tauri build.
  const checkUpdatesFromMenu = async () => {
    const result = await checkForUpdates()
    const { message } = await import('@tauri-apps/plugin-dialog')
    if (result.status === 'up-to-date') await message('Quant Terminal is up to date.', { title: 'Check for Updates' })
    else if (result.status === 'error')
      await message(
        `Update check failed: ${result.message}\n(if updates aren't set up yet, see docs/desktop-updater-setup.md)`,
        { title: 'Check for Updates', kind: 'error' },
      )
    else if (result.status === 'available')
      await message(`Update ${result.version} is available — open Settings → About to install.`, {
        title: 'Update available',
      })
  }

  // Native menu handlers go stale if captured once at mount, since the
  // subscription below only registers a single time; forwarding through a
  // ref (updated every render, same pattern as alertsRef/drawingsRef) keeps
  // the callbacks live without re-subscribing on every keystroke.
  const nativeMenuHandlersRef = useRef<NativeMenuHandlers>({
    onExportLayout: exportCurrentLayout,
    onImportLayout: () => void importLayoutIntoWorkspace(),
    onCheckUpdates: () => void checkUpdatesFromMenu(),
  })
  nativeMenuHandlersRef.current = {
    onExportLayout: exportCurrentLayout,
    onImportLayout: () => void importLayoutIntoWorkspace(),
    onCheckUpdates: () => void checkUpdatesFromMenu(),
  }
  useEffect(
    () =>
      listenNativeMenu({
        onExportLayout: () => nativeMenuHandlersRef.current.onExportLayout(),
        onImportLayout: () => nativeMenuHandlersRef.current.onImportLayout(),
        onCheckUpdates: () => nativeMenuHandlersRef.current.onCheckUpdates(),
      }),
    [],
  )

  // Undo/redo history for drawings — snapshots of the whole per-symbol map.
  // Kept in refs so undo/redo are stable and don't re-subscribe the hotkey.
  const drawingsRef = useRef(drawings)
  drawingsRef.current = drawings
  const pastRef = useRef<Record<string, Drawing[]>[]>([])
  const futureRef = useRef<Record<string, Drawing[]>[]>([])

  const commitDrawings = (next: Record<string, Drawing[]>) => {
    pastRef.current.push(drawingsRef.current)
    if (pastRef.current.length > 100) pastRef.current.shift()
    futureRef.current = []
    setDrawings(next)
  }
  const undoDrawing = () => {
    const prev = pastRef.current.pop()
    if (prev === undefined) return
    futureRef.current.push(drawingsRef.current)
    setDrawings(prev)
  }
  const redoDrawing = () => {
    const next = futureRef.current.pop()
    if (next === undefined) return
    pastRef.current.push(drawingsRef.current)
    setDrawings(next)
  }

  // Latest undo/redo behind refs so the hotkey subscribes once but calls current.
  const undoDirtyRef = useRef(undoDrawing)
  undoDirtyRef.current = undoDrawing
  const redoDirtyRef = useRef(redoDrawing)
  redoDirtyRef.current = redoDrawing

  // Cmd/Ctrl+Z undo, +Shift redo (ignored while typing in a field).
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (!(e.metaKey || e.ctrlKey) || e.key.toLowerCase() !== 'z') return
      const t = e.target as HTMLElement | null
      if (t && (t.tagName === 'INPUT' || t.tagName === 'TEXTAREA' || t.isContentEditable)) return
      e.preventDefault()
      if (e.shiftKey) redoDirtyRef.current()
      else undoDirtyRef.current()
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [])

  // The drawing set for the active symbol, and a setter that updates just it
  // (routed through the history so every change is undoable).
  const symDrawings = drawings[symbol] ?? []
  const setSymDrawings = (d: Drawing[]) => commitDrawings({ ...drawingsRef.current, [symbol]: d })

  // The selected drawing (if any) and helpers for the floating style bar.
  // A selection made before "lock all" was toggled survives the toggle (only
  // NEW selections are blocked, in Chart.tsx), so every mutation path below
  // must also check `toggles.locked` — otherwise the still-visible style bar
  // and keyboard delete could restyle/remove a drawing the user just locked.
  const selDrawing = symDrawings.find((d) => d.id === selectedDrawing) ?? null
  const patchDrawing = (patch: Partial<Drawing>) => {
    if (toggles.locked) return
    setSymDrawings(symDrawings.map((d) => (d.id === selectedDrawing ? { ...d, ...patch } : d)))
  }
  // Continuous edits (the native color picker fires onChange per drag step):
  // ONE undo snapshot per gesture, pushed lazily on the FIRST live change —
  // not on pointerdown, which would add a no-op history entry every time the
  // picker is opened and dismissed unchanged. Without the single-snapshot
  // model a drag flooded the 100-entry history and evicted real history.
  const gestureArmedRef = useRef(false)
  const beginDrawingEdit = () => {
    gestureArmedRef.current = true
  }
  const patchDrawingLive = (patch: Partial<Drawing>) => {
    if (toggles.locked) return
    if (gestureArmedRef.current) {
      gestureArmedRef.current = false
      pastRef.current.push(drawingsRef.current)
      if (pastRef.current.length > 100) pastRef.current.shift()
      futureRef.current = []
    }
    setDrawings((m) => ({
      ...m,
      [symbol]: (m[symbol] ?? []).map((d) => (d.id === selectedDrawing ? { ...d, ...patch } : d)),
    }))
  }
  // Selection belongs to one symbol's drawing set — switching symbols must
  // drop it, or returning to the old symbol resurrects a stale style bar.
  useEffect(() => setSelectedDrawing(null), [symbol])
  // `hover` only updates when the mouse moves over the chart (Chart.tsx's
  // crosshair handler) — switching symbol/timeframe/venue via the watchlist,
  // search modal, or command palette (none of which move the mouse) left the
  // OLD series' OHLC frozen in the legend, labeled with the NEW symbol's name,
  // until the next mouse move happened to re-fire the crosshair event.
  useEffect(() => setHover(undefined), [symbol, timeframe, venue])
  const deleteSelected = () => {
    if (toggles.locked) return
    setSymDrawings(symDrawings.filter((d) => d.id !== selectedDrawing))
    setSelectedDrawing(null)
  }

  // Left-rail control strip: `remove` clears the current symbol's drawings;
  // everything else flips a sticky toggle. Locking drops the current
  // selection too — with it cleared, the floating style bar (which only
  // renders while something is selected) disappears rather than sitting
  // there inert, which was confusing on its own even once its buttons
  // stopped doing anything.
  const onToggle = (id: ToolControlId) => {
    if (id === 'remove') setSymDrawings([])
    else {
      setToggles((t) => {
        const next = { ...t, [id]: !t[id as keyof DrawToggles] }
        if (id === 'locked' && next.locked) setSelectedDrawing(null)
        return next
      })
    }
  }

  // Add a fresh indicator instance (shared by the menu and the command palette).
  const addIndicator = (defId: string) => {
    const def = indicatorById(defId)
    if (!def) return
    setIndicators((cfg) => ({
      ...cfg,
      items: [...cfg.items, { instanceId: crypto.randomUUID(), defId, params: defaultParams(def) }],
    }))
  }

  // Cmd/Ctrl+K opens the command palette from anywhere.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 'k') {
        e.preventDefault()
        setModal('command')
      }
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [])

  const saveConn = (c: Connection) => {
    void auth.login(c)
  }

  const bars = usePolling(() => client.bars(symbol, timeframe, venue, from), 15_000, [
    connection.baseUrl,
    symbol,
    timeframe,
    venue,
    from,
  ])
  const quotes = useQuotes(client, watch, venue)
  const alerts = useAlerts()
  const account = usePolling(() => client.account(), 10_000, [connection.baseUrl, connection.token])
  const bots = usePolling(() => client.bots(), 10_000, [connection.baseUrl, connection.token])
  const runs = usePolling(() => client.runs(), 30_000, [connection.baseUrl])
  const jobs = usePolling(() => client.jobs(), 15_000, [connection.baseUrl, connection.token])
  const health = usePolling(() => client.health(), 20_000, [connection.baseUrl])

  // Live-run pings: refetch runs (and jobs, which a run drives) the instant the
  // server rewrites a run artifact, so a live session updates without waiting for
  // the 30s poll. Polling stays as the fallback if the stream can't connect.
  useEventStream(connection.baseUrl, () => {
    runs.refresh()
    jobs.refresh()
  })

  // Evaluate price alerts against every price we currently know: the active
  // symbol's latest bar close plus each watchlist quote. Crossings fire once.
  const alertPrices = useMemo(() => {
    const prices: Record<string, number> = {}
    for (const [sym, q] of Object.entries(quotes)) if (q.last != null) prices[sym] = q.last
    const last = bars.data?.bars.at(-1)
    if (last) prices[symbol] = last.close
    return prices
  }, [quotes, bars.data, symbol])
  // `alerts` is a fresh object each render, but `evaluate` is a stable callback —
  // depend on it directly so this runs only when prices change, not every render
  // (which would repeatedly clobber the alert baseline).
  const { evaluate: evaluateAlerts } = alerts
  useEffect(() => {
    evaluateAlerts(alertPrices)
  }, [alertPrices, evaluateAlerts])

  const addSymbol = (s: string) => {
    setWatch((w) => (w.includes(s) ? w : [...w, s]))
    changeSymbol(s)
  }
  const removeSymbol = (s: string) => setWatch((w) => w.filter((x) => x !== s))

  const refreshAll = () => {
    bars.refresh()
    account.refresh()
    bots.refresh()
    runs.refresh()
    jobs.refresh()
    health.refresh()
  }

  const connected = health.error ? false : health.data !== undefined ? true : undefined

  // Shared bag handed to every registered panel (see panelRegistry). Rebuilt
  // each render — cheap, and keeps panels reading live poll state.
  const panelCtx: PanelContext = {
    client,
    symbol,
    timeframe,
    venue,
    watch,
    quotes,
    hover,
    indicators,
    setIndicators,
    drawings: symDrawings,
    setDrawings: setSymDrawings,
    selectedDrawing,
    onSelectDrawing: setSelectedDrawing,
    bars,
    account,
    bots,
    runs,
    jobs,
    alerts,
    onSelectSymbol: changeSymbol,
    onAddSymbol: addSymbol,
    onRemoveSymbol: removeSymbol,
    refreshAll,
  }

  // Command-palette actions (Cmd/Ctrl+K). Built from the same setters the
  // toolbar uses; the command list itself comes from commandRegistry.
  const cmdCtx: CommandContext = {
    symbols: watch,
    onSymbol: changeSymbol,
    onTimeframe: (t) => changeTimeframe(t as Timeframe),
    onChartType: (id) => setChartType(id as ChartType),
    onAddIndicator: addIndicator,
    onTool: (id) => setTool(id as DrawTool),
    openSearch: () => setModal('search'),
    openIndicators: () => setModal('indicators'),
    openSettings: () => setModal('settings'),
    snapshot: takeSnapshot,
    fullscreen: () => void toggleFullscreen(),
  }

  // Replay: the chart and legend see only bars up to the cursor while active.
  // Memoized so consumers (Chart, legend, DataWindow) keep a stable identity
  // between polls — a fresh array every render re-ran their memos for nothing.
  const allBars = useMemo(() => bars.data?.bars ?? [], [bars.data])
  const shownBars = useMemo(
    () => (replay ? allBars.slice(0, replay.i + 1) : allBars),
    [allBars, replay],
  )
  const shownData = useMemo(
    () => (replay && bars.data ? { ...bars.data, bars: shownBars } : bars.data),
    [bars.data, replay, shownBars],
  )

  const toggleReplay = () => {
    if (replay) setReplay(null)
    else if (allBars.length >= 5)
      setReplay({ i: Math.max(0, Math.floor(allBars.length * 0.7)), playing: false, speed: 1 })
  }
  const stepReplay = (d: number) =>
    setReplay((r) =>
      r ? { ...r, i: Math.min(allBars.length - 1, Math.max(0, r.i + d)), playing: false } : r,
    )

  // Advance the replay cursor on a timer while playing; stop at the last bar.
  useEffect(() => {
    if (!replay?.playing) return
    const id = setInterval(() => {
      setReplay((r) => {
        if (!r) return r
        if (r.i >= allBars.length - 1) return { ...r, playing: false }
        return { ...r, i: r.i + 1 }
      })
    }, 700 / replay.speed)
    return () => clearInterval(id)
  }, [replay?.playing, replay?.speed, allBars.length])

  return (
    <div className="tv-app">
      <TopToolbar
        symbol={symbol}
        onOpenSearch={() => setModal('search')}
        timeframe={timeframe}
        onTimeframe={changeTimeframe}
        venue={venue}
        onVenue={changeVenue}
        chartType={chartType}
        onChartType={setChartType}
        onOpenIndicators={() => setModal('indicators')}
        onOpenSettings={() => setModal('settings')}
        onRefresh={refreshAll}
        connected={connected}
        replayActive={!!replay}
        onToggleReplay={toggleReplay}
        layout={layout}
        onLayout={changeLayout}
        layoutDocId={layoutDoc.id}
        layoutDocName={layoutDoc.name}
        onOpenLayoutDoc={openLayoutDoc}
        onSaveLayoutAs={saveLayoutAs}
        onRenameLayout={renameLayout}
        onDeleteLayoutDoc={removeLayoutDoc}
        onExportLayout={exportCurrentLayout}
        onImportLayout={() => void importLayoutIntoWorkspace()}
        onSnapshot={takeSnapshot}
        onFullscreen={() => void toggleFullscreen()}
      />

      <div className="tv-body">
        <ToolRail tool={tool} onTool={setTool} toggles={toggles} onToggle={onToggle} />

        <div className="tv-center">
          <div
            className="chart-grid"
            style={{
              gridTemplateColumns: layoutById(layout).cols,
              gridTemplateRows: layoutById(layout).rows,
            }}
          >
            {panes.map((p, k) =>
              k === activeIndex ? (
                <div key={p.id} className="pane active tv-chart-area">
                  <ChartLegend
                    symbol={symbol}
                    timeframe={timeframe}
                    venue={venue}
                    data={shownData}
                    hover={hover}
                  />
                  {bars.error && <div className="chart-err-banner">{bars.error.message}</div>}
                  <Chart
                    bars={shownBars}
                    chartType={chartType}
                    indicators={indicators}
                    tool={tool}
                    onToolChange={setTool}
                    drawings={symDrawings}
                    onDrawings={setSymDrawings}
                    toggles={toggles}
                    settings={chartSettings}
                    palette={theme.palette}
                    onCrosshair={setHover}
                    onSelect={setSelectedDrawing}
                    onOpenChartSettings={() => setModal('chartSettings')}
                    onCreateAlert={(price) => {
                      // Round to the chart's display precision — the context
                      // menu shows a formatted price, so the stored alert
                      // must match what the user was offered.
                      const f = 10 ** (chartSettings.precision ?? 2)
                      const p = Math.round(price * f) / f
                      const last = shownBars.at(-1)?.close
                      alerts.add(symbol, p, last != null && p < last ? 'below' : 'above')
                      setRightTab('alerts')
                    }}
                    goToTime={goToTime}
                    seriesKey={`${venue}:${symbol}:${timeframe}`}
                    screenshotRef={screenshotRef}
                  />
                  {selDrawing && (
                    <DrawStyleBar
                      drawing={selDrawing}
                      onChange={patchDrawing}
                      onChangeLive={patchDrawingLive}
                      onBeginEdit={beginDrawingEdit}
                      onDelete={deleteSelected}
                      onClose={() => setSelectedDrawing(null)}
                    />
                  )}
                  {replay && (
                    <ReplayBar
                      index={replay.i}
                      total={allBars.length}
                      playing={replay.playing}
                      speed={replay.speed}
                      onPlayPause={() => setReplay((r) => (r ? { ...r, playing: !r.playing } : r))}
                      onStep={stepReplay}
                      onSpeed={(s) => setReplay((r) => (r ? { ...r, speed: s } : r))}
                      onExit={() => setReplay(null)}
                    />
                  )}
                </div>
              ) : (
                <ChartPane
                  key={p.id}
                  pane={p}
                  active={false}
                  client={client}
                  palette={theme.palette}
                  tool={tool}
                  onToolChange={setTool}
                  toggles={toggles}
                  settings={chartSettings}
                  drawings={drawings[p.symbol] ?? []}
                  onDrawings={(d) => commitDrawings({ ...drawingsRef.current, [p.symbol]: d })}
                  onActivate={() => activatePane(k)}
                  onOpenChartSettings={() => setModal('chartSettings')}
                  onCreateAlert={(price, condition) => {
                    alerts.add(p.symbol, price, condition)
                    setRightTab('alerts')
                  }}
                />
              ),
            )}
          </div>

          <RangeBar range={range} onRange={changeRange} onGoToDate={goToDate} />

          <div className={`tv-bottom ${bottomOpen ? '' : 'collapsed'}`}>
            <div className="bottom-bar">
              <button className="collapse-btn" onClick={() => setBottomOpen((v) => !v)}>
                {bottomOpen ? '▾' : '▴'}
              </button>
            </div>
            {bottomOpen && <Tabs className="bottom-tabs" tabs={panelsForSlot('bottom', panelCtx)} />}
          </div>
        </div>

        <aside className="tv-right">
          <Tabs active={rightTab} onActive={setRightTab} tabs={panelsForSlot('right', panelCtx)} />
        </aside>

        <RightRail active={rightTab} onSelect={setRightTab} />
      </div>

      {modal === 'search' && (
        <SymbolSearch
          recent={watch}
          onPick={(s) => {
            addSymbol(s)
            setModal(null)
          }}
          onClose={() => setModal(null)}
        />
      )}
      {modal === 'indicators' && (
        <IndicatorMenu
          indicators={indicators}
          onChange={setIndicators}
          onClose={() => setModal(null)}
        />
      )}
      {modal === 'settings' && (
        <SettingsModal
          connection={connection}
          onSave={saveConn}
          theme={theme}
          onClose={() => setModal(null)}
          authStatus={auth.status}
          authError={auth.error}
          onLogout={auth.logout}
          onReset={auth.reset}
        />
      )}
      {modal === 'command' && <CommandPalette ctx={cmdCtx} onClose={() => setModal(null)} />}
      {modal === 'chartSettings' && (
        <ChartSettingsModal
          settings={chartSettings}
          onChange={setChartSettings}
          onClose={() => setModal(null)}
        />
      )}
    </div>
  )
}
