import { useMemo } from 'react'
import type { Crosshair, IndicatorConfig } from '../../lib/chartConfig'
import { computeIndicator, indicatorById, instanceLabel } from '../../lib/indicatorRegistry'
import type { LinePoint } from '../../lib/indicators'
import type { BarsResponse, Timeframe } from '../../types'
import { changePctSuffix } from '../../lib/changeFormat'

interface Props {
  symbol: string
  timeframe: Timeframe
  data: BarsResponse | undefined
  hover: Crosshair | undefined
  indicators: IndicatorConfig
}

function fmt(n?: number): string {
  if (n == null) return '—'
  return n.toLocaleString(undefined, { maximumFractionDigits: 8 })
}

function fmtCompact(n?: number): string {
  if (n == null) return '—'
  return n.toLocaleString(undefined, { notation: 'compact', maximumFractionDigits: 2 })
}

/** Value of an ascending-by-time series at (or last before) `time`. Mirrors how
 *  the chart snaps its legend to the bar under the crosshair. */
function valueAt(points: LinePoint[], time?: number): number | undefined {
  if (time == null || points.length === 0) return undefined
  let out: number | undefined
  for (const p of points) {
    if (p.time > time) break
    out = p.value
  }
  return out
}

// Right-panel "Data Window": TradingView's label→value readout for the bar under
// the crosshair (falling back to the latest bar). Shows OHLC, the bar's change vs
// the prior close (colored), and volume — then each active indicator's value at
// the same bar. Rows are a label on the left, a right-aligned mono value.
export function DataWindowPanel({ symbol, timeframe, data, hover, indicators }: Props) {
  // Stable identity when data is absent — a fresh [] every render would defeat
  // the indicator-rows memo below (and tripped the exhaustive-deps lint).
  const bars = useMemo(() => data?.bars ?? [], [data])
  const last = bars[bars.length - 1]
  // The bar we report on: the hovered one, else the latest. `show` carries its
  // OHLCV; `idx` locates it in `bars` so we can reach the prior bar for change.
  const show = hover ?? last
  const shownTime = hover?.time ?? last?.time
  const idx = hover?.time != null ? bars.findIndex((b) => b.time === hover.time) : bars.length - 1
  const prev = idx > 0 ? bars[idx - 1] : undefined

  // Change of the shown bar's close vs the previous bar's close (abs + %).
  const changeAbs = show?.close != null && prev ? show.close - prev.close : undefined
  const changePct = changeAbs != null && prev?.close ? (changeAbs / prev.close) * 100 : undefined
  const up = (changeAbs ?? 0) >= 0

  // Each active indicator's value(s) at the shown bar. Computed client-side from
  // the same registry the chart draws from (display-only — see indicators.ts).
  const rows = useMemo(() => {
    return indicators.items.flatMap((item) => {
      const def = indicatorById(item.defId)
      if (!def) return []
      const series = computeIndicator(def, bars, item.params)
      const base = instanceLabel(def, item.params)
      return series.map((s) => ({
        key: `${item.instanceId}:${s.key}`,
        // Single-line indicators keep just their label; composite ones append the
        // series name (e.g. "MACD 12 26 9 signal") to disambiguate the rows.
        label: series.length > 1 ? `${base} ${s.key}` : base,
        color: s.color,
        value: fmt(valueAt(s.points, shownTime)),
      }))
    })
  }, [indicators, bars, shownTime])

  return (
    <div className="data-window">
      <div className="dw-head">
        <span className="dw-symbol">{symbol}</span>
        <span className="dw-timeframe">{timeframe}</span>
      </div>

      <div className="dw-section-title">Price</div>
      <Row label="Open" value={fmt(show?.open)} />
      <Row label="High" value={fmt(show?.high)} />
      <Row label="Low" value={fmt(show?.low)} />
      <Row label="Close" value={fmt(show?.close)} />
      <Row
        label="Change"
        value={
          changeAbs != null
            ? `${up ? '+' : ''}${fmt(changeAbs)}${changePctSuffix(changePct)}`
            : '—'
        }
        tone={changeAbs != null ? (up ? 'up' : 'down') : undefined}
      />
      <Row label="Volume" value={fmtCompact(show?.volume)} />

      {rows.length > 0 && (
        <>
          <div className="dw-section-title">Indicators</div>
          {rows.map((r) => (
            <Row key={r.key} label={r.label} value={r.value} dot={r.color} />
          ))}
        </>
      )}

      {!last && <div className="empty">No data</div>}
    </div>
  )
}

function Row({
  label,
  value,
  tone,
  dot,
}: {
  label: string
  value: string
  tone?: 'up' | 'down'
  dot?: string
}) {
  return (
    <div className="dw-row">
      <span className="dw-label">
        {dot && <span className="dw-dot" style={{ background: dot }} />}
        {label}
      </span>
      <span className={`dw-value mono ${tone ?? ''}`}>{value}</span>
    </div>
  )
}
