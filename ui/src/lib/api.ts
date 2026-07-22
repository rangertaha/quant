// Typed client for the `quant serve` REST API.
//
// Requests go through the Tauri HTTP plugin (@tauri-apps/plugin-http) so they
// originate from the Rust side and are not subject to webview CORS — the server
// needs no CORS headers. When running in a plain browser (vite dev without
// Tauri) we fall back to the global fetch, which requires a CORS-enabled server.

import { fetch as tauriFetch } from '@tauri-apps/plugin-http'
import type {
  Account,
  BarsResponse,
  Bot,
  Command,
  Run,
  Timeframe,
  Venue,
} from '../types'
import type { Connection } from './settings'

const runningInTauri = (): boolean =>
  typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window

const doFetch: typeof fetch = ((input, init) =>
  runningInTauri() ? tauriFetch(input, init) : window.fetch(input, init)) as typeof fetch

// No request in this file previously had any deadline — a genuinely dead
// connection (accepted then silent, not a fast-failing refusal) hung the
// awaiting promise forever, with no way for a panel to recover short of
// navigating away. SSE (useEventStream.ts) is a separate, deliberately
// long-lived connection and doesn't go through this client.
const REQUEST_TIMEOUT_MS = 20_000

export class ApiError extends Error {
  status: number
  code: string
  constructor(status: number, code: string, message: string) {
    super(message)
    this.name = 'ApiError'
    this.status = status
    this.code = code
  }
}

export interface SecretInfo {
  name: string
  fingerprint: string
}

/** A catalogued instrument, as returned by GET /symbols and GET /search. */
export interface SymbolEntry {
  symbol: string
  venue: string
  /** Timeframes this instrument has been backfilled at, e.g. ['1m','1h']. */
  timeframes: string[]
}

/**
 * A connectable broker/account, as returned by GET /brokers. The paper broker
 * is always present (kind: 'simulated') and is the safe default; live venue
 * plugins appear with `connected`/`paper` reflecting config readiness.
 */
export interface BrokerInfo {
  name: string
  /** 'simulated' for the paper broker, 'broker' for a live venue plugin. */
  kind: string
  /** Usable now: paper always is; a live broker when configured or on the fleet. */
  connected: boolean
  /** Orders would fill against simulated prices rather than reach the venue. */
  paper: boolean
  enabled: boolean
  /** Every credential secret the broker declares resolves in the store. */
  credentialsResolved: boolean
  /** A bot on the running fleet is trading this broker's venue. */
  active: boolean
}

export interface SecretTestResult {
  name: string
  ok: boolean
  fingerprint?: string
  code?: string | null
}

/** A stored price-alert definition, as returned by GET/POST /alerts. */
export interface AlertDef {
  id: string
  symbol: string
  op: 'above' | 'below'
  price: number
  message?: string
  active: boolean
  /** RFC 3339 timestamp minted server-side. */
  created_at: string
}

/** The fields POST /alerts accepts; id/active/created_at are minted server-side. */
export interface NewAlert {
  symbol: string
  op: 'above' | 'below'
  price: number
  message?: string
}

// --- Plugin configuration contract ---
//
// Served by `quant serve`: `GET /plugins`, `GET /plugins/{name}`,
// `PUT /plugins/{name}/config` (config.toml / conf.d plugin drop-ins). The list
// is empty until a plugin drop-in is configured, so PluginsPanel showing "no
// plugins" is a real empty state, not a missing route.

export type PluginFieldType = 'string' | 'number' | 'boolean' | 'secret' | 'enum'

export interface PluginField {
  key: string
  type: PluginFieldType
  value?: unknown
  default?: unknown
  required?: boolean
  /** For type 'secret': the secret name this field binds to in the SecretStore. */
  secretRef?: string | null
  /** For type 'secret': whether that secret name resolves in the store. */
  secretSet?: boolean
  /** True when a required field has no effective value. */
  requiredUnset?: boolean
  /** For type 'enum'. */
  options?: string[]
  help?: string
}

export interface PluginInfo {
  name: string
  kind: string
  enabled: boolean
  fields: PluginField[]
}

export interface PluginConfigUpdate {
  enabled?: boolean
  config?: Record<string, unknown>
  secrets?: Record<string, string>
}

export class QuantClient {
  private conn: Connection
  constructor(conn: Connection) {
    this.conn = conn
  }

  private url(path: string, query?: Record<string, string | undefined>): string {
    const u = new URL(this.conn.baseUrl + path)
    if (query) {
      for (const [k, v] of Object.entries(query)) {
        if (v !== undefined && v !== '') u.searchParams.set(k, v)
      }
    }
    return u.toString()
  }

  private async request<T>(
    path: string,
    opts: {
      method?: string
      query?: Record<string, string | undefined>
      body?: unknown
      auth?: boolean
    } = {},
  ): Promise<T> {
    const headers: Record<string, string> = { Accept: 'application/json' }
    if (opts.body !== undefined) headers['Content-Type'] = 'application/json'
    if (opts.auth) {
      if (!this.conn.token) {
        throw new ApiError(0, 'NO_TOKEN', 'No API token configured (see Settings)')
      }
      headers['Authorization'] = `Bearer ${this.conn.token}`
    }

    const controller = new AbortController()
    const timer = setTimeout(() => controller.abort(), REQUEST_TIMEOUT_MS)

    let res: Response
    try {
      res = await doFetch(this.url(path, opts.query), {
        method: opts.method ?? 'GET',
        headers,
        body: opts.body !== undefined ? JSON.stringify(opts.body) : undefined,
        signal: controller.signal,
      })
    } catch (e) {
      if (controller.signal.aborted) {
        throw new ApiError(0, 'TIMEOUT', `No response from ${this.conn.baseUrl} within ${REQUEST_TIMEOUT_MS}ms`)
      }
      throw new ApiError(0, 'NETWORK', `Cannot reach ${this.conn.baseUrl}: ${String(e)}`)
    } finally {
      clearTimeout(timer)
    }

    const text = await res.text()
    // `data` is `undefined` on a 200 with an empty body (e.g. a 204-shaped
    // response) — list/object-returning wrapper methods below destructure via
    // `r?.field ?? []`, not `r.field`, so an empty success body degrades to an
    // empty list instead of throwing a raw TypeError before `??` can run.
    const data = text ? safeJson(text) : undefined

    if (!res.ok) {
      const code = (data as { code?: string })?.code ?? `HTTP_${res.status}`
      const message = (data as { message?: string })?.message ?? text ?? res.statusText
      throw new ApiError(res.status, code, message)
    }
    return data as T
  }

  // --- public (no auth) ---

  async health(): Promise<string> {
    return this.request<string>('/health')
  }

  async bars(
    symbol: string,
    tf: Timeframe,
    venue: Venue,
    from?: string,
    to?: string,
  ): Promise<BarsResponse> {
    return this.request<BarsResponse>('/bars', {
      query: { symbol, tf, venue, from, to },
    })
  }

  /**
   * The catalogued instruments — one row per (symbol, venue) with the
   * timeframes each has been backfilled at. Optionally scoped to one venue.
   * Enumerated server-side from the on-disk catalogue (GET /symbols).
   */
  async symbols(venue?: Venue): Promise<SymbolEntry[]> {
    const r = await this.request<{ symbols: SymbolEntry[] }>('/symbols', {
      query: { venue },
    })
    return r?.symbols ?? []
  }

  /**
   * Type-ahead over the catalogued symbols: case-insensitive substring match,
   * best match first, capped server-side at 50 (GET /search). An empty query
   * returns the head of the catalogue.
   */
  async search(query: string, venue?: Venue): Promise<SymbolEntry[]> {
    const r = await this.request<{ results: SymbolEntry[] }>('/search', {
      query: { query, venue },
    })
    return r?.results ?? []
  }

  async runs(): Promise<Run[]> {
    const r = await this.request<{ runs: Run[] }>('/runs')
    return r?.runs ?? []
  }

  /** The indicator kinds the engine can compute (parity source for the chart). */
  async indicators(): Promise<string[]> {
    const r = await this.request<{ indicators: { kind: string }[] }>('/indicators')
    return (r?.indicators ?? []).map((i) => i.kind)
  }

  /**
   * An indicator series computed by the engine's own code (see GET
   * /indicators/{kind}) — identical to what the strategy/SQL layer sees, so a
   * chart overlay drawn from this can't drift from the engine. Points start once
   * the indicator warms up.
   */
  async indicator(
    kind: string,
    symbol: string,
    tf: Timeframe,
    venue: Venue,
    period: number,
    from?: string,
    to?: string,
  ): Promise<{ time: number; value: number }[]> {
    const r = await this.request<{ points: { time: number; value: number }[] }>(
      `/indicators/${encodeURIComponent(kind)}`,
      { query: { symbol, tf, venue, period: String(period), from, to } },
    )
    return r?.points ?? []
  }

  async run(id: string): Promise<Run> {
    return this.request<Run>(`/runs/${encodeURIComponent(id)}`)
  }

  /**
   * Every stored price-alert definition, newest first (GET /alerts). Public,
   * like /runs — a definition is not a secret. Creating and deleting alerts is
   * authenticated (see createAlert/deleteAlert).
   */
  async alerts(): Promise<AlertDef[]> {
    const r = await this.request<{ alerts: AlertDef[] }>('/alerts')
    return r?.alerts ?? []
  }

  // --- authenticated ---

  async account(): Promise<Account> {
    return this.request<Account>('/account', { auth: true })
  }

  async bots(): Promise<Bot[]> {
    const r = await this.request<{ bots: Bot[] }>('/bots', { auth: true })
    return r?.bots ?? []
  }

  /**
   * The connectable brokers/accounts the system knows about (GET /brokers).
   * Authenticated, like /account and /plugins — it reports whether each broker's
   * credential secrets resolve (never a value). The paper broker is always first.
   *
   * NOTE: there is deliberately no `placeOrder` here yet. Live order submission
   * is unbuilt (see plugins::broker::coinbase — even a fully-armed broker refuses
   * to place a real order) and the running engine loop is not reachable safely
   * from an HTTP handler, so POST /orders is deferred rather than faked.
   */
  async brokers(): Promise<BrokerInfo[]> {
    const r = await this.request<{ brokers: BrokerInfo[] }>('/brokers', { auth: true })
    return r?.brokers ?? []
  }

  async command(cmd: Command): Promise<unknown> {
    return this.request<unknown>('/commands', { method: 'POST', body: cmd, auth: true })
  }

  async botSource(name: string): Promise<{ name: string; source: string | null; scripted: boolean }> {
    return this.request(`/bots/${encodeURIComponent(name)}/source`, { auth: true })
  }

  async botActions(name: string): Promise<string[]> {
    const r = await this.request<{ actions: string[] }>(
      `/bots/${encodeURIComponent(name)}/actions`,
      { auth: true },
    )
    return r?.actions ?? []
  }

  /**
   * Run a custom action. `args` (any JSON value) is handed to a one-arg
   * `action_<name>(args)`; omit it for a bare trigger. Sent as `{ args }` so the
   * server reads it from the documented body shape.
   */
  async runBotAction(name: string, action: string, args?: unknown): Promise<unknown> {
    return this.request(
      `/bots/${encodeURIComponent(name)}/actions/${encodeURIComponent(action)}`,
      { method: 'POST', auth: true, body: args === undefined ? undefined : { args } },
    )
  }

  /**
   * Hot-reload a scripted bot's source. A compile error or a change to the
   * deploy-time contract (instrument / signals) comes back as a domain no:
   * `{reloaded:false, code, message}` with HTTP 200 — the caller inspects
   * `reloaded`, it is not thrown.
   */
  async putBotSource(
    name: string,
    source: string,
  ): Promise<{ name: string; reloaded: boolean; actions?: string[]; code?: string; message?: string }> {
    return this.request(`/bots/${encodeURIComponent(name)}/source`, {
      method: 'PUT',
      body: { source },
      auth: true,
    })
  }

  async jobs(): Promise<unknown[]> {
    const r = await this.request<{ jobs: unknown[] }>('/jobs', { auth: true })
    return r?.jobs ?? []
  }

  async submitJob(body: Record<string, unknown>): Promise<{ id: string; state: string }> {
    return this.request('/jobs', { method: 'POST', body, auth: true })
  }

  // --- secrets ---

  async secrets(): Promise<SecretInfo[]> {
    const r = await this.request<{ secrets: SecretInfo[] }>('/secrets', { auth: true })
    return r?.secrets ?? []
  }

  async setSecret(name: string, value: string): Promise<{ name: string; fingerprint: string }> {
    return this.request('/secrets', { method: 'POST', body: { name, value }, auth: true })
  }

  async removeSecret(name: string): Promise<{ name: string; removed: boolean }> {
    return this.request(`/secrets/${encodeURIComponent(name)}`, {
      method: 'DELETE',
      auth: true,
    })
  }

  async testSecret(name: string): Promise<SecretTestResult> {
    return this.request(`/secrets/${encodeURIComponent(name)}/test`, {
      method: 'POST',
      auth: true,
    })
  }

  // --- alerts ---

  /** Create a price alert (POST /alerts). Returns the stored definition. */
  async createAlert(alert: NewAlert): Promise<AlertDef> {
    return this.request<AlertDef>('/alerts', { method: 'POST', body: alert, auth: true })
  }

  /** Delete a price alert by id (DELETE /alerts/{id}). Idempotent server-side. */
  async deleteAlert(id: string): Promise<{ id: string; removed: boolean }> {
    return this.request(`/alerts/${encodeURIComponent(id)}`, { method: 'DELETE', auth: true })
  }

  // --- plugins (contract pending server support) ---

  async plugins(): Promise<PluginInfo[]> {
    const r = await this.request<{ plugins: PluginInfo[] }>('/plugins', { auth: true })
    return r?.plugins ?? []
  }

  async setPluginConfig(name: string, update: PluginConfigUpdate): Promise<unknown> {
    return this.request(`/plugins/${encodeURIComponent(name)}/config`, {
      method: 'PUT',
      body: update,
      auth: true,
    })
  }
}

function safeJson(text: string): unknown {
  try {
    return JSON.parse(text)
  } catch {
    return text
  }
}
