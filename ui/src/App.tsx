import { useEffect, useMemo, useState } from 'react'
import './App.css'
import { QuantClient } from './lib/api'
import { loadConnection, saveConnection, type Connection } from './lib/settings'
import { usePolling } from './lib/usePolling'
import { useQuotes } from './lib/useQuotes'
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
import { DetailsPanel } from './components/tv/DetailsPanel'
import { ChartLegend } from './components/tv/ChartLegend'
import { RangeBar, rangeToFrom, type Range } from './components/tv/RangeBar'
import { Watchlist } from './components/Watchlist'
import { AccountPanel } from './components/AccountPanel'
import { OrderPanel } from './components/OrderPanel'
import { RunsPanel } from './components/RunsPanel'
import { JobsPanel } from './components/JobsPanel'
import { RhaiPanel } from './components/RhaiPanel'
import { SettingsModal } from './components/SettingsModal'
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
  const account = usePolling(() => client.account(), 10_000, [connection.baseUrl, connection.token])
  const bots = usePolling(() => client.bots(), 10_000, [connection.baseUrl, connection.token])
  const runs = usePolling(() => client.runs(), 30_000, [connection.baseUrl])
  const jobs = usePolling(() => client.jobs(), 15_000, [connection.baseUrl, connection.token])
  const health = usePolling(() => client.health(), 20_000, [connection.baseUrl])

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
            {bottomOpen && (
              <Tabs
                className="bottom-tabs"
                tabs={[
                  { key: 'runs', label: 'Runs', content: <RunsPanel runs={runs.data} error={runs.error} /> },
                  { key: 'jobs', label: 'Jobs', content: <JobsPanel jobs={jobs} /> },
                  { key: 'rhai', label: 'Rhai', content: <RhaiPanel client={client} bots={bots.data} /> },
                ]}
              />
            )}
          </div>
        </div>

        <aside className="tv-right">
          <Tabs
            tabs={[
              {
                key: 'watch',
                label: 'Watchlist',
                content: (
                  <Watchlist
                    symbols={watch}
                    active={symbol}
                    quotes={quotes}
                    onSelect={setSymbol}
                    onAdd={addSymbol}
                    onRemove={removeSymbol}
                  />
                ),
              },
              {
                key: 'details',
                label: 'Details',
                content: <DetailsPanel symbol={symbol} data={bars.data} hover={hover} />,
              },
              {
                key: 'bots',
                label: 'Bots',
                content: (
                  <div className="stacked">
                    <AccountPanel account={account.data} bots={bots.data} error={account.error} />
                    <OrderPanel client={client} bots={bots.data} onDone={refreshAll} />
                  </div>
                ),
              },
            ]}
          />
        </aside>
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
