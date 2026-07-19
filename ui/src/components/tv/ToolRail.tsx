import type { DrawTool } from '../../lib/chartConfig'

interface Props {
  tool: DrawTool
  onTool: (t: DrawTool) => void
}

// TradingView's left drawing rail. Functional: cursor, crosshair, horizontal
// line (click to place), clear. Trend/text are placeholders for the incremental
// drawing-tools backlog (lightweight-charts has no built-in trendline tool).
const TOOLS: { tool: DrawTool; glyph: string; title: string; ready: boolean }[] = [
  { tool: 'cursor', glyph: '⤢', title: 'Cursor', ready: true },
  { tool: 'crosshair', glyph: '✛', title: 'Crosshair', ready: true },
  { tool: 'trend', glyph: '╱', title: 'Trend line (soon)', ready: false },
  { tool: 'hline', glyph: '━', title: 'Horizontal line — click to place', ready: true },
  { tool: 'clear', glyph: '🗑', title: 'Clear drawings', ready: true },
]

export function ToolRail({ tool, onTool }: Props) {
  return (
    <div className="tool-rail">
      {TOOLS.map((t) => (
        <button
          key={t.tool}
          className={`rail-btn ${tool === t.tool ? 'active' : ''} ${t.ready ? '' : 'soon'}`}
          title={t.title}
          onClick={() => onTool(t.tool)}
        >
          {t.glyph}
        </button>
      ))}
    </div>
  )
}
