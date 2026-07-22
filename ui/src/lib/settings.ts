// Connection settings for the quant server. Persisted to localStorage so the
// terminal reconnects to the same server on next launch.
//
// The bearer token is bootstrap material (see src/server/http.rs): stored
// locally, never sent anywhere but the configured server's Authorization header.
//
// SECURITY: localStorage is readable by any script running in this origin, so a
// token kept here is exposed to any XSS. In the Tauri desktop build the origin
// is a local bundle behind a strict CSP with no remote content (see
// src-tauri/tauri.conf.json), which makes this an accepted bootstrap tradeoff.
// The plain-browser build has no such isolation — treat it as DEV-ONLY, or put
// the server behind a trusted origin and rotate the token regularly.

export interface Connection {
  baseUrl: string
  token: string
}

const KEY = 'quant.connection'

const DEFAULT: Connection = {
  baseUrl: 'http://127.0.0.1:8080',
  token: '',
}

export function loadConnection(): Connection {
  try {
    const raw = localStorage.getItem(KEY)
    if (!raw) return { ...DEFAULT }
    const parsed = JSON.parse(raw) as Partial<Connection>
    return { ...DEFAULT, ...parsed }
  } catch {
    return { ...DEFAULT }
  }
}

export function saveConnection(conn: Connection): void {
  // Normalize: drop a trailing slash so path joins are clean.
  const baseUrl = conn.baseUrl.replace(/\/+$/, '')
  localStorage.setItem(KEY, JSON.stringify({ ...conn, baseUrl }))
}

/** Remove the stored connection entirely (next load returns the defaults).
 * Owned here so the storage key stays private to this module. */
export function clearConnection(): void {
  localStorage.removeItem(KEY)
}
