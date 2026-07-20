import { useCallback, useEffect, useRef, useState } from 'react'

// Price alerts — a TradingView-style feature, entirely client-side. An alert
// fires when its symbol's price *crosses* the target (not merely sits past it),
// so an alert set on the wrong side of the current price doesn't instantly
// trigger. Triggering fires a desktop notification (when permitted) and marks
// the alert; state persists in localStorage.

export type AlertCondition = 'above' | 'below'

export interface Alert {
  id: string
  symbol: string
  price: number
  condition: AlertCondition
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

function notify(a: Alert, price: number) {
  const arrow = a.condition === 'above' ? '↗' : '↘'
  const body = `${a.symbol} ${arrow} ${a.price} — now ${price}`
  if (typeof Notification !== 'undefined' && Notification.permission === 'granted') {
    try {
      new Notification('Price alert', { body })
    } catch {
      // Some webviews reject the constructor form; the in-app row still updates.
    }
  }
}

export interface AlertsApi {
  alerts: Alert[]
  add: (symbol: string, price: number, condition: AlertCondition) => void
  remove: (id: string) => void
  clearTriggered: () => void
  /** Feed current prices (symbol → price); crossings fire and mark alerts. */
  evaluate: (prices: Record<string, number>) => void
}

export function useAlerts(): AlertsApi {
  const [alerts, setAlerts] = useState<Alert[]>(load)
  // Previous price per symbol, so we can detect a *crossing* rather than a level.
  const prev = useRef<Record<string, number>>({})
  // Monotonic counter for ids — avoids Date.now()/random collisions on a burst.
  const seq = useRef(0)

  useEffect(() => {
    localStorage.setItem(KEY, JSON.stringify(alerts))
  }, [alerts])

  const add: AlertsApi['add'] = useCallback((symbol, price, condition) => {
    // Ask for notification permission the first time the user commits to alerts.
    if (typeof Notification !== 'undefined' && Notification.permission === 'default') {
      Notification.requestPermission().catch(() => {})
    }
    setAlerts((list) => [
      ...list,
      {
        id: `a${Date.now()}-${seq.current++}`,
        symbol,
        price,
        condition,
        createdAt: Date.now(),
        triggered: false,
      },
    ])
  }, [])

  const remove: AlertsApi['remove'] = useCallback((id) => {
    setAlerts((list) => list.filter((a) => a.id !== id))
  }, [])

  const clearTriggered: AlertsApi['clearTriggered'] = useCallback(() => {
    setAlerts((list) => list.filter((a) => !a.triggered))
  }, [])

  const evaluate: AlertsApi['evaluate'] = useCallback((prices) => {
    setAlerts((list) => {
      let changed = false
      const next = list.map((a) => {
        if (a.triggered) return a
        const cur = prices[a.symbol]
        const before = prev.current[a.symbol]
        if (cur == null || before == null) return a
        const crossed =
          a.condition === 'above'
            ? before < a.price && cur >= a.price
            : before > a.price && cur <= a.price
        if (!crossed) return a
        changed = true
        notify(a, cur)
        return { ...a, triggered: true, triggeredAt: Date.now() }
      })
      return changed ? next : list
    })
    // Record the latest prices as the baseline for the next crossing check.
    prev.current = { ...prev.current, ...prices }
  }, [])

  return { alerts, add, remove, clearTriggered, evaluate }
}
