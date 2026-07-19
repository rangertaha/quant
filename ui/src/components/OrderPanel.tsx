import { useState } from 'react'
import type { Action, Bot, Command } from '../types'
import { QuantClient } from '../lib/api'

interface Props {
  client: QuantClient
  bots: Bot[] | undefined
  onDone: () => void
}

const ACTIONS: { action: Action; label: string; danger?: boolean }[] = [
  { action: 'pause', label: 'Pause' },
  { action: 'resume', label: 'Resume' },
  { action: 'flatten', label: 'Flatten', danger: true },
  { action: 'kill', label: 'Kill', danger: true },
  { action: 'release', label: 'Release' },
]

export function OrderPanel({ client, bots, onDone }: Props) {
  const [target, setTarget] = useState<string>('__all__')
  const [reason, setReason] = useState('')
  const [dryRun, setDryRun] = useState(true)
  const [busy, setBusy] = useState<Action | null>(null)
  const [result, setResult] = useState<string>()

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
      select: target === '__all__' ? { all: true } : { bots: [target] },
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
        <select className="input" value={target} onChange={(e) => setTarget(e.target.value)}>
          <option value="__all__">All bots</option>
          {(bots ?? []).map((b) => (
            <option key={b.name} value={b.name}>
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
