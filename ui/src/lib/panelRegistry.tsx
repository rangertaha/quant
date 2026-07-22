// Panel registry — the right sidebar and bottom dock are assembled from
// registered panels rather than hardcoded in App. A panel declares its slot
// ('right' | 'bottom'), a label, an order, and a render function that receives
// the shared PanelContext. Add a panel here (or from a plugin later) and it
// appears in its slot with no App.tsx changes — mirrors the backend registry
// pattern (server::plugins::registry, indicatorRegistry).

import type { ReactNode } from 'react'
import type { QuantClient } from './api'
import type { Poll } from './usePolling'
import type { Quote } from './useQuotes'
import type { AlertsApi } from './alerts'
import type { Crosshair, IndicatorConfig } from './chartConfig'
import type { Drawing } from './drawings'
import type { Account, BarsResponse, Bot, Run, Timeframe, Venue } from '../types'

import { Watchlist } from '../components/Watchlist'
import { DetailsPanel } from '../components/tv/DetailsPanel'
import { DataWindowPanel } from '../components/tv/DataWindowPanel'
import { AccountPanel } from '../components/AccountPanel'
import { OrderPanel } from '../components/OrderPanel'
import { TradingPanel } from '../components/TradingPanel'
import { RunsPanel } from '../components/RunsPanel'
import { JobsPanel } from '../components/JobsPanel'
import { RhaiPanel } from '../components/RhaiPanel'
import { AlertsPanel } from '../components/AlertsPanel'
import { ObjectTreePanel } from '../components/tv/ObjectTreePanel'

export type PanelSlot = 'right' | 'bottom'

/** Everything a panel might need. App builds this once per render and passes it
 *  to each registered panel's `render`. Keep it a plain data+callbacks bag so
 *  panels stay declarative and testable. */
export interface PanelContext {
  client: QuantClient
  symbol: string
  timeframe: Timeframe
  venue: Venue
  watch: string[]
  quotes: Record<string, Quote>
  hover: Crosshair | undefined
  indicators: IndicatorConfig
  setIndicators: (cfg: IndicatorConfig) => void
  /** The active symbol's drawings + the setter that routes through undo history. */
  drawings: Drawing[]
  setDrawings: (d: Drawing[]) => void
  selectedDrawing: string | null
  onSelectDrawing: (id: string | null) => void
  bars: Poll<BarsResponse>
  account: Poll<Account>
  bots: Poll<Bot[]>
  runs: Poll<Run[]>
  jobs: Poll<unknown[]>
  alerts: AlertsApi
  onSelectSymbol: (s: string) => void
  onAddSymbol: (s: string) => void
  onRemoveSymbol: (s: string) => void
  refreshAll: () => void
}

export interface PanelDef {
  id: string
  slot: PanelSlot
  label: string
  /** Lower sorts first within a slot. */
  order: number
  render: (ctx: PanelContext) => ReactNode
}

export const PANELS: PanelDef[] = [
  {
    id: 'watch',
    slot: 'right',
    label: 'Watchlist',
    order: 10,
    render: (c) => (
      <Watchlist
        symbols={c.watch}
        active={c.symbol}
        quotes={c.quotes}
        onSelect={c.onSelectSymbol}
        onAdd={c.onAddSymbol}
        onRemove={c.onRemoveSymbol}
      />
    ),
  },
  {
    id: 'details',
    slot: 'right',
    label: 'Details',
    order: 20,
    render: (c) => (
      <DetailsPanel symbol={c.symbol} venue={c.venue} data={c.bars.data} hover={c.hover} />
    ),
  },
  {
    id: 'data-window',
    slot: 'right',
    label: 'Data Window',
    order: 25,
    render: (c) => (
      <DataWindowPanel
        symbol={c.symbol}
        timeframe={c.timeframe}
        data={c.bars.data}
        hover={c.hover}
        indicators={c.indicators}
      />
    ),
  },
  {
    id: 'objects',
    slot: 'right',
    label: 'Objects',
    order: 27,
    render: (c) => (
      <ObjectTreePanel
        indicators={c.indicators}
        onIndicators={c.setIndicators}
        drawings={c.drawings}
        onDrawings={c.setDrawings}
        selected={c.selectedDrawing}
        onSelect={c.onSelectDrawing}
      />
    ),
  },
  {
    id: 'alerts',
    slot: 'right',
    label: 'Alerts',
    order: 30,
    render: (c) => (
      <AlertsPanel
        symbol={c.symbol}
        lastPrice={c.bars.data?.bars?.at(-1)?.close}
        alerts={c.alerts}
      />
    ),
  },
  {
    id: 'trade',
    slot: 'right',
    label: 'Trade',
    order: 35,
    render: (c) => (
      <TradingPanel
        client={c.client}
        symbol={c.symbol}
        account={c.account.data}
        error={c.account.error}
      />
    ),
  },
  {
    id: 'bots',
    slot: 'right',
    label: 'Bots',
    order: 40,
    render: (c) => (
      <div className="stacked">
        <AccountPanel
          account={c.account.data}
          bots={c.bots.data}
          error={c.account.error}
          botsError={c.bots.error}
        />
        <OrderPanel
          client={c.client}
          bots={c.bots.data}
          botsError={c.bots.error}
          onDone={c.refreshAll}
        />
      </div>
    ),
  },
  {
    id: 'runs',
    slot: 'bottom',
    label: 'Runs',
    order: 10,
    render: (c) => <RunsPanel runs={c.runs.data} error={c.runs.error} />,
  },
  {
    id: 'jobs',
    slot: 'bottom',
    label: 'Jobs',
    order: 20,
    render: (c) => <JobsPanel jobs={c.jobs} />,
  },
  {
    id: 'rhai',
    slot: 'bottom',
    label: 'Rhai',
    order: 30,
    render: (c) => <RhaiPanel client={c.client} bots={c.bots.data} botsError={c.bots.error} />,
  },
]

/** Registered panels for a slot, ordered, as ready-to-render Tabs defs. */
export function panelsForSlot(
  slot: PanelSlot,
  ctx: PanelContext,
): { key: string; label: string; content: ReactNode }[] {
  return PANELS.filter((p) => p.slot === slot)
    .sort((a, b) => a.order - b.order)
    .map((p) => ({ key: p.id, label: p.label, content: p.render(ctx) }))
}
