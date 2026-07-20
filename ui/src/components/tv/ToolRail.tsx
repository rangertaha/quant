import type { DrawTool } from '../../lib/chartConfig'
import { railTools } from '../../lib/drawToolRegistry'

interface Props {
  tool: DrawTool
  onTool: (t: DrawTool) => void
}

// TradingView's left drawing rail — rendered entirely from the drawToolRegistry.
// Adding/removing a tool is a registry edit; this component never changes.
export function ToolRail({ tool, onTool }: Props) {
  return (
    <div className="tool-rail">
      {railTools().map((t) => (
        <button
          key={t.id}
          className={`rail-btn ${tool === t.id ? 'active' : ''} ${t.ready ? '' : 'soon'}`}
          title={t.title}
          onClick={() => onTool(t.id)}
        >
          {t.glyph}
        </button>
      ))}
    </div>
  )
}
