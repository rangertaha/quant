import { useCallback, useEffect, useRef, useState } from 'react'

export interface Poll<T> {
  data: T | undefined
  error: Error | undefined
  loading: boolean
  refresh: () => void
}

/**
 * Re-run an async fetcher on an interval and expose {data, error, loading}.
 *
 * `deps` re-arms the poll when the connection or query params change. Set
 * `intervalMs` to 0 to fetch once with no polling.
 */
export function usePolling<T>(
  fetcher: () => Promise<T>,
  intervalMs: number,
  deps: unknown[],
): Poll<T> {
  const [data, setData] = useState<T>()
  const [error, setError] = useState<Error>()
  const [loading, setLoading] = useState(false)
  // A monotonic token identifying the current arming. Each fetch captures the
  // value live at its start; the effect cleanup bumps it. A response is applied
  // only if its token still matches — so a request left in flight when `deps`
  // change (or on unmount) cannot overwrite the newer arming's data. Without
  // this, switching symbol BTC→ETH while the BTC request is pending would land
  // BTC's bars into the ETH view once it resolved.
  const generation = useRef(0)
  // Keep the latest fetcher without making it a dep of the effect.
  const fetcherRef = useRef(fetcher)
  fetcherRef.current = fetcher

  // Orders fetches WITHIN one arming: the interval never awaits `run`, so a
  // response slower than the interval overlaps the next tick's request. Each
  // run takes a fresh sequence number and only the latest may land — without
  // this, whichever overlapping response resolved last won, order be damned.
  // (`generation` is the cross-arming guard: a deps change invalidates every
  // fetch still in flight from the previous arming.)
  const seq = useRef(0)

  const run = useCallback(async () => {
    const gen = generation.current
    const mine = ++seq.current
    setLoading(true)
    try {
      const result = await fetcherRef.current()
      if (gen === generation.current && mine === seq.current) {
        setData(result)
        setError(undefined)
      }
    } catch (e) {
      if (gen === generation.current && mine === seq.current) setError(e as Error)
    } finally {
      if (gen === generation.current && mine === seq.current) setLoading(false)
    }
  }, [])

  useEffect(() => {
    run()
    const id = intervalMs > 0 ? setInterval(run, intervalMs) : undefined
    return () => {
      // Invalidate any fetch still in flight from this arming.
      generation.current += 1
      if (id) clearInterval(id)
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [run, intervalMs, ...deps])

  return { data, error, loading, refresh: run }
}
