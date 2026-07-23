import type { BarsResponse, Timeframe, Venue } from '../../types'
import type { Crosshair } from '../../lib/chartConfig'
import { changePctSuffix } from '../../lib/changeFormat'

interface Props {
  symbol: string
  timeframe: Timeframe
  venue: Venue
  data: BarsResponse | undefined
  hover: Crosshair | undefined
}

// The TradingView on-chart legend: symbol · timeframe · venue on the first line,
// then O/H/L/C (+ session change) coloured by the bar's direction. Follows the
// crosshair when hovering, else shows the latest bar. Purely an overlay — it
// reads state, never touches the chart.
function fmt(n?: number): string {
  if (n == null) return '—'
  return n.toLocaleString(undefined, { maximumFractionDigits: 8 })
}

export function ChartLegend({ symbol, timeframe, venue, data, hover }: Props) {
  const bars = data?.bars ?? []
  const last = bars[bars.length - 1]
  const bar = hover ?? last
  if (!bar) return null

  // Direction colours the OHLC block: green when close ≥ open.
  const up = (bar.close ?? 0) >= (bar.open ?? 0)
  // Change of the DISPLAYED bar vs the bar immediately before it — the hovered
  // bar while the crosshair is active, otherwise the latest bar. Keying `base`
  // to the fixed second-to-last bar measured a hovered bar's change against the
  // wrong reference.
  const barIdx = hover ? bars.findIndex((b) => b.time === hover.time) : bars.length - 1
  const refClose = bar.close
  const base = barIdx > 0 ? bars[barIdx - 1]?.close : undefined
  const changeAbs = refClose != null && base != null ? refClose - base : undefined
  const changePct = changeAbs != null && base ? (changeAbs / base) * 100 : undefined
  const chgUp = (changeAbs ?? 0) >= 0

  return (
    <div className="chart-legend">
      <div className="legend-title">
        <span className="legend-symbol">{symbol}</span>
        <span className="legend-meta">
          {timeframe} · {venue}
        </span>
      </div>
      <div className={`legend-ohlc ${up ? 'up' : 'down'}`}>
        <span>O {fmt(bar.open)}</span>
        <span>H {fmt(bar.high)}</span>
        <span>L {fmt(bar.low)}</span>
        <span>C {fmt(bar.close)}</span>
        {changeAbs != null && (
          <span className={chgUp ? 'chg-up' : 'chg-down'}>
            {chgUp ? '+' : ''}
            {fmt(changeAbs)}
            {changePctSuffix(changePct)}
          </span>
        )}
      </div>
    </div>
  )
}
