import { useEffect, useMemo, useState } from 'react'
import type { QuantClient } from '../lib/api'
import { usePolling } from '../lib/usePolling'
import type { PaneState } from '../lib/layouts'
import type { ChartSettings, Crosshair, Drawing, DrawToggles, DrawTool } from '../lib/chartConfig'
import type { Palette } from '../lib/themes'
import { Chart } from './Chart'
import { ChartLegend } from './tv/ChartLegend'
import { rangeToFrom } from './tv/RangeBar'

interface Props {
  pane: PaneState
  active: boolean
  client: QuantClient
  palette: Palette
  tool: DrawTool
  onToolChange: (t: DrawTool) => void
  toggles: DrawToggles
  settings: ChartSettings
  drawings: Drawing[]
  onDrawings: (d: Drawing[]) => void
  onActivate: () => void
  onOpenChartSettings: () => void
  onCreateAlert: (price: number, condition: 'above' | 'below') => void
}

// One chart pane in a multi-chart layout: it polls its own bars from its own
// symbol/timeframe/venue, and renders the shared Chart with the global tool /
// toggles / settings. Clicking anywhere in the pane makes it the active pane
// (which the top toolbar and side panels then drive).
export function ChartPane({
  pane,
  active,
  client,
  palette,
  tool,
  onToolChange,
  toggles,
  settings,
  drawings,
  onDrawings,
  onActivate,
  onOpenChartSettings,
  onCreateAlert,
}: Props) {
  const [hover, setHover] = useState<Crosshair>()
  // Same fix as App.tsx's active-pane hover: `hover` only updates on an actual
  // mouse move over this pane's chart, so an imported/switched layout doc or
  // a pane-level symbol change (F5 groundwork) would otherwise leave the
  // legend showing the OLD symbol's OHLC under the new symbol's name.
  useEffect(() => setHover(undefined), [pane.symbol, pane.timeframe, pane.venue])
  const from = useMemo(() => rangeToFrom(pane.range), [pane.range])
  // `client` in the dep array forces an immediate re-poll when the connection
  // changes (App.tsx rebuilds `client` via useMemo on `connection`) — without
  // it, this pane's fetcher closure still picks up the new client (usePolling
  // always calls the latest fetcher), but only on the NEXT scheduled tick, up
  // to 15s later, so a secondary pane could keep hitting the old
  // server/account for a visible stretch after the active pane already
  // switched. Mirrors the active pane's own poll (App.tsx keys on
  // `connection.baseUrl`).
  const bars = usePolling(() => client.bars(pane.symbol, pane.timeframe, pane.venue, from), 15_000, [
    client,
    pane.symbol,
    pane.timeframe,
    pane.venue,
    from,
  ])

  return (
    <div className={`pane ${active ? 'active' : ''}`} onMouseDown={onActivate}>
      <ChartLegend
        symbol={pane.symbol}
        timeframe={pane.timeframe}
        venue={pane.venue}
        data={bars.data}
        hover={hover}
      />
      {bars.error && <div className="chart-err-banner">{bars.error.message}</div>}
      <Chart
        bars={bars.data?.bars ?? []}
        chartType={pane.chartType}
        indicators={pane.indicators}
        tool={tool}
        onToolChange={onToolChange}
        drawings={drawings}
        onDrawings={onDrawings}
        toggles={toggles}
        settings={settings}
        palette={palette}
        onCrosshair={setHover}
        onOpenChartSettings={onOpenChartSettings}
        onCreateAlert={(price) => {
          // Pick above/below from this pane's own last price, like the active
          // pane does — a non-active pane must not always label the alert 'above'.
          const last = bars.data?.bars.at(-1)?.close
          onCreateAlert(price, last != null && price < last ? 'below' : 'above')
        }}
        seriesKey={`${pane.venue}:${pane.symbol}:${pane.timeframe}`}
      />
    </div>
  )
}
