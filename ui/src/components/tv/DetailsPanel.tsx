import type { Crosshair } from '../../lib/chartConfig'
import type { BarsResponse, Venue } from '../../types'
import { changePctSuffix } from '../../lib/changeFormat'

interface Props {
  symbol: string
  venue: Venue
  data: BarsResponse | undefined
  hover: Crosshair | undefined
}

function fmt(n?: number): string {
  if (n == null) return '—'
  return n.toLocaleString(undefined, { maximumFractionDigits: 8 })
}

function fmtCompact(n?: number): string {
  if (n == null) return '—'
  return n.toLocaleString(undefined, { notation: 'compact', maximumFractionDigits: 2 })
}

// Right-panel "Details": a TradingView-style instrument card. Big last price +
// session change up top, then a day-range meter (where the current close sits
// between the session low/high) and an O/H/L/C/Vol stat grid. Follows the
// crosshair when hovering, else the latest bar.
export function DetailsPanel({ symbol, venue, data, hover }: Props) {
  const bars = data?.bars ?? []
  const last = bars[bars.length - 1]
  const prev = bars[bars.length - 2]
  const show = hover ?? last

  // Session change: latest close vs the previous bar's close.
  const changeAbs = last && prev ? last.close - prev.close : undefined
  const changePct = changeAbs != null && prev?.close ? (changeAbs / prev.close) * 100 : undefined
  const up = (changeAbs ?? 0) >= 0

  // Where the shown close sits within its own low→high span (0–100%).
  const lo = show?.low
  const hi = show?.high
  const cl = show?.close
  const span = lo != null && hi != null ? hi - lo : 0
  const pos = lo != null && cl != null && span > 0 ? ((cl - lo) / span) * 100 : 50

  // Range statistics over the loaded bars (a client-side stand-in for the
  // scanner metadata TradingView shows — no backend route needed).
  const first = bars[0]
  const periodHigh = bars.length ? bars.reduce((m, b) => Math.max(m, b.high), -Infinity) : undefined
  const periodLow = bars.length ? bars.reduce((m, b) => Math.min(m, b.low), Infinity) : undefined
  const perf =
    first && last && first.close ? ((last.close - first.close) / first.close) * 100 : undefined
  const avgVol = bars.length ? bars.reduce((a, b) => a + b.volume, 0) / bars.length : undefined

  return (
    <div className="details">
      <div className="details-head">
        <div className="details-symbol">{symbol}</div>
        <div className="details-venue">{venue}</div>
      </div>

      {last && (
        <div className="details-price-row">
          <span className="details-price mono">{fmt(last.close)}</span>
          {changeAbs !== undefined && (
            <span className={`details-change ${up ? 'up' : 'down'}`}>
              {up ? '▲' : '▼'} {up ? '+' : ''}
              {fmt(changeAbs)}
              {changePctSuffix(changePct)}
            </span>
          )}
        </div>
      )}

      {show && span > 0 && (
        <div className="day-range">
          <span className="dr-end mono">{fmt(show.low)}</span>
          <div className="dr-track">
            <div className="dr-marker" style={{ left: `${Math.min(100, Math.max(0, pos))}%` }} />
          </div>
          <span className="dr-end mono">{fmt(show.high)}</span>
        </div>
      )}

      <div className="ohlc-grid">
        <Cell label="Open" value={fmt(show?.open)} />
        <Cell label="High" value={fmt(show?.high)} />
        <Cell label="Low" value={fmt(show?.low)} />
        <Cell label="Close" value={fmt(show?.close)} />
        <Cell label="Volume" value={fmtCompact(show?.volume)} wide />
      </div>

      {bars.length > 1 && (
        <>
          <div className="details-section">Loaded range</div>
          <div className="ohlc-grid">
            <Cell label="Range high" value={fmt(periodHigh)} />
            <Cell label="Range low" value={fmt(periodLow)} />
            <Cell
              label="Performance"
              value={perf != null ? `${perf >= 0 ? '+' : ''}${perf.toFixed(2)}%` : '—'}
            />
            <Cell label="Avg volume" value={fmtCompact(avgVol)} />
          </div>
        </>
      )}

      {!last && <div className="empty">No data</div>}
    </div>
  )
}

function Cell({ label, value, wide }: { label: string; value: string; wide?: boolean }) {
  return (
    <div className={`ohlc-cell ${wide ? 'wide' : ''}`}>
      <span className="ohlc-label">{label}</span>
      <span className="ohlc-value mono">{value}</span>
    </div>
  )
}
