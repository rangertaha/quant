import { useEffect, useRef, useState } from 'react'

interface Props {
  recent: string[]
  onPick: (symbol: string) => void
  onClose: () => void
}

// Common crypto pairs; a real venue instrument list would come from a
// `/instruments` endpoint (backlog).
const SUGGESTIONS = [
  'BTC-USD',
  'ETH-USD',
  'SOL-USD',
  'XRP-USD',
  'ADA-USD',
  'DOGE-USD',
  'AVAX-USD',
  'LINK-USD',
  'DOT-USD',
  'MATIC-USD',
]

export function SymbolSearch({ recent, onPick, onClose }: Props) {
  const [q, setQ] = useState('')
  const inputRef = useRef<HTMLInputElement>(null)

  useEffect(() => {
    inputRef.current?.focus()
  }, [])

  const pool = Array.from(new Set([...recent, ...SUGGESTIONS]))
  const filtered = pool.filter((s) => s.toUpperCase().includes(q.toUpperCase()))
  const typed = q.trim().toUpperCase()

  const commit = (s: string) => {
    if (s) onPick(s)
  }

  return (
    <div className="modal-backdrop" onClick={onClose}>
      <div className="modal symbol-modal" onClick={(e) => e.stopPropagation()}>
        <input
          ref={inputRef}
          className="symbol-search-input"
          placeholder="Search symbol…"
          value={q}
          spellCheck={false}
          onChange={(e) => setQ(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === 'Enter') commit(filtered[0] ?? typed)
            if (e.key === 'Escape') onClose()
          }}
        />
        <ul className="symbol-results">
          {filtered.map((s) => (
            <li key={s} className="symbol-result" onClick={() => commit(s)}>
              <span className="mono">{s}</span>
              {recent.includes(s) && <span className="tag">recent</span>}
            </li>
          ))}
          {typed && !filtered.includes(typed) && (
            <li className="symbol-result" onClick={() => commit(typed)}>
              <span className="mono">{typed}</span>
              <span className="tag">use as typed</span>
            </li>
          )}
          {filtered.length === 0 && !typed && <li className="empty">Type to search</li>}
        </ul>
      </div>
    </div>
  )
}
