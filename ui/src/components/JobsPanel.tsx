import { useState } from 'react'
import type { Poll } from '../lib/usePolling'
import { ApiError, QuantClient } from '../lib/api'
import { loadConnection } from '../lib/settings'
import { TIMEFRAMES, VENUES } from '../types'

interface Props {
  jobs: Poll<unknown[]>
}

// Job launcher fields, per type. The submit body is flat: { type, ...values }
// (the server reads params["symbol"] etc.). Data jobs share symbol/venue/tf;
// backfill adds a date range. Adding a job kind is one entry here.
type FieldType = 'text' | 'venue' | 'timeframe' | 'date'
interface JobField {
  key: string
  label: string
  type: FieldType
  default?: string
  optional?: boolean
}
const SYM: JobField = { key: 'symbol', label: 'Symbol', type: 'text', default: 'BTC-USD' }
const VEN: JobField = { key: 'venue', label: 'Venue', type: 'venue' }
const TF: JobField = { key: 'timeframe', label: 'Interval', type: 'timeframe' }
const FROM: JobField = { key: 'from', label: 'From', type: 'date' }
const TO: JobField = { key: 'to', label: 'To', type: 'date', optional: true }

const JOB_FORMS: { type: string; label: string; fields: JobField[] }[] = [
  { type: 'backfill', label: 'Backfill', fields: [SYM, VEN, TF, FROM, TO] },
  { type: 'verify', label: 'Verify', fields: [SYM, VEN, TF] },
  { type: 'reconcile', label: 'Reconcile', fields: [SYM, VEN, TF] },
  { type: 'backtest', label: 'Backtest', fields: [SYM, VEN, TF] },
  { type: 'sweep', label: 'Sweep', fields: [SYM, VEN, TF] },
]

// Bottom-panel Jobs tab: the running/finished jobs plus a launcher that submits
// typed background operations (POST /jobs — backfill/verify/reconcile/backtest/
// sweep). The client is sourced fresh from the saved connection AT SUBMIT time
// (not memoized at mount) — JobsPanel is always mounted, so a mount-frozen client
// would keep the tokenless connection from first launch and reject the submit
// with NO_TOKEN even after the user signs in via Settings without a reload.
export function JobsPanel({ jobs }: Props) {
  const [open, setOpen] = useState(false)
  const [type, setType] = useState(JOB_FORMS[0].type)
  const [values, setValues] = useState<Record<string, string>>({ symbol: 'BTC-USD' })
  const [busy, setBusy] = useState(false)
  const [note, setNote] = useState<string | null>(null)

  const form = JOB_FORMS.find((f) => f.type === type)!

  const submit = async () => {
    setBusy(true)
    setNote(null)
    try {
      const body: Record<string, unknown> = { type }
      for (const f of form.fields) {
        const v = values[f.key] ?? f.default ?? ''
        if (v) body[f.key] = v
        else if (!f.optional) throw new Error(`${f.label} is required`)
      }
      // Fresh client each submit, so a token saved in Settings after mount is used.
      const client = new QuantClient(loadConnection())
      const res = await client.submitJob(body)
      setNote(`Queued ${type} (${res.id.slice(0, 8)})`)
      jobs.refresh()
    } catch (e) {
      setNote(e instanceof Error ? e.message : 'Failed to submit')
    } finally {
      setBusy(false)
    }
  }

  const authNeeded =
    jobs.error instanceof ApiError && (jobs.error.code === 'NO_TOKEN' || jobs.error.status === 401)
  const rows = (jobs.data ?? []) as Record<string, unknown>[]

  return (
    <div className="jobs">
      <div className="jobs-bar">
        <button className="chip" onClick={() => setOpen((v) => !v)}>
          {open ? '▾' : '＋'} New job
        </button>
        {note && <span className="jobs-note">{note}</span>}
      </div>

      {open && (
        <div className="job-form">
          <select className="input" value={type} onChange={(e) => setType(e.target.value)}>
            {JOB_FORMS.map((f) => (
              <option key={f.type} value={f.type}>
                {f.label}
              </option>
            ))}
          </select>
          {form.fields.map((f) => {
            const val = values[f.key] ?? f.default ?? ''
            const on = (v: string) => setValues((s) => ({ ...s, [f.key]: v }))
            if (f.type === 'venue')
              return (
                <select
                  key={f.key}
                  className="input"
                  value={val || VENUES[0]}
                  onChange={(e) => on(e.target.value)}
                >
                  {VENUES.map((v) => (
                    <option key={v}>{v}</option>
                  ))}
                </select>
              )
            if (f.type === 'timeframe')
              return (
                <select
                  key={f.key}
                  className="input"
                  value={val || '1h'}
                  onChange={(e) => on(e.target.value)}
                >
                  {TIMEFRAMES.map((t) => (
                    <option key={t}>{t}</option>
                  ))}
                </select>
              )
            return (
              <input
                key={f.key}
                className="input"
                type="text"
                placeholder={f.type === 'date' ? `${f.label} (YYYY-MM-DD)` : f.label}
                value={val}
                onChange={(e) => on(e.target.value)}
              />
            )
          })}
          <button className="btn" disabled={busy} onClick={submit}>
            {busy ? 'Submitting…' : 'Run'}
          </button>
        </div>
      )}

      {authNeeded && <div className="panel-note">Set an API token to submit and view jobs.</div>}
      {jobs.error && !authNeeded && <div className="panel-error">{jobs.error.message}</div>}
      {!jobs.error && rows.length === 0 && <div className="empty">No jobs</div>}
      {rows.map((j, i) => (
        <div key={String(j.id ?? i)} className="job-row">
          <span className="mono">{String(j.id ?? '—').slice(0, 8)}</span>
          <span className="badge">{String(j.type ?? j.kind ?? '')}</span>
          <span className="job-state">{String(j.state ?? j.status ?? '')}</span>
          {typeof j.progress === 'number' && (
            <span className="job-progress">{Math.round((j.progress as number) * 100)}%</span>
          )}
        </div>
      ))}
    </div>
  )
}
