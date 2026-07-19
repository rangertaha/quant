import type { Poll } from '../lib/usePolling'
import { ApiError } from '../lib/api'

interface Props {
  jobs: Poll<unknown[]>
}

// Bottom-panel Jobs tab: typed background operations (POST /jobs). Read view;
// submitting jobs (backfill/verify/backtest/sweep) is a small follow-up form.
export function JobsPanel({ jobs }: Props) {
  const authNeeded =
    jobs.error instanceof ApiError && (jobs.error.code === 'NO_TOKEN' || jobs.error.status === 401)

  if (authNeeded) return <div className="panel-note">Set an API token to view jobs.</div>
  if (jobs.error) return <div className="panel-error">{jobs.error.message}</div>

  const rows = (jobs.data ?? []) as Record<string, unknown>[]
  return (
    <div className="jobs">
      {rows.length === 0 && <div className="empty">No jobs</div>}
      {rows.map((j, i) => (
        <div key={String(j.id ?? i)} className="job-row">
          <span className="mono">{String(j.id ?? '—')}</span>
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
