import type { ChartSettings } from '../../lib/chartConfig'

interface Props {
  settings: ChartSettings
  onChange: (s: ChartSettings) => void
  onClose: () => void
}

const SCALES: { id: ChartSettings['scaleMode']; label: string }[] = [
  { id: 'normal', label: 'Regular' },
  { id: 'log', label: 'Logarithmic' },
  { id: 'percent', label: 'Percent' },
]

// TradingView-style chart settings. A small, focused subset applied live via the
// chart's own options (scale mode, price precision, grid) — no series rebuild.
export function ChartSettingsModal({ settings, onChange, onClose }: Props) {
  const set = (patch: Partial<ChartSettings>) => onChange({ ...settings, ...patch })

  return (
    <div className="menu-backdrop" onClick={onClose}>
      <div className="cs-dialog" onClick={(e) => e.stopPropagation()}>
        <div className="ind-head">
          <span className="menu-title">Chart settings</span>
          <button className="ind-close" onClick={onClose} aria-label="Close">
            ×
          </button>
        </div>

        <div className="cs-body">
          <div className="cs-section">Price scale</div>
          <div className="cs-row">
            <span className="cs-label">Mode</span>
            <div className="cs-seg">
              {SCALES.map((s) => (
                <button
                  key={s.id}
                  className={`cs-seg-btn ${settings.scaleMode === s.id ? 'active' : ''}`}
                  onClick={() => set({ scaleMode: s.id })}
                >
                  {s.label}
                </button>
              ))}
            </div>
          </div>
          <div className="cs-row">
            <span className="cs-label">Precision</span>
            <select
              className="input"
              value={settings.precision}
              onChange={(e) => set({ precision: Number(e.target.value) })}
            >
              <option value={0}>Auto</option>
              {[1, 2, 3, 4, 5, 6, 8].map((d) => (
                <option key={d} value={d}>
                  {d} decimals
                </option>
              ))}
            </select>
          </div>

          <div className="cs-section">Canvas</div>
          <label className="checkbox">
            <input
              type="checkbox"
              checked={settings.grid}
              onChange={(e) => set({ grid: e.target.checked })}
            />
            <span>Show grid</span>
          </label>
        </div>
      </div>
    </div>
  )
}
