import type { Run } from '../types'

interface Props {
  runs: Run[] | undefined
  error: Error | undefined
}

// Runs serialize freely server-side, so pull a few well-known fields if present
// and otherwise show a compact identifier.
function label(run: Run): string {
  return (
    (run.id as string) ??
    (run.name as string) ??
    (run.strategy as string) ??
    JSON.stringify(run).slice(0, 40)
  )
}

function subtitle(run: Run): string | undefined {
  const parts: string[] = []
  if (run.symbol) parts.push(String(run.symbol))
  if (run.timeframe) parts.push(String(run.timeframe))
  if (run.created_at) parts.push(String(run.created_at))
  return parts.join(' · ') || undefined
}

export function RunsPanel({ runs, error }: Props) {
  return (
    <div className="panel runs-panel">
      <div className="panel-header">Runs</div>
      {error ? (
        <div className="panel-error">{error.message}</div>
      ) : (
        <div className="run-list">
          {(runs ?? []).map((r, i) => (
            <div key={label(r) + i} className="run-row">
              <span className="run-label">{label(r)}</span>
              {subtitle(r) && <span className="run-sub">{subtitle(r)}</span>}
            </div>
          ))}
          {runs && runs.length === 0 && <div className="empty">No runs yet</div>}
        </div>
      )}
    </div>
  )
}
