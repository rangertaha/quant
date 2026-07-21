// TradingView's far-right vertical icon strip. Icons whose `tab` matches a
// right-panel tab key select that panel (controlled by App); `soon` entries are
// placeholders for features not yet wired (alerts, calendar, news) and render
// dimmed + disabled. Extend by adding an entry — no other file changes needed.

export interface RailItem {
  id: string
  glyph: string
  title: string
  /** Right-panel tab key this icon activates, if any. */
  tab?: string
  soon?: boolean
}

export const RIGHT_RAIL: RailItem[] = [
  { id: 'watch', glyph: '★', title: 'Watchlist', tab: 'watch' },
  { id: 'details', glyph: 'ⓘ', title: 'Details', tab: 'details' },
  { id: 'objects', glyph: '🗂', title: 'Objects', tab: 'objects' },
  { id: 'alerts', glyph: '⏰', title: 'Alerts', tab: 'alerts' },
  { id: 'bots', glyph: '🤖', title: 'Bots', tab: 'bots' },
  { id: 'calendar', glyph: '📅', title: 'Calendar (soon)', soon: true },
  { id: 'news', glyph: '📰', title: 'News (soon)', soon: true },
]

interface Props {
  active: string
  onSelect: (tab: string) => void
}

export function RightRail({ active, onSelect }: Props) {
  return (
    <div className="right-rail">
      {RIGHT_RAIL.map((item) => (
        <button
          key={item.id}
          className={`rrail-btn ${item.tab && item.tab === active ? 'active' : ''} ${
            item.soon ? 'soon' : ''
          }`}
          title={item.title}
          disabled={item.soon}
          onClick={() => item.tab && onSelect(item.tab)}
        >
          {item.glyph}
        </button>
      ))}
    </div>
  )
}
