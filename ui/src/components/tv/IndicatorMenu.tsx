import { useMemo, useState } from 'react'
import type { ActiveIndicator, IndicatorConfig } from '../../lib/chartConfig'
import {
  defaultParams,
  indicatorById,
  indicatorCategories,
  searchIndicators,
} from '../../lib/indicatorRegistry'

interface Props {
  indicators: IndicatorConfig
  onChange: (c: IndicatorConfig) => void
  onClose: () => void
}

// TradingView-style "Indicators" dialog: a search box + category sidebar over
// the registry, an "on chart" section for what's active, and a Volume toggle.
// The catalogue, categories, and search all come from indicatorRegistry — adding
// an indicator is a registry edit; this dialog needs no change.
export function IndicatorMenu({ indicators, onChange, onClose }: Props) {
  const [query, setQuery] = useState('')
  const [category, setCategory] = useState<string | null>(null)
  const categories = useMemo(() => indicatorCategories(), [])
  const results = useMemo(() => searchIndicators(query, category), [query, category])
  const activeCounts = useMemo(() => {
    const m: Record<string, number> = {}
    for (const i of indicators.items) m[i.defId] = (m[i.defId] ?? 0) + 1
    return m
  }, [indicators.items])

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
      <div className="ind-dialog" onClick={(e) => e.stopPropagation()}>
        <div className="ind-head">
          <span className="menu-title">Indicators, metrics, and strategies</span>
          <button className="ind-close" onClick={onClose} aria-label="Close">
            ×
          </button>
        </div>

        <div className="ind-search-row">
          <span className="ind-search-icon">⌕</span>
          <input
            className="ind-search"
            type="text"
            placeholder="Search"
            value={query}
            autoFocus
            onChange={(e) => setQuery(e.target.value)}
          />
        </div>

        <div className="ind-body">
          <div className="ind-cats">
            <div className="ind-cat-head">Built-in</div>
            <button
              className={`ind-cat ${category === null ? 'active' : ''}`}
              onClick={() => setCategory(null)}
            >
              All
            </button>
            {categories.map((c) => (
              <button
                key={c}
                className={`ind-cat ${category === c ? 'active' : ''}`}
                onClick={() => setCategory(c)}
              >
                {c}
              </button>
            ))}
          </div>

          <div className="ind-results">
            {results.length === 0 && <div className="muted ind-empty">No indicators match “{query}”.</div>}
            {results.map((def) => {
              const count = activeCounts[def.id] ?? 0
              return (
                <button key={def.id} className="ind-item" onClick={() => add(def.id)}>
                  <span className="ai-swatch" style={{ background: def.color }} />
                  <span className="ind-item-main">
                    <span className="ind-item-name">
                      {def.label}
                      {count > 0 && <span className="ind-count">{count}</span>}
                    </span>
                    {def.description && <span className="ind-item-desc">{def.description}</span>}
                  </span>
                  <span className="ind-badge">{def.pane === 'lower' ? 'pane' : 'overlay'}</span>
                  <span className="ind-add">+</span>
                </button>
              )
            })}
          </div>
        </div>

        <div className="ind-onchart">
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
                    onChange={(e) => {
                      // Clamp to the param's declared range before storing. The
                      // HTML `min` is NOT enforced on typed/cleared input and
                      // `Number('') === 0`, so an unclamped 0/negative period
                      // reaches `compute`, where composite indicators (bollinger,
                      // stochastic, donchian, …) index `bars[-1]` and throw —
                      // with no error boundary that blanks the whole terminal.
                      const raw = Number(e.target.value)
                      const lo = p.min ?? 1
                      const hi = p.max ?? Number.POSITIVE_INFINITY
                      const safe = Number.isFinite(raw) ? Math.min(Math.max(raw, lo), hi) : lo
                      setParam(item.instanceId, p.key, safe)
                    }}
                  />
                ))}
                <span className="ai-pane">{def.pane === 'lower' ? 'pane' : 'overlay'}</span>
                <button className="ai-remove" onClick={() => remove(item.instanceId)}>
                  ×
                </button>
              </div>
            )
          })}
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
    </div>
  )
}
