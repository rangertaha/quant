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
 * usePolling) so a symbol removed mid-flight can't resurrect its quote. A
 * `seq` ref additionally orders overlapping ticks WITHIN one arming — the
 * interval never awaits `load`, so a slow tick can still be in flight when
 * the next one fires; without `seq`, whichever response resolved last won,
 * regardless of which tick was actually more recent (the same class of bug
 * usePolling.ts documents and guards against).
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

  const seq = useRef(0)

  useEffect(() => {
    const gen = ++generation.current

    const load = async () => {
      const mine = ++seq.current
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
      if (gen !== generation.current || mine !== seq.current) return
      setQuotes(Object.fromEntries(entries.filter((e): e is [string, Quote] => e !== null)))
    }

    load()
    const id = intervalMs > 0 ? setInterval(load, intervalMs) : undefined
    return () => {
      generation.current += 1
      if (id) clearInterval(id)
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [client, key, venue, intervalMs])

  return quotes
}
