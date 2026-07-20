import { useEffect, useMemo, useRef, useState } from 'react'
import './App.css'
import { QuantClient } from './lib/api'
import { loadConnection, saveConnection, type Connection } from './lib/settings'
import { usePolling } from './lib/usePolling'
import { useQuotes } from './lib/useQuotes'
import { useEventStream } from './lib/useEventStream'
import { useAlerts } from './lib/alerts'
import { useTheme } from './lib/useTheme'
import {
  DEFAULT_CHART_SETTINGS,
  DEFAULT_INDICATORS,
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
import { panelsForSlot, type PanelContext } from './lib/panelRegistry'
import { defaultParams, indicatorById } from './lib/indicatorRegistry'
import type { CommandContext } from './lib/commandRegistry'
import type { Timeframe, Venue } from './types'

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

export default function App() {
  const [connection, setConnection] = useState<Connection>(loadConnection)
  const [modal, setModal] = useState<
    'settings' | 'search' | 'indicators' | 'command' | 'chartSettings' | null
  >(null)

  const [watch, setWatch] = useState<string[]>(loadWatch)
  const [symbol, setSymbol] = useState(watch[0] ?? 'BTC-USD')
  const [timeframe, setTimeframe] = useState<Timeframe>('1h')
  const [venue, setVenue] = useState<Venue>('coinbase')
  const [chartType, setChartType] = useState<ChartType>('candles')
  const [indicators, setIndicators] = useState<IndicatorConfig>(DEFAULT_INDICATORS)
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
  const [range, setRange] = useState<Range>('All')
  const [rightTab, setRightTab] = useState('watch')
  // Recompute the lower bound only when the range changes (stamps "now" then).
  const from = useMemo(() => rangeToFrom(range), [range])
  const [bottomOpen, setBottomOpen] = useState(true)
  // Bar replay: a cursor into the loaded bars. null = off. When on, the chart
  // and legend see only bars up to `i`, and `playing` advances it on a timer.
  const [replay, setReplay] = useState<{ i: number; playing: boolean; speed: number } | null>(null)
  // Go-to-date target (unix seconds); the chart scrolls to it when it changes.
  const [goToTime, setGoToTime] = useState<number | null>(null)
  const goToDate = (d: string) => setGoToTime(Math.floor(new Date(`${d}T00:00:00Z`).getTime() / 1000))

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
  const selDrawing = symDrawings.find((d) => d.id === selectedDrawing) ?? null
  const patchDrawing = (patch: Partial<Drawing>) =>
    setSymDrawings(symDrawings.map((d) => (d.id === selectedDrawing ? { ...d, ...patch } : d)))
  const deleteSelected = () => {
    setSymDrawings(symDrawings.filter((d) => d.id !== selectedDrawing))
    setSelectedDrawing(null)
  }

  // Left-rail control strip: `remove` clears the current symbol's drawings;
  // everything else flips a sticky toggle.
  const onToggle = (id: ToolControlId) => {
    if (id === 'remove') setSymDrawings([])
    else setToggles((t) => ({ ...t, [id]: !t[id as keyof DrawToggles] }))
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
    saveConnection(c)
    setConnection(loadConnection())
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
  useEffect(() => {
    alerts.evaluate(alertPrices)
  }, [alertPrices, alerts])

  const addSymbol = (s: string) => {
    setWatch((w) => (w.includes(s) ? w : [...w, s]))
    setSymbol(s)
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
    bars,
    account,
    bots,
    runs,
    jobs,
    alerts,
    onSelectSymbol: setSymbol,
    onAddSymbol: addSymbol,
    onRemoveSymbol: removeSymbol,
    refreshAll,
  }

  // Command-palette actions (Cmd/Ctrl+K). Built from the same setters the
  // toolbar uses; the command list itself comes from commandRegistry.
  const cmdCtx: CommandContext = {
    symbols: watch,
    onSymbol: setSymbol,
    onTimeframe: (t) => setTimeframe(t as Timeframe),
    onChartType: (id) => setChartType(id as ChartType),
    onAddIndicator: addIndicator,
    onTool: (id) => setTool(id as DrawTool),
    openSearch: () => setModal('search'),
    openIndicators: () => setModal('indicators'),
    openSettings: () => setModal('settings'),
  }

  // Replay: the chart and legend see only bars up to the cursor while active.
  const allBars = bars.data?.bars ?? []
  const shownBars = replay ? allBars.slice(0, replay.i + 1) : allBars
  const shownData = replay && bars.data ? { ...bars.data, bars: shownBars } : bars.data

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
        onTimeframe={setTimeframe}
        venue={venue}
        onVenue={setVenue}
        chartType={chartType}
        onChartType={setChartType}
        onOpenIndicators={() => setModal('indicators')}
        onOpenSettings={() => setModal('settings')}
        onRefresh={refreshAll}
        connected={connected}
        replayActive={!!replay}
        onToggleReplay={toggleReplay}
      />

      <div className="tv-body">
        <ToolRail tool={tool} onTool={setTool} toggles={toggles} onToggle={onToggle} />

        <div className="tv-center">
          <div className="tv-chart-area">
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
                const last = shownBars.at(-1)?.close
                alerts.add(symbol, price, last != null && price < last ? 'below' : 'above')
                setRightTab('alerts')
              }}
              goToTime={goToTime}
            />
            {selDrawing && (
              <DrawStyleBar
                drawing={selDrawing}
                onChange={patchDrawing}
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

          <RangeBar range={range} onRange={setRange} onGoToDate={goToDate} />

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
