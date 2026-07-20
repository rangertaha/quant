import { useEffect, useRef } from 'react'

/**
 * Subscribe to the server's `/events` SSE stream and call `onPing` for each
 * live-run update (the ping carries `{ run: <id> }`).
 *
 * Uses the browser's native `EventSource` rather than the app's HTTP client: the
 * Tauri HTTP plugin buffers whole responses and so cannot consume an unbounded
 * stream. The server sends `Access-Control-Allow-Origin: *` on `/events` so this
 * cross-origin subscription connects. Best-effort by design — a connection error
 * is left to EventSource's own auto-reconnect, and the app's polling remains the
 * fallback, so nothing breaks if the stream never connects (e.g. plain browser
 * dev against a server that is down).
 */
export function useEventStream(baseUrl: string, onPing: (runId?: string) => void): void {
  const cb = useRef(onPing)
  cb.current = onPing

  useEffect(() => {
    if (typeof EventSource === 'undefined' || !baseUrl) return
    let es: EventSource
    try {
      es = new EventSource(`${baseUrl.replace(/\/$/, '')}/events`)
    } catch {
      return
    }
    es.onmessage = (e) => {
      let runId: string | undefined
      try {
        runId = JSON.parse(e.data)?.run
      } catch {
        // A keep-alive or unparseable ping still means "something changed".
      }
      cb.current(runId)
    }
    // On error EventSource reconnects on its own; the poll covers any gap.
    return () => es.close()
  }, [baseUrl])
}
