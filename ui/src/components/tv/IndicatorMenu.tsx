import type { ActiveIndicator, IndicatorConfig } from '../../lib/chartConfig'
import { INDICATORS, defaultParams, indicatorById } from '../../lib/indicatorRegistry'

interface Props {
  indicators: IndicatorConfig
  onChange: (c: IndicatorConfig) => void
  onClose: () => void
}

// Registry-driven indicator picker. The catalogue on top is the registry; the
// list below is what's active on the chart. Adding an indicator to the app is
// adding an entry to indicatorRegistry.ts — this menu needs no change.
export function IndicatorMenu({ indicators, onChange, onClose }: Props) {
  const add = (defId: string) => {
    const def = indicatorById(defId)
    if (!def) return
    const item: ActiveIndicator = {
      instanceId: crypto.randomUUID(),
      defId,
      params: defaultParams(def),
    }
    onChange({ ...indicators, items: [...indicators.items, item] })
  }

  const remove = (instanceId: string) =>
    onChange({ ...indicators, items: indicators.items.filter((i) => i.instanceId !== instanceId) })

  const setParam = (instanceId: string, key: string, value: number) =>
    onChange({
      ...indicators,
      items: indicators.items.map((i) =>
        i.instanceId === instanceId ? { ...i, params: { ...i.params, [key]: value } } : i,
      ),
    })

  return (
    <div className="menu-backdrop" onClick={onClose}>
      <div className="menu" onClick={(e) => e.stopPropagation()}>
        <div className="menu-title">Indicators</div>

        <div className="menu-section">Add</div>
        <div className="menu-row">
          {INDICATORS.map((def) => (
            <button key={def.id} className="chip" onClick={() => add(def.id)}>
              + {def.label}
            </button>
          ))}
        </div>

        <div className="menu-section">On chart</div>
        {indicators.items.length === 0 && <div className="muted">none</div>}
        {indicators.items.map((item) => {
          const def = indicatorById(item.defId)
          if (!def) return null
          return (
            <div key={item.instanceId} className="active-indicator">
              <span className="ai-swatch" style={{ background: def.color }} />
              <span className="ai-label">{def.label}</span>
              {def.params.map((p) => (
                <input
                  key={p.key}
                  className="input"
                  type="number"
                  min={p.min}
                  max={p.max}
                  style={{ width: 60 }}
                  value={item.params[p.key] ?? p.default}
                  onChange={(e) => setParam(item.instanceId, p.key, Number(e.target.value))}
                />
              ))}
              <span className="ai-pane">{def.pane === 'lower' ? 'pane' : 'overlay'}</span>
              <button className="ai-remove" onClick={() => remove(item.instanceId)}>
                ×
              </button>
            </div>
          )
        })}

        <div className="menu-section">Overlays</div>
        <label className="checkbox">
          <input
            type="checkbox"
            checked={indicators.showVolume}
            onChange={(e) => onChange({ ...indicators, showVolume: e.target.checked })}
          />
          <span>Volume</span>
        </label>
      </div>
    </div>
  )
}
