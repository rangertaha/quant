// Floating style toolbar for the selected drawing — a small TradingView-style
// strip that changes the drawing's color and line width, or deletes it. It's
// purely presentational: the parent owns the drawings array and applies the
// patch it hands back (see App.tsx).

import type { Drawing } from '../../lib/chartConfig'

interface Props {
  drawing: Drawing
  onChange: (patch: Partial<Drawing>) => void
  /** Continuous patch during a drag gesture — bypasses undo history. */
  onChangeLive: (patch: Partial<Drawing>) => void
  /** Push one undo snapshot before a continuous gesture starts. */
  onBeginEdit: () => void
  onDelete: () => void
  onClose: () => void
}

// A compact palette of line colors, TradingView-like.
const SWATCHES = [
  '#2962ff',
  '#26a69a',
  '#ef5350',
  '#ff9800',
  '#ab47bc',
  '#ffeb3b',
  '#ffffff',
  '#787b86',
]

const WIDTHS = [1, 2, 3, 4]

export function DrawStyleBar({ drawing, onChange, onChangeLive, onBeginEdit, onDelete, onClose }: Props) {
  return (
    <div className="draw-style-bar" role="toolbar" aria-label="Drawing style">
      <div className="dsb-group">
        {SWATCHES.map((c) => (
          <button
            key={c}
            className={`dsb-swatch ${drawing.color.toLowerCase() === c ? 'active' : ''}`}
            style={{ background: c }}
            title={c}
            onClick={() => onChange({ color: c })}
          />
        ))}
        <label className="dsb-swatch dsb-custom" title="Custom color">
          <input
            type="color"
            value={drawing.color}
            // One undo snapshot when the picker opens; the continuous per-step
            // onChange patches live so a drag is a single undoable action.
            onPointerDown={onBeginEdit}
            onChange={(e) => onChangeLive({ color: e.target.value })}
          />
        </label>
      </div>

      <div className="dsb-sep" />

      <div className="dsb-group">
        {WIDTHS.map((w) => (
          <button
            key={w}
            className={`dsb-width ${drawing.width === w ? 'active' : ''}`}
            title={`${w}px`}
            onClick={() => onChange({ width: w })}
          >
            <span className="dsb-width-line" style={{ height: `${w}px` }} />
          </button>
        ))}
      </div>

      <div className="dsb-sep" />

      <button className="dsb-btn" title="Delete drawing" onClick={onDelete}>
        🗑
      </button>
      <button className="dsb-btn" title="Deselect" onClick={onClose}>
        ✕
      </button>
    </div>
  )
}
