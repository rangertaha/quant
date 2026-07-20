import { useEffect, useMemo, useRef, useState } from 'react'
import { groupFor } from '../../lib/watchGroups'

interface Props {
  recent: string[]
  onPick: (symbol: string) => void
  onClose: () => void
}

// A small built-in instrument pool spanning asset classes so the category tabs
// have content. A real venue `/instruments` endpoint (backlog) would replace
// this — the component is already shaped for richer rows.
interface Instrument {
  symbol: string
  name: string
  exchange: string
}

const POOL: Instrument[] = [
  { symbol: 'BTC-USD', name: 'Bitcoin / U.S. Dollar', exchange: 'Coinbase' },
  { symbol: 'ETH-USD', name: 'Ethereum / U.S. Dollar', exchange: 'Coinbase' },
  { symbol: 'SOL-USD', name: 'Solana / U.S. Dollar', exchange: 'Coinbase' },
  { symbol: 'XRP-USD', name: 'XRP / U.S. Dollar', exchange: 'Coinbase' },
  { symbol: 'ADA-USD', name: 'Cardano / U.S. Dollar', exchange: 'Coinbase' },
  { symbol: 'DOGE-USD', name: 'Dogecoin / U.S. Dollar', exchange: 'Coinbase' },
  { symbol: 'AVAX-USD', name: 'Avalanche / U.S. Dollar', exchange: 'Coinbase' },
  { symbol: 'LINK-USD', name: 'Chainlink / U.S. Dollar', exchange: 'Coinbase' },
  { symbol: 'DOT-USD', name: 'Polkadot / U.S. Dollar', exchange: 'Coinbase' },
  { symbol: 'BTC-USD', name: 'Bitcoin / U.S. Dollar', exchange: 'Kraken' },
  { symbol: 'AAPL', name: 'Apple Inc.', exchange: 'NASDAQ' },
  { symbol: 'TSLA', name: 'Tesla, Inc.', exchange: 'NASDAQ' },
  { symbol: 'NFLX', name: 'Netflix, Inc.', exchange: 'NASDAQ' },
  { symbol: 'SPX', name: 'S&P 500 Index', exchange: 'SP' },
  { symbol: 'NDX', name: 'Nasdaq 100 Index', exchange: 'NASDAQ' },
  { symbol: 'EUR/USD', name: 'Euro / U.S. Dollar', exchange: 'FX' },
]

// The category tabs from TradingView's symbol search, mapped to our watchGroups
// ids so a symbol's class decides its tab. 'all' shows everything.
const TABS: { id: string; label: string }[] = [
  { id: 'all', label: 'All' },
  { id: 'stocks', label: 'Stocks' },
  { id: 'crypto', label: 'Crypto' },
  { id: 'fx', label: 'Forex' },
  { id: 'indices', label: 'Indices' },
]

export function SymbolSearch({ recent, onPick, onClose }: Props) {
  const [q, setQ] = useState('')
  const [tab, setTab] = useState('all')
  const inputRef = useRef<HTMLInputElement>(null)

  useEffect(() => {
    inputRef.current?.focus()
  }, [])

  const typed = q.trim().toUpperCase()

  const results = useMemo(() => {
    // Recent symbols first, de-duped against the pool, as lightweight rows.
    const recentRows: Instrument[] = recent.map((s) => ({ symbol: s, name: 'Recent', exchange: '' }))
    const seen = new Set(recent)
    const pool = POOL.filter((i) => !seen.has(i.symbol) || i.exchange)
    return [...recentRows, ...pool]
      .filter((i) => tab === 'all' || groupFor(i.symbol).id === tab)
      .filter(
        (i) =>
          !typed ||
          i.symbol.toUpperCase().includes(typed) ||
          i.name.toUpperCase().includes(typed),
      )
  }, [recent, tab, typed])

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
              if (e.key === 'Enter') commit(results[0]?.symbol ?? typed)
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
          {results.map((i, idx) => (
            <li
              key={`${i.symbol}-${i.exchange}-${idx}`}
              className="symbol-result"
              onClick={() => commit(i.symbol)}
            >
              <span className="sr-symbol">{i.symbol}</span>
              <span className="sr-name">{i.name}</span>
              <span className="sr-meta">
                <span className="sr-type">{groupFor(i.symbol).label.toLowerCase()}</span>
                {i.exchange && <span className="sr-exchange">{i.exchange}</span>}
              </span>
            </li>
          ))}
          {typed && !results.some((i) => i.symbol === typed) && (
            <li className="symbol-result" onClick={() => commit(typed)}>
              <span className="sr-symbol">{typed}</span>
              <span className="sr-name">Use as typed</span>
              <span className="sr-meta">
                <span className="sr-type">symbol</span>
              </span>
            </li>
          )}
          {results.length === 0 && !typed && <li className="empty">Type to search</li>}
        </ul>
      </div>
    </div>
  )
}
