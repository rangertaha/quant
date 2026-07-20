import { useState } from 'react'
import type { DrawTool, DrawToggles } from '../../lib/chartConfig'
import {
  TOOL_CONTROLS,
  TOOL_GROUPS,
  drawToolById,
  toolsInGroup,
  type DrawToolId,
  type ToolControlId,
  type ToolGroup,
} from '../../lib/drawToolRegistry'

interface Props {
  tool: DrawTool
  onTool: (t: DrawTool) => void
  toggles: DrawToggles
  onToggle: (id: ToolControlId) => void
}

// TradingView's left drawing rail: one button per tool GROUP that opens a flyout
// of that group's tools, plus a control strip (magnet, keep-drawing, lock, hide,
// remove). Both the groups and the controls come from drawToolRegistry — adding
// a tool is a registry edit, this component doesn't change.
export function ToolRail({ tool, onTool, toggles, onToggle }: Props) {
  const [open, setOpen] = useState<ToolGroup | null>(null)
  // Remember the last tool chosen in each group so the group button shows it.
  const [groupSel, setGroupSel] = useState<Record<string, DrawToolId>>(() =>
    Object.fromEntries(TOOL_GROUPS.map((g) => [g.group, toolsInGroup(g.group)[0].id])),
  )

  const pick = (group: ToolGroup, id: DrawToolId) => {
    setGroupSel((s) => ({ ...s, [group]: id }))
    onTool(id)
    setOpen(null)
  }

  const activeGroup = drawToolById(tool)?.group

  return (
    <div className="tool-rail" onMouseLeave={() => setOpen(null)}>
      {TOOL_GROUPS.map(({ group, title }) => {
        const shownId = groupSel[group] ?? toolsInGroup(group)[0].id
        const shown = drawToolById(shownId)!
        const tools = toolsInGroup(group)
        return (
          <div key={group} className="rail-group">
            <button
              className={`rail-btn ${activeGroup === group ? 'active' : ''}`}
              title={title}
              onClick={() => pick(group, shownId)}
            >
              {shown.glyph}
              {tools.length > 1 && (
                <span
                  className="rail-caret"
                  onClick={(e) => {
                    e.stopPropagation()
                    setOpen(open === group ? null : group)
                  }}
                >
                  ›
                </span>
              )}
            </button>
            {open === group && (
              <div className="rail-flyout">
                <div className="rail-flyout-title">{title}</div>
                {tools.map((t) => (
                  <button
                    key={t.id}
                    className={`rail-flyout-item ${tool === t.id ? 'active' : ''}`}
                    onClick={() => pick(group, t.id)}
                  >
                    <span className="rfi-glyph">{t.glyph}</span>
                    <span>{t.title}</span>
                  </button>
                ))}
              </div>
            )}
          </div>
        )
      })}

      <div className="rail-sep" />

      {TOOL_CONTROLS.map((c) => {
        const active = c.id === 'remove' ? false : toggles[c.id as keyof DrawToggles]
        return (
          <button
            key={c.id}
            className={`rail-btn ctrl ${active ? 'active' : ''}`}
            title={c.title}
            onClick={() => onToggle(c.id)}
          >
            {c.glyph}
          </button>
        )
      })}
    </div>
  )
}
