// appEvents — the typed application event bus (the L1 store foundation from
// docs/planning/tradingview/00-architecture/components.md). Cross-surface
// coordination rides this instead of prop drilling: a surface emits, any
// subscriber reacts. Broadcast-flagged types also cross the window boundary
// over a BroadcastChannel, the transport seam for detached windows
// (06-shell/detached-windows.md).
//
// This is the foundation only — emissions are wired in App, but consumers
// arrive with their milestones (link groups, detached windows, bots). Kept a
// plain module (usable outside React) so palette commands and future stores
// share one bus.

/** The event catalogue — payload shape per type. */
export interface AppEvents {
  'symbol-changed': { symbol: string }
  'interval-changed': { timeframe: string }
  'chart-type-changed': { chartType: string }
  'theme-changed': { themeId: string }
  'layout-changed': { docId: string }
  'drawing-added': { symbol: string; kind: string }
  'alert-fired': { symbol: string; price: number }
}

type EventType = keyof AppEvents
type Handler<K extends EventType> = (payload: AppEvents[K]) => void

/** Types that also cross the window boundary (workspace-wide sync). Kept small
 * — per-window-local events (drawing-added, alert-fired) do not broadcast. */
const BROADCAST: ReadonlySet<EventType> = new Set<EventType>([
  'symbol-changed',
  'interval-changed',
  'chart-type-changed',
  'theme-changed',
  'layout-changed',
])

const CHANNEL_NAME = 'quant.appEvents'

// One handler set per type. A Set gives O(1) add/remove and natural dedupe.
const handlers = new Map<EventType, Set<Handler<EventType>>>()

// Lazily-opened cross-window channel; absent in node/tests (guarded).
let channel: BroadcastChannel | null = null
function ensureChannel(): BroadcastChannel | null {
  if (channel) return channel
  if (typeof BroadcastChannel === 'undefined') return null
  channel = new BroadcastChannel(CHANNEL_NAME)
  channel.onmessage = (e: MessageEvent) => {
    const msg = e.data as { type?: unknown; payload?: unknown }
    // Shape-guard: ignore anything that isn't a known {type, payload} message.
    if (!msg || typeof msg.type !== 'string' || !(msg.type in dispatchKeys)) return
    // Dispatch to LOCAL subscribers only — never re-broadcast, or two windows
    // would echo forever.
    dispatchLocal(msg.type as EventType, msg.payload as AppEvents[EventType])
  }
  return channel
}

// A cheap membership test for incoming message types (keys of AppEvents).
const dispatchKeys: Record<EventType, true> = {
  'symbol-changed': true,
  'interval-changed': true,
  'chart-type-changed': true,
  'theme-changed': true,
  'layout-changed': true,
  'drawing-added': true,
  'alert-fired': true,
}

function dispatchLocal<K extends EventType>(type: K, payload: AppEvents[K]): void {
  const set = handlers.get(type)
  if (!set) return
  // Copy before iterating so a handler that unsubscribes mid-dispatch can't
  // mutate the set we're walking. Each handler is isolated with its own
  // try/catch: emit() runs synchronously inside callers like App.tsx's
  // symbol-changed effect, so one throwing subscriber must not stop delivery
  // to its siblings or propagate out and crash the emitting effect.
  for (const h of [...set]) {
    try {
      ;(h as Handler<K>)(payload)
    } catch (e) {
      console.error(`appEvents: subscriber to "${type}" threw`, e)
    }
  }
}

/** Emit an event to local subscribers; broadcast-flagged types also cross windows. */
export function emit<K extends EventType>(type: K, payload: AppEvents[K]): void {
  dispatchLocal(type, payload)
  if (BROADCAST.has(type)) {
    ensureChannel()?.postMessage({ type, payload })
  }
}

/** Subscribe to an event; returns an unsubscribe function. */
export function on<K extends EventType>(type: K, cb: Handler<K>): () => void {
  let set = handlers.get(type)
  if (!set) {
    set = new Set()
    handlers.set(type, set)
  }
  set.add(cb as Handler<EventType>)
  return () => {
    set.delete(cb as Handler<EventType>)
  }
}

/** Test/teardown helper: drop all subscribers and close the channel. */
export function _reset(): void {
  handlers.clear()
  channel?.close()
  channel = null
}
