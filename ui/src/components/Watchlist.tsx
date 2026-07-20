import { useState } from 'react'
import { groupSymbols } from '../lib/watchGroups'
import type { Quote } from '../lib/useQuotes'

interface Props {
  symbols: string[]
  active: string
  quotes: Record<string, Quote>
  onSelect: (s: string) => void
  onAdd: (s: string) => void
  onRemove: (s: string) => void
}

function fmtPrice(n?: number): string {
  if (n == null) return '—'
  return n.toLocaleString(undefined, { maximumFractionDigits: 8 })
}

function fmtChange(n?: number): string {
  if (n == null) return ''
  return `${n >= 0 ? '+' : ''}${n.toLocaleString(undefined, { maximumFractionDigits: 2 })}`
}

export function Watchlist({ symbols, active, quotes, onSelect, onAdd, onRemove }: Props) {
  const [draft, setDraft] = useState('')
  const [collapsed, setCollapsed] = useState<Record<string, boolean>>({})

  const add = () => {
    const s = draft.trim().toUpperCase()
    if (s) onAdd(s)
    setDraft('')
  }

  const groups = groupSymbols(symbols)

  return (
    <div className="panel watchlist">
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

      <div className="watch-cols">
        <span className="wl-sym">Symbol</span>
        <span className="wl-last">Last</span>
        <span className="wl-chg">Chg</span>
        <span className="wl-pct">Chg%</span>
      </div>

      <div className="watch-groups">
        {groups.map(({ group, symbols: syms }) => {
          const isCollapsed = collapsed[group.id]
          return (
            <div key={group.id} className="watch-group">
              <button
                className="watch-group-header"
                onClick={() => setCollapsed((c) => ({ ...c, [group.id]: !c[group.id] }))}
              >
                <span className="wg-caret">{isCollapsed ? '▸' : '▾'}</span>
                <span className="wg-label">{group.label}</span>
                <span className="wg-count">{syms.length}</span>
              </button>
              {!isCollapsed &&
                syms.map((s) => {
                  const q = quotes[s]
                  const up = (q?.changeAbs ?? 0) >= 0
                  const hasChg = q?.changeAbs != null
                  return (
                    <div
                      key={s}
                      className={`watch-row ${s === active ? 'active' : ''}`}
                      onClick={() => onSelect(s)}
                    >
                      <span className="wl-sym">{s}</span>
                      <span className="wl-last">{fmtPrice(q?.last)}</span>
                      <span className={`wl-chg ${hasChg ? (up ? 'up' : 'down') : ''}`}>
                        {fmtChange(q?.changeAbs)}
                      </span>
                      <span className={`wl-pct ${hasChg ? (up ? 'up' : 'down') : ''}`}>
                        {q?.changePct != null
                          ? `${up ? '+' : ''}${q.changePct.toFixed(2)}%`
                          : ''}
                      </span>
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
                    </div>
                  )
                })}
            </div>
          )
        })}
        {symbols.length === 0 && <div className="empty">No symbols</div>}
      </div>
    </div>
  )
}
