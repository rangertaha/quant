import { TIMEFRAMES, VENUES, type Timeframe, type Venue } from '../../types'
import type { ChartType } from '../../lib/chartConfig'

interface Props {
  symbol: string
  onOpenSearch: () => void
  timeframe: Timeframe
  onTimeframe: (t: Timeframe) => void
  venue: Venue
  onVenue: (v: Venue) => void
  chartType: ChartType
  onChartType: (t: ChartType) => void
  onOpenIndicators: () => void
  onOpenSettings: () => void
  onRefresh: () => void
  connected: boolean | undefined
}

const CHART_TYPES: { type: ChartType; glyph: string; title: string }[] = [
  { type: 'candles', glyph: '▮', title: 'Candles' },
  { type: 'bars', glyph: '⊢', title: 'Bars' },
  { type: 'line', glyph: '╱', title: 'Line' },
  { type: 'area', glyph: '◹', title: 'Area' },
]

export function TopToolbar(props: Props) {
  const {
    symbol,
    onOpenSearch,
    timeframe,
    onTimeframe,
    venue,
    onVenue,
    chartType,
    onChartType,
    onOpenIndicators,
    onOpenSettings,
    onRefresh,
    connected,
  } = props

  return (
    <div className="tv-toolbar">
      <button className="sym-btn" onClick={onOpenSearch} title="Search symbol (click)">
        <span className="sym-name">{symbol}</span>
        <span className="sym-caret">▾</span>
      </button>

      <div className="tb-divider" />

      <select
        className="tb-select"
        value={timeframe}
        onChange={(e) => onTimeframe(e.target.value as Timeframe)}
        aria-label="Timeframe"
      >
        {TIMEFRAMES.map((tf) => (
          <option key={tf} value={tf}>
            {tf}
          </option>
        ))}
      </select>

      <div className="tb-divider" />

      <div className="charttype-group">
        {CHART_TYPES.map((c) => (
          <button
            key={c.type}
            className={`tb-icon ${chartType === c.type ? 'active' : ''}`}
            title={c.title}
            onClick={() => onChartType(c.type)}
          >
            {c.glyph}
          </button>
        ))}
      </div>

      <div className="tb-divider" />

      <button className="tb-text" onClick={onOpenIndicators}>
        ƒ Indicators
      </button>

      <select
        className="tb-select"
        value={venue}
        onChange={(e) => onVenue(e.target.value as Venue)}
        aria-label="Venue"
      >
        {VENUES.map((v) => (
          <option key={v} value={v}>
            {v}
          </option>
        ))}
      </select>

      <div className="tb-spacer" />

      <button className="tb-icon" onClick={onRefresh} title="Refresh">
        ⟳
      </button>
      <span
        className={`status-dot ${connected === undefined ? 'unknown' : connected ? 'ok' : 'down'}`}
        title={connected ? 'Connected' : connected === false ? 'Disconnected' : 'Unknown'}
      />
      <button className="tb-icon" onClick={onOpenSettings} title="Settings">
        ⚙
      </button>
    </div>
  )
}
