// Connection settings for the quant server. Persisted to localStorage so the
// terminal reconnects to the same server on next launch.
//
// The bearer token is bootstrap material (see src/server/http.rs): it is stored
// locally only, never sent anywhere but the configured server's Authorization
// header.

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
