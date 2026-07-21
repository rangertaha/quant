// AuthProvider — the session's server connection + auth state as a React
// provider (the providers layer from the plan's 00-architecture). Wraps the
// existing Connection store (lib/settings.ts): the token itself is only ever
// user-supplied at runtime and persisted by that store's documented
// localStorage tradeoff — this provider adds login/logout/reset semantics and
// a verified auth status the shell can render.
//
// Status model: the app is usable without a token (public market data), so
// "unauthenticated" is a working state, not an error. "authenticated" means
// the token was verified against an authed route; "error" means a token is
// configured but the server rejected it (or was unreachable on verify).

import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from 'react'
import { QuantClient } from '../../lib/api'
import { loadConnection, saveConnection, type Connection } from '../../lib/settings'

export type AuthStatus = 'unauthenticated' | 'checking' | 'authenticated' | 'error'

export interface Auth {
  connection: Connection
  status: AuthStatus
  /** Human-readable reason when status is 'error'. */
  error: string | null
  /** Save server + token, then verify the token against an authed route. */
  login: (conn: Connection) => Promise<boolean>
  /** Drop the token (keep the server URL) and return to public-data mode. */
  logout: () => void
  /** Reset the connection to defaults (clears server URL and token). */
  reset: () => void
}

const AuthContext = createContext<Auth | null>(null)

export function AuthProvider({ children }: { children: ReactNode }) {
  const [connection, setConnection] = useState<Connection>(loadConnection)
  const [status, setStatus] = useState<AuthStatus>(connection.token ? 'checking' : 'unauthenticated')
  const [error, setError] = useState<string | null>(null)
  // Guards against a stale verify overwriting the state after a newer
  // login/logout — only the latest attempt may set the outcome.
  const attemptRef = useRef(0)

  const verify = useCallback(async (conn: Connection): Promise<boolean> => {
    const attempt = ++attemptRef.current
    if (!conn.token) {
      setStatus('unauthenticated')
      setError(null)
      return false
    }
    setStatus('checking')
    setError(null)
    try {
      // GET /account is the cheapest token-authed route.
      await new QuantClient(conn).account()
      if (attemptRef.current === attempt) setStatus('authenticated')
      return true
    } catch (e) {
      if (attemptRef.current === attempt) {
        setStatus('error')
        setError(String(e))
      }
      return false
    }
  }, [])

  // Verify a persisted token once on boot.
  useEffect(() => {
    void verify(loadConnection())
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [])

  const login = useCallback(
    async (conn: Connection): Promise<boolean> => {
      saveConnection(conn)
      const saved = loadConnection()
      setConnection(saved)
      return verify(saved)
    },
    [verify],
  )

  const logout = useCallback(() => {
    attemptRef.current++
    const kept: Connection = { ...loadConnection(), token: '' }
    saveConnection(kept)
    setConnection(loadConnection())
    setStatus('unauthenticated')
    setError(null)
  }, [])

  const reset = useCallback(() => {
    attemptRef.current++
    localStorage.removeItem('quant.connection')
    setConnection(loadConnection())
    setStatus('unauthenticated')
    setError(null)
  }, [])

  const value = useMemo<Auth>(
    () => ({ connection, status, error, login, logout, reset }),
    [connection, status, error, login, logout, reset],
  )
  return <AuthContext.Provider value={value}>{children}</AuthContext.Provider>
}

export function useAuth(): Auth {
  const ctx = useContext(AuthContext)
  if (!ctx) throw new Error('useAuth must be used inside <AuthProvider>')
  return ctx
}
