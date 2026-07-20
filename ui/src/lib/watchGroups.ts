// Watchlist grouping registry — mirrors TradingView's sectioned watchlist
// (INDICES / STOCKS / CRYPTO / …). Extensible: add a group with a `match`
// predicate and symbols route to the first matching group; `other` is the
// catch-all so every symbol always lands somewhere.

export interface WatchGroup {
  id: string
  label: string
  /** First group whose predicate returns true claims the symbol. */
  match: (symbol: string) => boolean
}

// A handful of well-known crypto bases so bare tickers (BTC, ETH) still group
// as crypto even without a quote suffix.
const CRYPTO_BASES = new Set([
  'BTC', 'ETH', 'SOL', 'XRP', 'ADA', 'DOGE', 'AVAX', 'DOT', 'LINK', 'MATIC',
  'LTC', 'BCH', 'ATOM', 'UNI', 'XLM', 'ALGO', 'NEAR', 'FIL', 'APT', 'ARB',
])

const CRYPTO_QUOTE = /-(USD|USDT|USDC|USDD|DAI|EUR|GBP|BTC|ETH)$/i
const INDEX_SYMBOLS = new Set(['SPX', 'NDX', 'DJI', 'VIX', 'RUT', 'SPX500', 'US30', 'NAS100'])

function base(symbol: string): string {
  return symbol.split(/[-/]/)[0].toUpperCase()
}

// Ordered — most specific first, catch-all last.
export const WATCH_GROUPS: WatchGroup[] = [
  {
    id: 'crypto',
    label: 'CRYPTO',
    match: (s) => CRYPTO_QUOTE.test(s) || CRYPTO_BASES.has(base(s)),
  },
  {
    id: 'fx',
    label: 'FOREX',
    match: (s) => s.includes('/'),
  },
  {
    id: 'indices',
    label: 'INDICES',
    match: (s) => INDEX_SYMBOLS.has(s.toUpperCase()),
  },
  {
    id: 'stocks',
    label: 'STOCKS',
    // Plain alphabetic ticker (AAPL, TSLA) with no separator.
    match: (s) => /^[A-Z]{1,5}$/i.test(s),
  },
  {
    id: 'other',
    label: 'OTHER',
    match: () => true,
  },
]

/** The group a symbol belongs to (always resolves — `other` is the fallback). */
export function groupFor(symbol: string): WatchGroup {
  return WATCH_GROUPS.find((g) => g.match(symbol)) ?? WATCH_GROUPS[WATCH_GROUPS.length - 1]
}

export interface GroupedSymbols {
  group: WatchGroup
  symbols: string[]
}

/**
 * Partition symbols into their groups, preserving each symbol's original order
 * within its group and dropping groups that ended up empty. Group order follows
 * WATCH_GROUPS so the sections are stable across renders.
 */
export function groupSymbols(symbols: string[]): GroupedSymbols[] {
  const byId = new Map<string, string[]>()
  for (const s of symbols) {
    const g = groupFor(s)
    const list = byId.get(g.id) ?? []
    list.push(s)
    byId.set(g.id, list)
  }
  return WATCH_GROUPS.filter((g) => byId.has(g.id)).map((group) => ({
    group,
    symbols: byId.get(group.id)!,
  }))
}
