import { useState } from 'react'
import type { Action, Bot, Command } from '../types'
import { ApiError, QuantClient } from '../lib/api'
import { ALL_BOTS_SENTINEL, decodeTarget, encodeTarget } from '../lib/orderTarget'

// Gate on the bots poll's auth error like AccountPanel does — without it the
// last authenticated fleet stayed visible after logout (stale poll data).
interface Props {
  client: QuantClient
  bots: Bot[] | undefined
  botsError: Error | undefined
  onDone: () => void
}

const ACTIONS: { action: Action; label: string; danger?: boolean }[] = [
  { action: 'pause', label: 'Pause' },
  { action: 'resume', label: 'Resume' },
  { action: 'flatten', label: 'Flatten', danger: true },
  { action: 'kill', label: 'Kill', danger: true },
  { action: 'release', label: 'Release' },
]

export function OrderPanel({ client, bots, botsError, onDone }: Props) {
  // null = "all bots"; a non-null value is always an actual bot name.
  const [target, setTarget] = useState<string | null>(null)
  const [reason, setReason] = useState('')
  const [dryRun, setDryRun] = useState(true)
  const [busy, setBusy] = useState<Action | null>(null)
  const [result, setResult] = useState<string>()

  const authNeeded =
    botsError instanceof ApiError && (botsError.code === 'NO_TOKEN' || botsError.status === 401)
  if (authNeeded) {
    return (
      <div className="panel order-panel">
        <div className="panel-header">Command</div>
        <div className="panel-note">Set an API token in Settings to send commands.</div>
      </div>
    )
  }

  const send = async (action: Action) => {
    // Non-dry-run destructive actions confirm first: both send real orders /
    // halt trading, so a stray click must not fire them.
    if (!dryRun && (action === 'kill' || action === 'flatten')) {
      const msg =
        action === 'kill'
          ? 'Kill halts all bots. Continue?'
          : 'Flatten sends market orders to close live positions. Continue?'
      if (!confirm(msg)) return
    }
    const cmd: Command = {
      action,
      dry_run: dryRun,
      reason: reason.trim() || undefined,
      select: target === null ? { all: true } : { bots: [target] },
    }
    setBusy(action)
    setResult(undefined)
    try {
      const res = await client.command(cmd)
      setResult(JSON.stringify(res, null, 2))
      onDone()
    } catch (e) {
      setResult(String(e))
    } finally {
      setBusy(null)
    }
  }

  return (
    <div className="panel order-panel">
      <div className="panel-header">Command</div>
      <label className="field">
        <span>Target</span>
        <select
          className="input"
          value={encodeTarget(target)}
          onChange={(e) => setTarget(decodeTarget(e.target.value))}
        >
          <option value={ALL_BOTS_SENTINEL}>All bots</option>
          {(bots ?? []).map((b) => (
            <option key={b.name} value={encodeTarget(b.name)}>
              {b.name}
            </option>
          ))}
        </select>
      </label>
      <label className="field">
        <span>Reason</span>
        <input
          className="input"
          value={reason}
          placeholder="optional audit note"
          onChange={(e) => setReason(e.target.value)}
        />
      </label>
      <label className="checkbox">
        <input type="checkbox" checked={dryRun} onChange={(e) => setDryRun(e.target.checked)} />
        <span>Dry run (preview, no orders)</span>
      </label>
      <div className="action-grid">
        {ACTIONS.map(({ action, label, danger }) => (
          <button
            key={action}
            className={`btn ${danger ? 'danger' : ''}`}
            disabled={busy !== null}
            onClick={() => send(action)}
          >
            {busy === action ? '…' : label}
          </button>
        ))}
      </div>
      {result && <pre className="result-box">{result}</pre>}
    </div>
  )
}
