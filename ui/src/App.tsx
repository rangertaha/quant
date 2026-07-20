import { useEffect, useMemo, useState } from 'react'
import './App.css'
import { QuantClient } from './lib/api'
import { loadConnection, saveConnection, type Connection } from './lib/settings'
import { usePolling } from './lib/usePolling'
import { useQuotes } from './lib/useQuotes'
import { useEventStream } from './lib/useEventStream'
import { useAlerts } from './lib/alerts'
import { useTheme } from './lib/useTheme'
import {
  DEFAULT_INDICATORS,
  type ChartType,
  type Crosshair,
  type DrawTool,
  type IndicatorConfig,
} from './lib/chartConfig'
import { Chart } from './components/Chart'
import { TopToolbar } from './components/tv/TopToolbar'
import { ToolRail } from './components/tv/ToolRail'
import { Tabs } from './components/tv/Tabs'
import { SymbolSearch } from './components/tv/SymbolSearch'
import { IndicatorMenu } from './components/tv/IndicatorMenu'
import { ChartLegend } from './components/tv/ChartLegend'
import { RangeBar, rangeToFrom, type Range } from './components/tv/RangeBar'
import { RightRail } from './components/tv/RightRail'
import { SettingsModal } from './components/SettingsModal'
import { panelsForSlot, type PanelContext } from './lib/panelRegistry'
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

export default function App() {
  const [connection, setConnection] = useState<Connection>(loadConnection)
  const [modal, setModal] = useState<'settings' | 'search' | 'indicators' | null>(null)

  const [watch, setWatch] = useState<string[]>(loadWatch)
  const [symbol, setSymbol] = useState(watch[0] ?? 'BTC-USD')
  const [timeframe, setTimeframe] = useState<Timeframe>('1h')
  const [venue, setVenue] = useState<Venue>('coinbase')
  const [chartType, setChartType] = useState<ChartType>('candles')
  const [indicators, setIndicators] = useState<IndicatorConfig>(DEFAULT_INDICATORS)
  const [tool, setTool] = useState<DrawTool>('cursor')
  const [hover, setHover] = useState<Crosshair>()
  const [range, setRange] = useState<Range>('All')
  const [rightTab, setRightTab] = useState('watch')
  // Recompute the lower bound only when the range changes (stamps "now" then).
  const from = useMemo(() => rangeToFrom(range), [range])
  const [bottomOpen, setBottomOpen] = useState(true)

  const theme = useTheme()
  const client = useMemo(() => new QuantClient(connection), [connection])

  useEffect(() => {
    localStorage.setItem(WATCH_KEY, JSON.stringify(watch))
  }, [watch])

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
      />

      <div className="tv-body">
        <ToolRail tool={tool} onTool={setTool} />

        <div className="tv-center">
          <div className="tv-chart-area">
            <ChartLegend
              symbol={symbol}
              timeframe={timeframe}
              venue={venue}
              data={bars.data}
              hover={hover}
            />
            {bars.error && <div className="chart-err-banner">{bars.error.message}</div>}
            <Chart
              bars={bars.data?.bars ?? []}
              chartType={chartType}
              indicators={indicators}
              tool={tool}
              palette={theme.palette}
              onCrosshair={setHover}
            />
          </div>

          <RangeBar range={range} onRange={setRange} />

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
    </div>
  )
}
