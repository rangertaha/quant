import type { Account, Bot } from '../types'
import { ApiError } from '../lib/api'

interface Props {
  account: Account | undefined
  bots: Bot[] | undefined
  error: Error | undefined
  /** The bots poll's own error — a separate request from the account poll, so
   * it can fail independently (e.g. after logout) while `error` stays clear,
   * otherwise the bot list keeps rendering stale data with no indication
   * anything is wrong (same pattern as OrderPanel/RhaiPanel's botsError gate). */
  botsError: Error | undefined
}

function isAuthErr(e: Error | undefined) {
  return e instanceof ApiError && (e.code === 'NO_TOKEN' || e.status === 401)
}

export function AccountPanel({ account, bots, error, botsError }: Props) {
  const authNeeded = isAuthErr(error) || isAuthErr(botsError)

  return (
    <div className="panel account-panel">
      <div className="panel-header">Account</div>
      {authNeeded ? (
        <div className="panel-note">Set an API token in Settings to view account & bots.</div>
      ) : error ? (
        <div className="panel-error">{error.message}</div>
      ) : (
        <>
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
          <div className="panel-subheader">Bots</div>
          {botsError ? (
            <div className="panel-error">{botsError.message}</div>
          ) : (
            <div className="bot-list">
              {(bots ?? []).map((b) => (
                <div key={b.name} className="bot-row">
                  <div className="bot-main">
                    <span className="bot-name">{b.name}</span>
                    <span className={`badge state-${b.state.toLowerCase()}`}>{b.state}</span>
                  </div>
                  <div className="bot-meta">
                    <span>{b.instrument}</span>
                    <span>pos {b.position}</span>
                    <span>{b.sleeve}</span>
                  </div>
                </div>
              ))}
              {bots && bots.length === 0 && <div className="empty">No bots running</div>}
            </div>
          )}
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
