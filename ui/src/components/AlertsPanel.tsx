import { useState } from 'react'
import type { AlertsApi, AlertCondition } from '../lib/alerts'

interface Props {
  symbol: string
  lastPrice?: number
  alerts: AlertsApi
}

// Right-panel "Alerts": create a price alert for the active symbol (above/below
// a level) and see which have fired. Alert definitions are persisted server-side
// (GET/POST/DELETE /alerts) through the useAlerts hook, which falls back to
// localStorage when the server is unreachable; crossing evaluation happens in
// App against live prices. This panel is the create/list/dismiss surface.
export function AlertsPanel({ symbol, lastPrice, alerts }: Props) {
  const [price, setPrice] = useState('')
  const [message, setMessage] = useState('')
  const [condition, setCondition] = useState<AlertCondition>('above')

  const effectivePrice = price.trim() ? Number(price) : lastPrice
  const canAdd = effectivePrice != null && Number.isFinite(effectivePrice)

  const add = () => {
    if (!canAdd) return
    alerts.add(symbol, effectivePrice!, condition, message)
    setPrice('')
    setMessage('')
  }

  const list = alerts.alerts
  const hasTriggered = list.some((a) => a.triggered)

  return (
    <div className="panel alerts">
      <div className="alerts-add">
        <span className="alerts-sym">{symbol}</span>
        <select
          className="input"
          value={condition}
          onChange={(e) => setCondition(e.target.value as AlertCondition)}
          aria-label="Condition"
        >
          <option value="above">crosses ↗</option>
          <option value="below">crosses ↘</option>
        </select>
        <input
          className="input"
          value={price}
          spellCheck={false}
          inputMode="decimal"
          placeholder={lastPrice != null ? String(lastPrice) : 'price'}
          onChange={(e) => setPrice(e.target.value)}
          onKeyDown={(e) => e.key === 'Enter' && add()}
        />
        <button className="btn small primary" onClick={add} disabled={!canAdd}>
          + Alert
        </button>
      </div>

      <div className="alerts-add" style={{ marginTop: 4 }}>
        <input
          className="input"
          style={{ flex: 1 }}
          value={message}
          spellCheck={false}
          placeholder="note (optional)"
          onChange={(e) => setMessage(e.target.value)}
          onKeyDown={(e) => e.key === 'Enter' && add()}
          aria-label="Alert note"
        />
      </div>

      <ul className="alerts-list">
        {list.length === 0 && <li className="empty">No alerts</li>}
        {list.map((a) => (
          <li key={a.id} className={`alert-row ${a.triggered ? 'triggered' : ''}`}>
            <span className="alert-sym">{a.symbol}</span>
            <span className={`alert-cond ${a.condition}`}>
              {a.condition === 'above' ? '↗' : '↘'} {a.price}
            </span>
            <span className="alert-state" title={a.message || undefined}>
              {a.triggered ? '● fired' : 'armed'}
            </span>
            <button
              className="watch-remove"
              title="Remove"
              onClick={() => alerts.remove(a.id)}
            >
              ×
            </button>
          </li>
        ))}
      </ul>

      {hasTriggered && (
        <button className="btn small alerts-clear" onClick={alerts.clearTriggered}>
          Clear fired
        </button>
      )}
    </div>
  )
}
