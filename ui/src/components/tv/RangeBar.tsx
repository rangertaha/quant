export type Range = '1D' | '5D' | '1M' | '3M' | '6M' | 'YTD' | '1Y' | '5Y' | 'All'

const RANGES: Range[] = ['1D', '5D', '1M', '3M', '6M', 'YTD', '1Y', '5Y', 'All']

interface Props {
  range: Range
  onRange: (r: Range) => void
  /** Jump the chart to a date (YYYY-MM-DD). */
  onGoToDate: (date: string) => void
}

/**
 * TradingView's bottom range selector + go-to-date. The ranges are a control —
 * App maps the choice to a `from` date for the /bars query (see rangeToFrom),
 * which is why 'All' returns no lower bound. Go-to-date scrolls the chart.
 */
export function RangeBar({ range, onRange, onGoToDate }: Props) {
  return (
    <div className="range-bar">
      {RANGES.map((r) => (
        <button
          key={r}
          className={`range-btn ${r === range ? 'active' : ''}`}
          onClick={() => onRange(r)}
        >
          {r}
        </button>
      ))}
      <span className="range-spacer" />
      <label className="range-goto" title="Go to date">
        <span className="range-goto-icon">📅</span>
        <input
          type="date"
          className="range-date"
          onChange={(e) => e.target.value && onGoToDate(e.target.value)}
        />
      </label>
    </div>
  )
}

/** Lower bound (YYYY-MM-DD) for a range, relative to today; `undefined` = all. */
export function rangeToFrom(range: Range, now: Date = new Date()): string | undefined {
  const d = new Date(now)
  switch (range) {
    case '1D':
      d.setDate(d.getDate() - 1)
      break
    case '5D':
      d.setDate(d.getDate() - 5)
      break
    case '1M':
      d.setMonth(d.getMonth() - 1)
      break
    case '3M':
      d.setMonth(d.getMonth() - 3)
      break
    case '6M':
      d.setMonth(d.getMonth() - 6)
      break
    case 'YTD':
      return `${now.getFullYear()}-01-01`
    case '1Y':
      d.setFullYear(d.getFullYear() - 1)
      break
    case '5Y':
      d.setFullYear(d.getFullYear() - 5)
      break
    case 'All':
      return undefined
  }
  // Format from LOCAL date parts, matching how the range was subtracted (local)
  // and the YTD case above. `toISOString()` is UTC, so for users west of UTC in
  // the evening it shifted the `from` bound a day off.
  const mm = String(d.getMonth() + 1).padStart(2, '0')
  const dd = String(d.getDate()).padStart(2, '0')
  return `${d.getFullYear()}-${mm}-${dd}`
}
