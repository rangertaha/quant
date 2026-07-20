import { useMemo, useState } from 'react'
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
  onCreateAlert: (price: number) => void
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
  const from = useMemo(() => rangeToFrom(pane.range), [pane.range])
  const bars = usePolling(() => client.bars(pane.symbol, pane.timeframe, pane.venue, from), 15_000, [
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
        onCreateAlert={onCreateAlert}
      />
    </div>
  )
}
