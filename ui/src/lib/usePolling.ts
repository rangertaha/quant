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
  const alive = useRef(true)
  // Keep the latest fetcher without making it a dep of the effect.
  const fetcherRef = useRef(fetcher)
  fetcherRef.current = fetcher

  const run = useCallback(async () => {
    setLoading(true)
    try {
      const result = await fetcherRef.current()
      if (alive.current) {
        setData(result)
        setError(undefined)
      }
    } catch (e) {
      if (alive.current) setError(e as Error)
    } finally {
      if (alive.current) setLoading(false)
    }
  }, [])

  useEffect(() => {
    alive.current = true
    run()
    if (intervalMs > 0) {
      const id = setInterval(run, intervalMs)
      return () => {
        alive.current = false
        clearInterval(id)
      }
    }
    return () => {
      alive.current = false
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [run, intervalMs, ...deps])

  return { data, error, loading, refresh: run }
}
