// Indicator registry — the frontend's extensibility point, mirroring the
// backend's hand-written registries (src/data/udwf.rs, src/server/plugins.rs).
//
// Adding an indicator to the whole app is adding ONE entry here: the menu lists
// it, and the chart renders it, with no other change. `pane: 'lower'` puts it in
// its own sub-pane (RSI, MACD…); `'overlay'` draws it over price (SMA, EMA…).
//
// NOTE: these compute client-side and are display-only — see indicators.ts for
// the parity caveat vs the engine's authoritative implementations.

import type { Bar } from '../types'
import { ema, rsi, sma, type LinePoint } from './indicators'

export interface IndicatorParamSpec {
  key: string
  label: string
  default: number
  min?: number
  max?: number
}

export interface IndicatorDef {
  id: string
  label: string
  pane: 'overlay' | 'lower'
  color: string
  params: IndicatorParamSpec[]
  compute: (bars: Bar[], params: Record<string, number>) => LinePoint[]
}

export const INDICATORS: IndicatorDef[] = [
  {
    id: 'sma',
    label: 'SMA',
    pane: 'overlay',
    color: '#4c9aff',
    params: [{ key: 'period', label: 'Period', default: 20, min: 1, max: 500 }],
    compute: (bars, p) => sma(bars, p.period),
  },
  {
    id: 'ema',
    label: 'EMA',
    pane: 'overlay',
    color: '#2ecc71',
    params: [{ key: 'period', label: 'Period', default: 12, min: 1, max: 500 }],
    compute: (bars, p) => ema(bars, p.period),
  },
  {
    id: 'rsi',
    label: 'RSI',
    pane: 'lower',
    color: '#c678dd',
    params: [{ key: 'period', label: 'Period', default: 14, min: 2, max: 100 }],
    compute: (bars, p) => rsi(bars, p.period),
  },
]

export const indicatorById = (id: string): IndicatorDef | undefined =>
  INDICATORS.find((d) => d.id === id)

/** Default params for a def, e.g. when adding a fresh instance from the menu. */
export const defaultParams = (def: IndicatorDef): Record<string, number> =>
  Object.fromEntries(def.params.map((p) => [p.key, p.default]))

/** A short label like "SMA 20" for the chart legend. */
export const instanceLabel = (def: IndicatorDef, params: Record<string, number>): string =>
  `${def.label} ${def.params.map((p) => params[p.key] ?? p.default).join(' ')}`.trim()
