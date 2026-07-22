import { useCallback, useEffect, useMemo, useRef, useState } from 'react'

import { ApiError, QuantClient, type AlertDef } from './api'
import { loadConnection } from './settings'
import { ensureNotificationPermission, notify as sendNativeNotification } from './nativeNotify'

// Price alerts — a TradingView-style feature. Alert *definitions* are persisted
// on the server (GET/POST/DELETE /alerts) so they survive a reload and are the
// same list every client sees; localStorage remains a fallback for when the
// server is unreachable and the durable record of which alerts have *fired*
// (firing is evaluated client-side against the prices the app already streams —
// the server owns definitions only, see src/server/alerts.rs).
//
// An alert fires when its symbol's price *crosses* the target (not merely sits
// past it), so an alert set on the wrong side of the current price doesn't
// instantly trigger. Triggering fires a desktop notification (when permitted)
// and marks the alert.

export type AlertCondition = 'above' | 'below'

export interface Alert {
  id: string
  symbol: string
  price: number
  condition: AlertCondition
  /** An optional note shown when the alert fires. */
  message?: string
  createdAt: number
  triggered: boolean
  triggeredAt?: number
}

const KEY = 'quant.alerts'

function load(): Alert[] {
  try {
    const raw = localStorage.getItem(KEY)
    if (!raw) return []
    const parsed = JSON.parse(raw)
    return Array.isArray(parsed) ? (parsed as Alert[]) : []
  } catch {
    return []
  }
}

// Map a server-side alert definition to the client shape. The server owns the
// definition (id, symbol, level, side); `triggered` is a client-only concept, so
// it is carried over from whatever we already knew about this id, defaulting to
// un-fired for an alert we're seeing for the first time.
function fromServer(def: AlertDef, prior?: Alert): Alert {
  const createdAt = Date.parse(def.created_at)
  return {
    id: def.id,
    symbol: def.symbol,
    price: def.price,
    condition: def.op,
    message: def.message,
    createdAt: Number.isNaN(createdAt) ? Date.now() : createdAt,
    triggered: prior?.triggered ?? false,
    triggeredAt: prior?.triggeredAt,
  }
}

function notify(a: Alert, price: number) {
  const arrow = a.condition === 'above' ? '↗' : '↘'
  const body = `${a.symbol} ${arrow} ${a.price} — now ${price}`
  // Native OS notification in the Tauri desktop build, browser Notification
  // otherwise (see lib/nativeNotify.ts) — fire-and-forget either way.
  void sendNativeNotification('Price alert', body)
}

export interface AlertsApi {
  alerts: Alert[]
  add: (symbol: string, price: number, condition: AlertCondition, message?: string) => void
  remove: (id: string) => void
  clearTriggered: () => void
  /** Feed current prices (symbol → price); crossings fire and mark alerts. */
  evaluate: (prices: Record<string, number>) => void
  /** True once a server sync (hydrate or create) has hit NO_TOKEN/401 — alerts
   * still work via the localStorage fallback, but aren't reaching the server,
   * so they won't sync across devices until the user signs in. Unlike
   * AccountPanel/OrderPanel/RhaiPanel/TradingPanel, this never gates the whole
   * panel: alerts remain genuinely usable without a token, just local-only.
   *
   * DELIBERATELY one-way (nothing ever sets it back to false): `api` above is
   * frozen at mount from whatever connection existed then (the same
   * self-sourced-client tradeoff `JobsPanel`/`SymbolSearch` accept — "a
   * mid-session server switch is a reload anyway"), so a later successful
   * login doesn't change what THIS hook is actually talking to; auto-clearing
   * the flag here would claim a sync is working again when the frozen client
   * would still fail the exact same way. AlertsPanel's copy tells the user to
   * reload instead. */
  authError: boolean
}

function isAuthErr(e: unknown): boolean {
  return e instanceof ApiError && (e.code === 'NO_TOKEN' || e.status === 401)
}

/**
 * Alert definitions, synced with the server and evaluated client-side.
 *
 * A `QuantClient` may be passed; when omitted one is built from the saved
 * connection (localStorage), so the hook syncs without the caller threading a
 * client through. Server reads are public; create/delete need the configured
 * token — if either the token is missing or the server is unreachable, writes
 * fall back to a local-only definition and the localStorage copy carries it.
 */
export function useAlerts(client?: QuantClient): AlertsApi {
  const [alerts, setAlerts] = useState<Alert[]>(load)
  const [authError, setAuthError] = useState(false)
  // Latest alert list in a ref, written every render. `evaluate` (deps `[]`)
  // reads this instead of the `setAlerts` functional updater: the updater is
  // DEFERRED (React batches it and only runs it eagerly when the fiber has no
  // pending work), so collecting crossings inside it and firing notifications
  // right after silently dropped them whenever a render was already queued.
  // A ref is always current, so crossing detection + notification are synchronous.
  const alertsRef = useRef(alerts)
  alertsRef.current = alerts
  // Previous price per symbol, so we can detect a *crossing* rather than a level.
  const prev = useRef<Record<string, number>>({})
  // Monotonic counter for ids — avoids Date.now()/random collisions on a burst.
  const seq = useRef(0)
  // Every id (temp or server) the user has explicitly deleted this session.
  // The mount-time hydration GET is a snapshot that can be in flight (or the
  // server's own DELETE not yet processed) when the user deletes something —
  // without this, the stale snapshot's response still contains that id and
  // silently re-adds it. Also doubles as the guard against add()'s
  // create-then-remove race below. Never cleared (a session-lifetime set of a
  // few dozen ids at most, not a real memory concern).
  const deletedIdsRef = useRef<Set<string>>(new Set())

  // A client bound to the saved connection when the caller didn't supply one.
  // Built once: the connection is read at mount, matching how the rest of the
  // app resolves it, and a mid-session server switch is a reload anyway.
  const api = useMemo(() => client ?? new QuantClient(loadConnection()), [client])

  // localStorage is the offline fallback and the durable record of `triggered`.
  useEffect(() => {
    localStorage.setItem(KEY, JSON.stringify(alerts))
  }, [alerts])

  // On mount, hydrate definitions from the server (public read). The server is
  // the source of truth for the *definition* set; local `triggered` flags are
  // preserved by id. If the server is unreachable, the localStorage copy stands.
  useEffect(() => {
    let cancelled = false
    api
      .alerts()
      .then((defs) => {
        if (cancelled) return
        setAlerts((local) => {
          const byId = new Map(local.map((a) => [a.id, a]))
          const serverIds = new Set(defs.map((d) => d.id))
          // Excludes anything the user has since deleted — this GET was a
          // snapshot fetched before that delete (or before the server's own
          // DELETE finished processing), so its response can still list an id
          // the user already removed; without this filter it would silently
          // reappear.
          const hydrated = defs
            .filter((d) => !deletedIdsRef.current.has(d.id))
            .map((d) => fromServer(d, byId.get(d.id)))
          // Keep local-only alerts the server does not know about — one created
          // while the server was unreachable, or an optimistic add still in
          // flight — so hydration never silently drops a user's alert.
          const localOnly = local.filter((a) => !serverIds.has(a.id))
          return [...hydrated, ...localOnly]
        })
      })
      .catch((e) => {
        // Server unreachable — keep the localStorage-loaded alerts as-is.
        if (!cancelled && isAuthErr(e)) setAuthError(true)
      })
    return () => {
      cancelled = true
    }
  }, [api])

  const add: AlertsApi['add'] = useCallback(
    (symbol, price, condition, message) => {
      // Ask for notification permission the first time the user commits to alerts.
      void ensureNotificationPermission()
      const note = message?.trim() ? message.trim() : undefined
      // Optimistically add a local row with a temporary id so the panel updates
      // instantly; swap in the server id once the create round-trips.
      const tempId = `a${Date.now()}-${seq.current++}`
      setAlerts((list) => [
        ...list,
        { id: tempId, symbol, price, condition, message: note, createdAt: Date.now(), triggered: false },
      ])
      api
        .createAlert({ symbol, op: condition, price, message: note })
        .then((created) => {
          // The user removed this alert (by its temp id) before the create
          // round-tripped — the temp-id row is already gone from local state,
          // so the swap below would find nothing to update, but the server
          // now holds a durable record the client would otherwise lose track
          // of and later resurrect via hydration. Delete it immediately
          // instead, and mark the real id too in case hydration races in
          // before this DELETE lands.
          if (deletedIdsRef.current.has(tempId)) {
            deletedIdsRef.current.add(created.id)
            api.deleteAlert(created.id).catch(() => {})
            return
          }
          setAlerts((list) =>
            list.map((a) =>
              a.id === tempId
                ? { ...a, id: created.id, createdAt: Date.parse(created.created_at) || a.createdAt }
                : a,
            ),
          )
        })
        .catch((e) => {
          // No token or server unreachable — the alert lives on locally, and the
          // localStorage write-through keeps it across reloads.
          if (isAuthErr(e)) setAuthError(true)
        })
    },
    [api],
  )

  const remove: AlertsApi['remove'] = useCallback(
    (id) => {
      deletedIdsRef.current.add(id)
      setAlerts((list) => list.filter((a) => a.id !== id))
      // Idempotent server-side; a local-only id simply removes nothing there.
      api.deleteAlert(id).catch(() => {})
    },
    [api],
  )

  const clearTriggered: AlertsApi['clearTriggered'] = useCallback(() => {
    setAlerts((list) => {
      // Dismissing a fired alert deletes its definition on the server too.
      list.filter((a) => a.triggered).forEach((a) => api.deleteAlert(a.id).catch(() => {}))
      return list.filter((a) => !a.triggered)
    })
  }, [api])

  const evaluate: AlertsApi['evaluate'] = useCallback((prices) => {
    // The baseline for the *crossing* test, snapshotted before we overwrite it.
    const before = prev.current
    // Detect crossings synchronously against the current alert list (via the
    // ref — never the deferred updater), collecting the ids that fire. Firing
    // and marking are then two plain, ordered steps below; nothing depends on
    // when React runs a functional updater.
    const list = alertsRef.current
    const fired = new Set<string>()
    for (const a of list) {
      if (a.triggered) continue
      const cur = prices[a.symbol]
      const b = before[a.symbol]
      if (cur == null || b == null) continue
      const crossed =
        a.condition === 'above'
          ? b < a.price && cur >= a.price
          : b > a.price && cur <= a.price
      if (crossed) fired.add(a.id)
    }
    if (fired.size > 0) {
      const at = Date.now()
      // Fire desktop notifications once per crossing (this runs once per
      // evaluate call, not inside a StrictMode-double-invoked updater)...
      for (const a of list) if (fired.has(a.id)) notify(a, prices[a.symbol])
      // ...then mark the fired alerts. The updater is pure and idempotent, so a
      // double invocation is harmless.
      setAlerts((cur) =>
        cur.map((a) => (fired.has(a.id) ? { ...a, triggered: true, triggeredAt: at } : a)),
      )
    }
    // Record the latest prices as the baseline for the next crossing check.
    // REPLACE, don't merge: a merged baseline froze unobserved symbols at
    // their last-seen price, so returning to one after a long gap treated
    // the whole drift as a single fresh crossing and fired a phantom alert.
    // With replacement, a symbol re-entering observation seeds its baseline
    // on the first tick (no fire) and evaluates real crossings from the next.
    // Accepted tradeoff: a crossing that happens exactly across a one-tick
    // quote blip (symbol missing from one update) is missed rather than
    // phantom-fired — the safer of the two failure modes. Server-side firing
    // (milestone B2) evaluates continuously and closes this gap for real.
    prev.current = { ...prices }
  }, [])

  return { alerts, add, remove, clearTriggered, evaluate, authError }
}
