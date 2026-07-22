import type { IndicatorConfig } from '../../lib/chartConfig'
import type { Drawing } from '../../lib/drawings'
import { indicatorById, instanceLabel } from '../../lib/indicatorRegistry'
import { DRAW_TOOLS } from '../../lib/drawToolRegistry'

interface Props {
  indicators: IndicatorConfig
  onIndicators: (cfg: IndicatorConfig) => void
  /** The active symbol's drawings (array order = z-order, last on top). */
  drawings: Drawing[]
  onDrawings: (d: Drawing[]) => void
  selected: string | null
  onSelect: (id: string | null) => void
}

// Drawing kind → the tool's human title ("trend" → "Trend line").
const KIND_TITLE: Record<string, string> = Object.fromEntries(
  DRAW_TOOLS.filter((t) => t.kind).map((t) => [t.kind as string, t.title]),
)

const fmtPrice = (n: number) => n.toLocaleString(undefined, { maximumFractionDigits: 2 })

/** Short per-drawing detail: its text if any, else an anchor-price summary. */
function drawingDetail(d: Drawing): string {
  if (d.text) return d.text.length > 24 ? `${d.text.slice(0, 24)}…` : d.text
  if (d.anchors.length === 0) return ''
  const first = fmtPrice(d.anchors[0].price)
  if (d.anchors.length === 1) return first
  return `${first} → ${fmtPrice(d.anchors[d.anchors.length - 1].price)}`
}

// Right-panel "Objects": TradingView's Object Tree — every object on the active
// pane, listed and controllable. Two sections over existing state: active
// indicators (IndicatorConfig.items) and the active symbol's drawings (topmost
// first, matching render z-order). Rows select (drawings sync with the chart's
// selection), toggle per-object visibility via the optional `hidden` flag the
// renderer honors, and delete. Pure view — no state of its own.
export function ObjectTreePanel({
  indicators,
  onIndicators,
  drawings,
  onDrawings,
  selected,
  onSelect,
}: Props) {
  const toggleIndicator = (instanceId: string) =>
    onIndicators({
      ...indicators,
      items: indicators.items.map((it) =>
        it.instanceId === instanceId ? { ...it, hidden: !it.hidden } : it,
      ),
    })
  const removeIndicator = (instanceId: string) =>
    onIndicators({
      ...indicators,
      items: indicators.items.filter((it) => it.instanceId !== instanceId),
    })

  const toggleDrawing = (id: string) => {
    const target = drawings.find((d) => d.id === id)
    onDrawings(drawings.map((d) => (d.id === id ? { ...d, hidden: !d.hidden } : d)))
    // A drawing being hidden can no longer be hit-tested; drop its selection.
    if (selected === id && target && !target.hidden) onSelect(null)
  }
  const removeDrawing = (id: string) => {
    onDrawings(drawings.filter((d) => d.id !== id))
    if (selected === id) onSelect(null)
  }

  return (
    <div className="panel object-tree">
      <div className="panel-subheader">Indicators</div>
      {indicators.items.length === 0 && <div className="empty">No indicators</div>}
      {indicators.items.map((item) => {
        const def = indicatorById(item.defId)
        return (
          <div key={item.instanceId} className={`ot-row ${item.hidden ? 'ot-hidden' : ''}`}>
            <span className="ot-label">{def ? instanceLabel(def, item.params) : item.defId}</span>
            <span className="ot-actions">
              <button
                className="ot-btn"
                title={item.hidden ? 'Show' : 'Hide'}
                onClick={() => toggleIndicator(item.instanceId)}
              >
                👁
              </button>
              <button
                className="ot-btn"
                title="Remove"
                onClick={() => removeIndicator(item.instanceId)}
              >
                🗑
              </button>
            </span>
          </div>
        )
      })}

      <div className="panel-subheader">Drawings</div>
      {drawings.length === 0 && <div className="empty">No drawings</div>}
      {/* Topmost object first: later drawings render on top. */}
      {[...drawings].reverse().map((d) => (
        <div
          key={d.id}
          className={`ot-row ot-selectable ${d.id === selected ? 'active' : ''} ${
            d.hidden ? 'ot-hidden' : ''
          }`}
          onClick={() => onSelect(d.id === selected ? null : d.id)}
        >
          <span className="ot-dot" style={{ background: d.color }} />
          <span className="ot-label">
            {KIND_TITLE[d.kind] ?? d.kind}
            <span className="ot-sub">{drawingDetail(d)}</span>
          </span>
          <span className="ot-actions">
            <button
              className="ot-btn"
              title={d.hidden ? 'Show' : 'Hide'}
              onClick={(e) => {
                e.stopPropagation()
                toggleDrawing(d.id)
              }}
            >
              👁
            </button>
            <button
              className="ot-btn"
              title="Delete"
              onClick={(e) => {
                e.stopPropagation()
                removeDrawing(d.id)
              }}
            >
              🗑
            </button>
          </span>
        </div>
      ))}
    </div>
  )
}
