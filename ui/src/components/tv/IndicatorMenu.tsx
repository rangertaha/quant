import { useState } from 'react'
import type { IndicatorConfig } from '../../lib/chartConfig'

interface Props {
  indicators: IndicatorConfig
  onChange: (c: IndicatorConfig) => void
  onClose: () => void
}

const SMA_OPTIONS = [9, 20, 50, 200]
const EMA_OPTIONS = [9, 12, 26, 50]

// A compact indicator picker (the TradingView "Indicators" dialog, minimal).
export function IndicatorMenu({ indicators, onChange, onClose }: Props) {
  const [rsi, setRsi] = useState(indicators.rsiPeriod ?? 14)

  const toggle = (list: number[], p: number): number[] =>
    list.includes(p) ? list.filter((x) => x !== p) : [...list, p]

  return (
    <div className="menu-backdrop" onClick={onClose}>
      <div className="menu" onClick={(e) => e.stopPropagation()}>
        <div className="menu-title">Indicators</div>

        <div className="menu-section">SMA</div>
        <div className="menu-row">
          {SMA_OPTIONS.map((p) => (
            <button
              key={p}
              className={`chip ${indicators.smaPeriods.includes(p) ? 'active' : ''}`}
              onClick={() => onChange({ ...indicators, smaPeriods: toggle(indicators.smaPeriods, p) })}
            >
              {p}
            </button>
          ))}
        </div>

        <div className="menu-section">EMA</div>
        <div className="menu-row">
          {EMA_OPTIONS.map((p) => (
            <button
              key={p}
              className={`chip ${indicators.emaPeriods.includes(p) ? 'active' : ''}`}
              onClick={() => onChange({ ...indicators, emaPeriods: toggle(indicators.emaPeriods, p) })}
            >
              {p}
            </button>
          ))}
        </div>

        <div className="menu-section">RSI (lower pane)</div>
        <div className="menu-row">
          <input
            className="input"
            type="number"
            min={2}
            max={100}
            value={rsi}
            style={{ width: 64 }}
            onChange={(e) => setRsi(Number(e.target.value))}
          />
          <button
            className={`chip ${indicators.rsiPeriod ? 'active' : ''}`}
            onClick={() =>
              onChange({ ...indicators, rsiPeriod: indicators.rsiPeriod ? null : rsi })
            }
          >
            {indicators.rsiPeriod ? 'On' : 'Off'}
          </button>
        </div>

        <div className="menu-section">Overlays</div>
        <label className="checkbox">
          <input
            type="checkbox"
            checked={indicators.showVolume}
            onChange={(e) => onChange({ ...indicators, showVolume: e.target.checked })}
          />
          <span>Volume</span>
        </label>

        <p className="muted">More indicators &amp; Pine-equivalent (rhai) coming — see plan.</p>
      </div>
    </div>
  )
}
