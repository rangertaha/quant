import { useState } from 'react'
import { LAYOUTS, type LayoutId } from '../../lib/layouts'

interface Props {
  layout: LayoutId
  onLayout: (id: LayoutId) => void
}

// Grid icon for a layout id — a tiny schematic of the cell arrangement.
function LayoutGlyph({ id }: { id: LayoutId }) {
  const cls = `lg lg-${id}`
  const cells = { '1': 1, '2h': 2, '2v': 2, '3': 3, '4': 4 }[id]
  return (
    <span className={cls}>
      {Array.from({ length: cells }, (_, i) => (
        <span key={i} className="lg-cell" />
      ))}
    </span>
  )
}

// Multi-chart layout picker — a small dropdown of grid options from the layout
// registry. Selecting one grows/shrinks the workspace's pane grid.
export function LayoutMenu({ layout, onLayout }: Props) {
  const [open, setOpen] = useState(false)
  return (
    <div className="layout-menu" onMouseLeave={() => setOpen(false)}>
      <button
        className="tb-icon"
        title="Chart layout"
        onClick={() => setOpen((v) => !v)}
      >
        <LayoutGlyph id={layout} />
      </button>
      {open && (
        <div className="layout-pop">
          {LAYOUTS.map((l) => (
            <button
              key={l.id}
              className={`layout-opt ${l.id === layout ? 'active' : ''}`}
              title={l.label}
              onClick={() => {
                onLayout(l.id)
                setOpen(false)
              }}
            >
              <LayoutGlyph id={l.id} />
            </button>
          ))}
        </div>
      )}
    </div>
  )
}
