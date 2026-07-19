import { useState } from 'react'

interface Props {
  symbols: string[]
  active: string
  onSelect: (s: string) => void
  onAdd: (s: string) => void
  onRemove: (s: string) => void
}

export function Watchlist({ symbols, active, onSelect, onAdd, onRemove }: Props) {
  const [draft, setDraft] = useState('')

  const add = () => {
    const s = draft.trim().toUpperCase()
    if (s) onAdd(s)
    setDraft('')
  }

  return (
    <div className="panel watchlist">
      <div className="panel-header">Watchlist</div>
      <div className="watch-add">
        <input
          className="input"
          value={draft}
          spellCheck={false}
          placeholder="Add symbol…"
          onChange={(e) => setDraft(e.target.value)}
          onKeyDown={(e) => e.key === 'Enter' && add()}
        />
        <button className="btn small" onClick={add}>
          +
        </button>
      </div>
      <ul className="watch-list">
        {symbols.map((s) => (
          <li
            key={s}
            className={`watch-item ${s === active ? 'active' : ''}`}
            onClick={() => onSelect(s)}
          >
            <span>{s}</span>
            <button
              className="watch-remove"
              title="Remove"
              onClick={(e) => {
                e.stopPropagation()
                onRemove(s)
              }}
            >
              ×
            </button>
          </li>
        ))}
        {symbols.length === 0 && <li className="empty">No symbols</li>}
      </ul>
    </div>
  )
}
