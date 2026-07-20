import { useEffect, useRef, useState } from 'react'
import type { QuantClient } from './api'
import type { Venue } from '../types'

export interface Quote {
  last?: number
  changeAbs?: number
  changePct?: number
}

/**
 * Fetch a lightweight last-price + session-change quote for each watchlist
 * symbol by reading its most recent daily bars. One request per symbol per
 * poll — fine for a handful of symbols; the fetch is batched with Promise.all
 * and stale responses are dropped by generation token (same pattern as
 * usePolling) so a symbol removed mid-flight can't resurrect its quote.
 *
 * Change is close-vs-previous-close over the `1d` series, matching what the
 * chart's own legend shows for the active symbol.
 */
export function useQuotes(
  client: QuantClient,
  symbols: string[],
  venue: Venue,
  intervalMs = 30_000,
): Record<string, Quote> {
  const [quotes, setQuotes] = useState<Record<string, Quote>>({})
  const generation = useRef(0)
  // Stable key so the effect re-arms only when the actual set changes, not on
  // every parent render that produces a new array identity.
  const key = symbols.join(',')

  useEffect(() => {
    const gen = ++generation.current
    let cancelled = false

    const load = async () => {
      const entries = await Promise.all(
        symbols.map(async (symbol): Promise<[string, Quote] | null> => {
          try {
            const res = await client.bars(symbol, '1d', venue)
            const bars = res.bars ?? []
            const last = bars[bars.length - 1]
            const prev = bars[bars.length - 2]
            if (!last) return [symbol, {}]
            const changeAbs = prev ? last.close - prev.close : undefined
            const changePct =
              changeAbs != null && prev?.close ? (changeAbs / prev.close) * 100 : undefined
            return [symbol, { last: last.close, changeAbs, changePct }]
          } catch {
            // A single symbol failing (bad ticker, venue mismatch) must not
            // blank out the others — surface it as an empty quote.
            return [symbol, {}]
          }
        }),
      )
      if (cancelled || gen !== generation.current) return
      setQuotes(Object.fromEntries(entries.filter((e): e is [string, Quote] => e !== null)))
    }

    load()
    const id = intervalMs > 0 ? setInterval(load, intervalMs) : undefined
    return () => {
      cancelled = true
      if (id) clearInterval(id)
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [client, key, venue, intervalMs])

  return quotes
}
