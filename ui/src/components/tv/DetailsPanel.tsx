import type { Crosshair } from '../../lib/chartConfig'
import type { BarsResponse } from '../../types'

interface Props {
  symbol: string
  data: BarsResponse | undefined
  hover: Crosshair | undefined
}

function fmt(n?: number): string {
  if (n == null) return '—'
  return n.toLocaleString(undefined, { maximumFractionDigits: 8 })
}

// Right-panel "Details": OHLCV under the crosshair, else the latest bar, plus a
// session change readout.
export function DetailsPanel({ symbol, data, hover }: Props) {
  const bars = data?.bars ?? []
  const last = bars[bars.length - 1]
  const first = bars[0]
  const show = hover ?? last
  const changeAbs = last && first ? last.close - first.open : undefined
  const changePct = last && first && first.open ? ((last.close - first.open) / first.open) * 100 : undefined
  const up = (changeAbs ?? 0) >= 0

  return (
    <div className="details">
      <div className="details-symbol">{symbol}</div>
      {changeAbs !== undefined && (
        <div className={`details-change ${up ? 'up' : 'down'}`}>
          {up ? '+' : ''}
          {fmt(changeAbs)} ({up ? '+' : ''}
          {changePct?.toFixed(2)}%)
        </div>
      )}
      <div className="ohlc-grid">
        <Cell label="O" value={fmt(show?.open)} />
        <Cell label="H" value={fmt(show?.high)} />
        <Cell label="L" value={fmt(show?.low)} />
        <Cell label="C" value={fmt(show?.close)} />
        <Cell label="Vol" value={fmt(show?.volume)} wide />
      </div>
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
