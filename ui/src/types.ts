// Shapes returned by the `quant serve` REST API (src/server/http.rs).

/** One OHLCV bar. `time` is Unix seconds at the bar open. */
export interface Bar {
  time: number
  open: number
  high: number
  low: number
  close: number
  volume: number
}

export interface BarsResponse {
  symbol: string
  timeframe: string
  venue: string
  bars: Bar[]
}

export interface Account {
  equity: string
  kill_switch: boolean
  allocated: string
  exposure: string
}

export interface Bot {
  name: string
  instrument: string
  state: string
  sleeve: string
  position: string
  last_target: unknown
}

export interface Run {
  // The run store serializes freely; treat unknown fields as passthrough.
  id?: string
  [k: string]: unknown
}

export type Action = 'pause' | 'resume' | 'flatten' | 'kill' | 'release'

export interface Selector {
  bots?: string[]
  all?: boolean
  tags?: string[]
  status?: string | null
}

export interface Command {
  action: Action
  select?: Selector
  reason?: string
  idempotency_key?: string
  dry_run?: boolean
}

export interface CommandItemResult {
  bot: string
  ok: boolean
  status?: string | null
  code?: string | null
}

/**
 * Supported chart timeframes — must be values the server's `tf` parser accepts
 * (src/core/types.rs). The server rejects anything else with a 400, so this list
 * mirrors it exactly: `6h` is real, `4h` is not.
 */
export const TIMEFRAMES = ['1m', '5m', '15m', '1h', '6h', '1d'] as const
export type Timeframe = (typeof TIMEFRAMES)[number]

/** Venues the server's `Venue` enum accepts (src/core/types.rs). */
export const VENUES = ['coinbase', 'kraken', 'binance'] as const
export type Venue = (typeof VENUES)[number]
