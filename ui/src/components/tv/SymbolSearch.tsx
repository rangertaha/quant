import { useEffect, useMemo, useRef, useState } from 'react'
import { groupFor } from '../../lib/watchGroups'
import { QuantClient, type SymbolEntry } from '../../lib/api'
import { loadConnection } from '../../lib/settings'

interface Props {
  recent: string[]
  onPick: (symbol: string) => void
  onClose: () => void
}

// A display row: a catalogued instrument, plus the venue it lives on and its
// available timeframes. `name` is a synthesized subtitle since the catalogue
// stores no friendly name — a real instrument-metadata endpoint would fill it.
interface Row {
  symbol: string
  venue: string
  name: string
  timeframes: string[]
}

// The category tabs from TradingView's symbol search, mapped to our watchGroups
// ids so a symbol's class decides its tab. 'all' shows everything.
const TABS: { id: string; label: string }[] = [
  { id: 'all', label: 'All' },
  { id: 'stocks', label: 'Stocks' },
  { id: 'crypto', label: 'Crypto' },
  { id: 'fx', label: 'Forex' },
  { id: 'indices', label: 'Indices' },
]

const rowFrom = (e: SymbolEntry): Row => ({
  symbol: e.symbol,
  venue: e.venue,
  name: e.venue ? e.venue.charAt(0).toUpperCase() + e.venue.slice(1) : '',
  timeframes: e.timeframes ?? [],
})

export function SymbolSearch({ recent, onPick, onClose }: Props) {
  const [q, setQ] = useState('')
  const [tab, setTab] = useState('all')
  // The catalogue head, fetched once, shown when the query is empty.
  const [catalogue, setCatalogue] = useState<Row[]>([])
  // Debounced server search results for a non-empty query.
  const [hits, setHits] = useState<Row[]>([])
  const [loading, setLoading] = useState(false)
  const inputRef = useRef<HTMLInputElement>(null)

  // One client for the modal's lifetime, built from the saved connection — the
  // same server the rest of the terminal talks to.
  const client = useMemo(() => new QuantClient(loadConnection()), [])

  useEffect(() => {
    inputRef.current?.focus()
  }, [])

  const typed = q.trim()

  // The catalogue head backs the empty-query view (alongside recents). Failure
  // is non-fatal: the recent list still shows, so the picker degrades to what
  // the user has already looked at rather than going blank.
  useEffect(() => {
    let live = true
    client
      .symbols()
      .then((s) => {
        if (live) setCatalogue(s.map(rowFrom))
      })
      .catch(() => {
        if (live) setCatalogue([])
      })
    return () => {
      live = false
    }
  }, [client])

  // Debounced type-ahead. A per-request token drops stale responses so a slow
  // earlier query can't overwrite a newer one.
  useEffect(() => {
    if (!typed) {
      setHits([])
      setLoading(false)
      return
    }
    let live = true
    setLoading(true)
    const handle = setTimeout(() => {
      client
        .search(typed)
        .then((r) => {
          if (live) {
            setHits(r.map(rowFrom))
            setLoading(false)
          }
        })
        .catch(() => {
          if (live) {
            setHits([])
            setLoading(false)
          }
        })
    }, 180)
    return () => {
      live = false
      clearTimeout(handle)
    }
  }, [client, typed])

  // Empty query -> recents first (de-duped), then the rest of the catalogue.
  // Non-empty -> the server's ranked matches. Either way the asset-class tab
  // filters client-side via groupFor.
  const results = useMemo(() => {
    let rows: Row[]
    if (!typed) {
      const seen = new Set<string>()
      const recentRows: Row[] = recent.map((s) => ({
        symbol: s,
        venue: '',
        name: 'Recent',
        timeframes: [],
      }))
      recent.forEach((s) => seen.add(s))
      rows = [...recentRows, ...catalogue.filter((r) => !seen.has(r.symbol))]
    } else {
      rows = hits
    }
    return rows.filter((r) => tab === 'all' || groupFor(r.symbol).id === tab)
  }, [typed, recent, catalogue, hits, tab])

  const commit = (s: string) => {
    if (s) onPick(s)
  }

  return (
    <div className="modal-backdrop" onClick={onClose}>
      <div className="modal symbol-modal" onClick={(e) => e.stopPropagation()}>
        <div className="symbol-search-head">
          <span className="ss-icon">🔍</span>
          <input
            ref={inputRef}
            className="symbol-search-input"
            placeholder="Search"
            value={q}
            spellCheck={false}
            onChange={(e) => setQ(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === 'Enter') commit(results[0]?.symbol ?? typed.toUpperCase())
              if (e.key === 'Escape') onClose()
            }}
          />
          {q && (
            <button className="ss-clear" title="Clear" onClick={() => setQ('')}>
              ✕
            </button>
          )}
          <button className="ss-close" title="Close" onClick={onClose}>
            ✕
          </button>
        </div>

        <div className="symbol-tabs">
          {TABS.map((t) => (
            <button
              key={t.id}
              className={`ss-tab ${tab === t.id ? 'active' : ''}`}
              onClick={() => setTab(t.id)}
            >
              {t.label}
            </button>
          ))}
        </div>

        <ul className="symbol-results">
          {results.map((r, idx) => (
            <li
              key={`${r.symbol}-${r.venue}-${idx}`}
              className="symbol-result"
              onClick={() => commit(r.symbol)}
            >
              <span className="sr-symbol">{r.symbol}</span>
              <span className="sr-name">{r.name}</span>
              <span className="sr-meta">
                <span className="sr-type">{groupFor(r.symbol).label.toLowerCase()}</span>
                {r.venue && <span className="sr-exchange">{r.venue}</span>}
              </span>
            </li>
          ))}
          {typed && !loading && !results.some((r) => r.symbol === typed.toUpperCase()) && (
            <li className="symbol-result" onClick={() => commit(typed.toUpperCase())}>
              <span className="sr-symbol">{typed.toUpperCase()}</span>
              <span className="sr-name">Use as typed</span>
              <span className="sr-meta">
                <span className="sr-type">symbol</span>
              </span>
            </li>
          )}
          {loading && results.length === 0 && <li className="empty">Searching…</li>}
          {!typed && results.length === 0 && <li className="empty">Type to search</li>}
        </ul>
      </div>
    </div>
  )
}
