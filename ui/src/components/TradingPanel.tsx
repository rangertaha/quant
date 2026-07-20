import { useEffect, useState } from 'react'
import type { Account } from '../types'
import { ApiError, QuantClient, type BrokerInfo } from '../lib/api'

interface Props {
  client: QuantClient
  /** The active chart symbol, from PanelContext — prefills the order ticket. */
  symbol: string
  account: Account | undefined
  error?: Error | undefined
}

type Side = 'buy' | 'sell'

/**
 * Broker/account selection plus an order ticket.
 *
 * The broker dropdown is populated from GET /brokers; the account summary reuses
 * whatever /account returns (via PanelContext). The order ticket is intentionally
 * NON-FUNCTIONAL: live order submission is unbuilt server-side (a fully-armed
 * broker still refuses to place a real order — plugins::broker::coinbase), and
 * routing an order into the single-threaded engine loop from an HTTP handler is
 * not safe to fake. Submit stays disabled with an explanatory state until a
 * risk-gated POST /orders exists. See the report / api.ts brokers() note.
 */
export function TradingPanel({ client, symbol, account, error }: Props) {
  const [brokers, setBrokers] = useState<BrokerInfo[]>([])
  const [selected, setSelected] = useState<string>('')
  const [loadErr, setLoadErr] = useState<Error>()
  const [loading, setLoading] = useState(true)

  const [side, setSide] = useState<Side>('buy')
  const [qty, setQty] = useState('')

  const authNeeded =
    (error instanceof ApiError && (error.code === 'NO_TOKEN' || error.status === 401)) ||
    (loadErr instanceof ApiError && (loadErr.code === 'NO_TOKEN' || loadErr.status === 401))

  useEffect(() => {
    let cancelled = false
    setLoading(true)
    client
      .brokers()
      .then((list) => {
        if (cancelled) return
        setBrokers(list)
        setLoadErr(undefined)
        // Default to the first connected broker (the paper broker leads the list).
        setSelected((prev) => prev || list.find((b) => b.connected)?.name || list[0]?.name || '')
      })
      .catch((e) => {
        if (!cancelled) setLoadErr(e as Error)
      })
      .finally(() => {
        if (!cancelled) setLoading(false)
      })
    return () => {
      cancelled = true
    }
  }, [client])

  const active = brokers.find((b) => b.name === selected)
  // Submission is never enabled yet — the order path is deliberately unbuilt.
  const submitDisabled = true

  return (
    <div className="panel trading-panel">
      <div className="panel-header">Trading</div>

      {authNeeded ? (
        <div className="panel-note">Set an API token in Settings to select a broker and trade.</div>
      ) : loadErr ? (
        <div className="panel-error">{loadErr.message}</div>
      ) : (
        <>
          <label className="field">
            <span>Broker / account</span>
            <select
              className="input"
              value={selected}
              onChange={(e) => setSelected(e.target.value)}
              disabled={loading}
            >
              {brokers.length === 0 && <option value="">{loading ? 'Loading…' : 'None'}</option>}
              {brokers.map((b) => (
                <option key={b.name} value={b.name}>
                  {b.name}
                  {b.paper ? ' (paper)' : ' (live)'}
                  {b.connected ? '' : ' — not connected'}
                </option>
              ))}
            </select>
          </label>

          {active && (
            <div className="bot-meta" style={{ display: 'flex', gap: 8, flexWrap: 'wrap' }}>
              <span className={`badge ${active.connected ? 'state-running' : 'state-stopped'}`}>
                {active.connected ? 'connected' : 'not connected'}
              </span>
              <span className="badge">{active.paper ? 'paper' : 'live'}</span>
              {active.kind === 'broker' && (
                <span className="badge">
                  {active.credentialsResolved ? 'creds set' : 'no creds'}
                </span>
              )}
              {active.active && <span className="badge state-running">on fleet</span>}
            </div>
          )}

          <div className="panel-subheader">Account</div>
          {error ? (
            <div className="panel-error">{error.message}</div>
          ) : (
            <div className="stat-grid">
              <Stat label="Equity" value={account?.equity} />
              <Stat label="Allocated" value={account?.allocated} />
              <Stat label="Exposure" value={account?.exposure} />
              <Stat
                label="Kill switch"
                value={account ? (account.kill_switch ? 'ARMED' : 'off') : undefined}
                danger={account?.kill_switch}
              />
            </div>
          )}

          <div className="panel-subheader">Order ticket</div>
          <div className="stat-grid" style={{ gridTemplateColumns: '1fr 1fr' }}>
            <label className="field">
              <span>Symbol</span>
              <input className="input" value={symbol} readOnly title="From the active chart" />
            </label>
            <label className="field">
              <span>Side</span>
              <select
                className="input"
                value={side}
                onChange={(e) => setSide(e.target.value as Side)}
              >
                <option value="buy">Buy</option>
                <option value="sell">Sell</option>
              </select>
            </label>
          </div>
          <label className="field">
            <span>Quantity</span>
            <input
              className="input"
              inputMode="decimal"
              value={qty}
              placeholder="0.00"
              onChange={(e) => setQty(e.target.value)}
            />
          </label>

          <button
            className={`btn ${side === 'sell' ? 'danger' : ''}`}
            disabled={submitDisabled}
            title="Order placement is not yet wired"
          >
            {side === 'buy' ? 'Buy' : 'Sell'} {symbol}
          </button>
          <div className="panel-note">
            Order placement is not yet wired. Live submission is unbuilt server-side and cannot be
            routed safely from here — use the Command panel (flatten / kill) to act on running
            positions. The broker selector and account summary above are live.
          </div>
        </>
      )}
    </div>
  )
}

function Stat({ label, value, danger }: { label: string; value?: string; danger?: boolean }) {
  return (
    <div className="stat">
      <div className="stat-label">{label}</div>
      <div className={`stat-value ${danger ? 'danger' : ''}`}>{value ?? '—'}</div>
    </div>
  )
}
