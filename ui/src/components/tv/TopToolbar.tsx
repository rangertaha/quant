import { TIMEFRAMES, VENUES, type Timeframe, type Venue } from '../../types'
import type { ChartType } from '../../lib/chartConfig'
import { toolbarChartTypes } from '../../lib/chartTypeRegistry'
import { LayoutMenu } from './LayoutMenu'
import type { LayoutId } from '../../lib/layouts'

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
  replayActive: boolean
  onToggleReplay: () => void
  layout: LayoutId
  onLayout: (id: LayoutId) => void
  layoutDocId: string
  layoutDocName: string
  onOpenLayoutDoc: (id: string) => void
  onSaveLayoutAs: (name: string) => void
  onRenameLayout: (name: string) => void
  onDeleteLayoutDoc: (id: string) => void
  /** Export the active chart (with drawings) as a PNG. */
  onSnapshot: () => void
  /** False while the pane shows the 3D view — the 2D snapshot source is
   * unmounted then, so the button disables instead of silently no-oping. */
  snapshotEnabled: boolean
  /** Toggle app fullscreen (Tauri window / browser document). */
  onFullscreen: () => void
}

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
    replayActive,
    onToggleReplay,
    layout,
    onLayout,
    layoutDocId,
    layoutDocName,
    onOpenLayoutDoc,
    onSaveLayoutAs,
    onRenameLayout,
    onDeleteLayoutDoc,
    onSnapshot,
    snapshotEnabled,
    onFullscreen,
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
        {toolbarChartTypes().map((c) => (
          <button
            key={c.id}
            className={`tb-icon ${chartType === c.id ? 'active' : ''}`}
            title={c.title}
            onClick={() => onChartType(c.id)}
          >
            {c.glyph}
          </button>
        ))}
      </div>

      <div className="tb-divider" />

      <button className="tb-text" onClick={onOpenIndicators}>
        ƒ Indicators
      </button>

      <button
        className={`tb-text ${replayActive ? 'active' : ''}`}
        onClick={onToggleReplay}
        title="Bar replay — step through history"
      >
        ⏮ Replay
      </button>

      {/* Market-DATA source (the exchange bars/quotes are loaded from), not a
          broker/trading account — broker selection is a separate Trading Panel
          feature (roadmap Phase 8). Labeled so the two aren't confused. */}
      <span className="tb-hint" title="Market data source — the exchange price data is loaded from (not a broker)">
        Data
      </span>
      <select
        className="tb-select"
        value={venue}
        onChange={(e) => onVenue(e.target.value as Venue)}
        aria-label="Market data source"
        title="Market data source — the exchange price data is loaded from (not a broker)"
      >
        {VENUES.map((v) => (
          <option key={v} value={v}>
            {v}
          </option>
        ))}
      </select>

      <div className="tb-spacer" />

      <LayoutMenu
        layout={layout}
        onLayout={onLayout}
        docId={layoutDocId}
        docName={layoutDocName}
        onOpenDoc={onOpenLayoutDoc}
        onSaveAs={onSaveLayoutAs}
        onRenameDoc={onRenameLayout}
        onDeleteDoc={onDeleteLayoutDoc}
      />

      <button
        className="tb-icon"
        onClick={onSnapshot}
        disabled={!snapshotEnabled}
        title={
          snapshotEnabled
            ? 'Snapshot — export chart + drawings as PNG'
            : 'Snapshot is available on the 2D chart (switch back from 3D)'
        }
      >
        📷
      </button>

      <button className="tb-icon" onClick={onRefresh} title="Refresh">
        ⟳
      </button>
      <span
        className={`status-dot ${connected === undefined ? 'unknown' : connected ? 'ok' : 'down'}`}
        title={connected ? 'Connected' : connected === false ? 'Disconnected' : 'Unknown'}
      />
      <button
        className="tb-icon"
        onClick={onFullscreen}
        title="Fullscreen (Tauri window / browser)"
      >
        ⛶
      </button>
      <button className="tb-icon" onClick={onOpenSettings} title="Settings">
        ⚙
      </button>
    </div>
  )
}
