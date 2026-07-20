import { useEffect } from 'react'
import type { CtxMenuItem } from '../../lib/contextMenuRegistry'

interface Props {
  x: number
  y: number
  items: CtxMenuItem[]
  onClose: () => void
}

// Small floating menu for the chart's right-click. Closes on Escape, on an
// outside click (the transparent backdrop), or after an item runs.
export function ChartContextMenu({ x, y, items, onClose }: Props) {
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => e.key === 'Escape' && onClose()
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [onClose])

  return (
    <div className="ctx-backdrop" onClick={onClose} onContextMenu={(e) => { e.preventDefault(); onClose() }}>
      <div className="ctx-menu" style={{ left: x, top: y }} onClick={(e) => e.stopPropagation()}>
        {items.map((it) => (
          <div key={it.id}>
            {it.separatorBefore && <div className="ctx-sep" />}
            <button
              className={`ctx-item ${it.danger ? 'danger' : ''}`}
              onClick={() => {
                it.run()
                onClose()
              }}
            >
              <span>{it.label}</span>
              {it.hint && <span className="ctx-hint">{it.hint}</span>}
            </button>
          </div>
        ))}
      </div>
    </div>
  )
}
