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
import {
  adx,
  aroon,
  atr,
  awesome,
  bollinger,
  cci,
  cmf,
  cmo,
  bollingerBandwidth,
  bollingerPercentB,
  coppock,
  dema,
  donchian,
  dpo,
  ema,
  fisher,
  envelopes,
  hma,
  ichimoku,
  keltner,
  macd,
  mfi,
  momentum,
  obv,
  pivotPoints,
  psar,
  roc,
  rsi,
  sma,
  stdev,
  stochastic,
  stochRsi,
  supertrend,
  tema,
  trix,
  ultimate,
  vortex,
  vwap,
  williamsR,
  wma,
  zigzag,
  type LinePoint,
  type NamedSeries,
} from './indicators'

export interface IndicatorParamSpec {
  key: string
  label: string
  default: number
  min?: number
  max?: number
  /**
   * True for a genuinely fractional param (a band multiplier, a percent, a PSAR
   * acceleration factor) that must NOT be floored. Everything else is a
   * period/length count that indexes bars by an integer offset — see
   * `computeIndicator` — so it is floored to keep a fractional value from
   * indexing at `bars[19.5]` and crashing the chart.
   */
  float?: boolean
}

export interface IndicatorDef {
  id: string
  label: string
  /** Grouping shown in the indicator dialog's category sidebar. */
  category: string
  /** One-line blurb shown under the name in the dialog list. */
  description?: string
  pane: 'overlay' | 'lower'
  color: string
  params: IndicatorParamSpec[]
  /**
   * Compute the indicator's rendered series. Single-line indicators return one
   * series; composite ones (MACD, Bollinger, Stochastic) return several. The
   * chart draws each series into this indicator's pane.
   */
  compute: (bars: Bar[], params: Record<string, number>) => NamedSeries[]
}

/** Wrap a single-line result as the one-series shape `compute` returns. */
const oneLine = (color: string, points: LinePoint[]): NamedSeries[] => [{ key: 'line', color, points }]

/**
 * Compute an indicator's series with its numeric params sanitized.
 *
 * Indicator math indexes bars and value arrays by integer offsets derived from a
 * period/length (e.g. `bars[period - 1].close`, `sum -= bars[i - period].close`).
 * A fractional period would index at a fractional offset — `bars[19.5]` is
 * `undefined`, so `undefined.close` throws and, via the root ErrorBoundary,
 * blanks the entire terminal (and recurs on reload, since the study's params are
 * persisted in the layout). The menu clamps live input, but a persisted or
 * programmatic value bypasses it, so this is where every compute is funnelled:
 * floor each param to an integer except those the spec marks `float` (band
 * multipliers, percents, PSAR factors). A too-small floored count still yields an
 * empty series via each indicator's own `period < 1` guard — never a crash.
 *
 * Both render paths (Chart and the data window) MUST go through here rather than
 * calling `def.compute` directly, so neither can reintroduce the crash.
 */
export function computeIndicator(
  def: IndicatorDef,
  bars: Bar[],
  params: Record<string, number>,
): NamedSeries[] {
  const safe: Record<string, number> = { ...params }
  for (const spec of def.params) {
    if (spec.float) continue
    const v = safe[spec.key] ?? spec.default
    safe[spec.key] = Number.isFinite(v) ? Math.floor(v) : spec.default
  }
  return def.compute(bars, safe)
}

export const INDICATORS: IndicatorDef[] = [
  {
    id: 'sma',
    label: 'SMA',
    category: 'Moving Averages',
    description: 'Simple moving average',
    pane: 'overlay',
    color: '#4c9aff',
    params: [{ key: 'period', label: 'Period', default: 20, min: 1, max: 500 }],
    compute: (bars, p) => oneLine('#4c9aff', sma(bars, p.period)),
  },
  {
    id: 'ema',
    label: 'EMA',
    category: 'Moving Averages',
    description: 'Exponential moving average',
    pane: 'overlay',
    color: '#2ecc71',
    params: [{ key: 'period', label: 'Period', default: 12, min: 1, max: 500 }],
    compute: (bars, p) => oneLine('#2ecc71', ema(bars, p.period)),
  },
  {
    id: 'vwap',
    label: 'VWAP',
    category: 'Volume',
    description: 'Volume-weighted average price',
    pane: 'overlay',
    color: '#e0b0ff',
    params: [],
    compute: (bars) => oneLine('#e0b0ff', vwap(bars)),
  },
  {
    id: 'bbands',
    label: 'Bollinger Bands',
    category: 'Volatility',
    description: 'Moving average ± standard deviation bands',
    pane: 'overlay',
    color: '#f0a020',
    params: [
      { key: 'period', label: 'Period', default: 20, min: 2, max: 200 },
      { key: 'mult', label: 'StdDev', default: 2, min: 1, max: 5, float: true },
    ],
    compute: (bars, p) => bollinger(bars, p.period, p.mult),
  },
  {
    id: 'rsi',
    label: 'RSI',
    category: 'Oscillators',
    description: 'Relative strength index',
    pane: 'lower',
    color: '#c678dd',
    params: [{ key: 'period', label: 'Period', default: 14, min: 2, max: 100 }],
    compute: (bars, p) => oneLine('#c678dd', rsi(bars, p.period)),
  },
  {
    id: 'macd',
    label: 'MACD',
    category: 'Oscillators',
    description: 'Moving average convergence divergence',
    pane: 'lower',
    color: '#4c9aff',
    params: [
      { key: 'fast', label: 'Fast', default: 12, min: 1, max: 100 },
      { key: 'slow', label: 'Slow', default: 26, min: 2, max: 200 },
      { key: 'signal', label: 'Signal', default: 9, min: 1, max: 100 },
    ],
    compute: (bars, p) => macd(bars, p.fast, p.slow, p.signal),
  },
  {
    id: 'stoch',
    label: 'Stochastic',
    category: 'Oscillators',
    description: 'Stochastic oscillator (%K / %D)',
    pane: 'lower',
    color: '#4c9aff',
    params: [
      { key: 'k', label: '%K', default: 14, min: 1, max: 100 },
      { key: 'd', label: '%D', default: 3, min: 1, max: 50 },
    ],
    compute: (bars, p) => stochastic(bars, p.k, p.d),
  },
  {
    id: 'atr',
    label: 'ATR',
    category: 'Volatility',
    description: 'Average true range',
    pane: 'lower',
    color: '#e06c75',
    params: [{ key: 'period', label: 'Period', default: 14, min: 1, max: 100 }],
    compute: (bars, p) => oneLine('#e06c75', atr(bars, p.period)),
  },
  {
    id: 'wma',
    label: 'WMA',
    category: 'Moving Averages',
    description: 'Weighted moving average',
    pane: 'overlay',
    color: '#e5c07b',
    params: [{ key: 'period', label: 'Period', default: 20, min: 1, max: 500 }],
    compute: (bars, p) => oneLine('#e5c07b', wma(bars, p.period)),
  },
  {
    id: 'hma',
    label: 'HMA',
    category: 'Moving Averages',
    description: 'Hull moving average',
    pane: 'overlay',
    color: '#56b6c2',
    params: [{ key: 'period', label: 'Period', default: 16, min: 2, max: 500 }],
    compute: (bars, p) => oneLine('#56b6c2', hma(bars, p.period)),
  },
  {
    id: 'momentum',
    label: 'Momentum',
    category: 'Oscillators',
    description: 'Close minus close N bars ago',
    pane: 'lower',
    color: '#4c9aff',
    params: [{ key: 'period', label: 'Period', default: 10, min: 1, max: 200 }],
    compute: (bars, p) => oneLine('#4c9aff', momentum(bars, p.period)),
  },
  {
    id: 'roc',
    label: 'ROC',
    category: 'Oscillators',
    description: 'Rate of change (%)',
    pane: 'lower',
    color: '#c678dd',
    params: [{ key: 'period', label: 'Period', default: 9, min: 1, max: 200 }],
    compute: (bars, p) => oneLine('#c678dd', roc(bars, p.period)),
  },
  {
    id: 'cci',
    label: 'CCI',
    category: 'Oscillators',
    description: 'Commodity channel index',
    pane: 'lower',
    color: '#f0a020',
    params: [{ key: 'period', label: 'Period', default: 20, min: 2, max: 200 }],
    compute: (bars, p) => oneLine('#f0a020', cci(bars, p.period)),
  },
  {
    id: 'willr',
    label: 'Williams %R',
    category: 'Oscillators',
    description: 'Williams percent range',
    pane: 'lower',
    color: '#e06c75',
    params: [{ key: 'period', label: 'Period', default: 14, min: 2, max: 200 }],
    compute: (bars, p) => oneLine('#e06c75', williamsR(bars, p.period)),
  },
  {
    id: 'ao',
    label: 'Awesome Oscillator',
    category: 'Oscillators',
    description: 'Median-price momentum histogram',
    pane: 'lower',
    color: '#8899a6',
    params: [
      { key: 'fast', label: 'Fast', default: 5, min: 1, max: 100 },
      { key: 'slow', label: 'Slow', default: 34, min: 2, max: 200 },
    ],
    compute: (bars, p) => awesome(bars, p.fast, p.slow),
  },
  {
    id: 'uo',
    label: 'Ultimate Oscillator',
    category: 'Oscillators',
    description: 'Buying pressure across three timeframes',
    pane: 'lower',
    color: '#4c9aff',
    params: [
      { key: 'p1', label: 'Fast', default: 7, min: 1, max: 100 },
      { key: 'p2', label: 'Mid', default: 14, min: 2, max: 200 },
      { key: 'p3', label: 'Slow', default: 28, min: 3, max: 400 },
    ],
    compute: (bars, p) => oneLine('#4c9aff', ultimate(bars, p.p1, p.p2, p.p3)),
  },
  {
    id: 'obv',
    label: 'OBV',
    category: 'Volume',
    description: 'On-balance volume',
    pane: 'lower',
    color: '#2ecc71',
    params: [],
    compute: (bars) => oneLine('#2ecc71', obv(bars)),
  },
  {
    id: 'mfi',
    label: 'MFI',
    category: 'Volume',
    description: 'Money flow index',
    pane: 'lower',
    color: '#e0b0ff',
    params: [{ key: 'period', label: 'Period', default: 14, min: 2, max: 200 }],
    compute: (bars, p) => oneLine('#e0b0ff', mfi(bars, p.period)),
  },
  {
    id: 'cmf',
    label: 'CMF',
    category: 'Volume',
    description: 'Chaikin money flow',
    pane: 'lower',
    color: '#56b6c2',
    params: [{ key: 'period', label: 'Period', default: 20, min: 2, max: 200 }],
    compute: (bars, p) => oneLine('#56b6c2', cmf(bars, p.period)),
  },
  {
    id: 'adx',
    label: 'ADX / DMI',
    category: 'Trend',
    description: 'Directional movement (+DI, −DI, ADX)',
    pane: 'lower',
    color: '#f0a020',
    params: [{ key: 'period', label: 'Period', default: 14, min: 2, max: 100 }],
    compute: (bars, p) => adx(bars, p.period),
  },
  {
    id: 'supertrend',
    label: 'Supertrend',
    category: 'Trend',
    description: 'ATR trailing-stop trend line',
    pane: 'overlay',
    color: '#26a69a',
    params: [
      { key: 'period', label: 'ATR Period', default: 10, min: 1, max: 100 },
      { key: 'mult', label: 'Multiplier', default: 3, min: 1, max: 10, float: true },
    ],
    compute: (bars, p) => oneLine('#26a69a', supertrend(bars, p.period, p.mult)),
  },
  {
    id: 'psar',
    label: 'Parabolic SAR',
    category: 'Trend',
    description: 'Stop-and-reverse trend follower',
    pane: 'overlay',
    color: '#e06c75',
    params: [
      { key: 'step', label: 'Step', default: 0.02, min: 0.001, max: 1, float: true },
      { key: 'max', label: 'Max Step', default: 0.2, min: 0.01, max: 1, float: true },
    ],
    compute: (bars, p) => oneLine('#e06c75', psar(bars, p.step, p.max)),
  },
  {
    id: 'keltner',
    label: 'Keltner Channels',
    category: 'Volatility',
    description: 'EMA middle band ± ATR',
    pane: 'overlay',
    color: '#26a69a',
    params: [
      { key: 'period', label: 'Period', default: 20, min: 2, max: 200 },
      { key: 'mult', label: 'ATR Mult', default: 2, min: 1, max: 5, float: true },
    ],
    compute: (bars, p) => keltner(bars, p.period, p.mult),
  },
  {
    id: 'donchian',
    label: 'Donchian Channels',
    category: 'Volatility',
    description: 'Highest high / lowest low bands',
    pane: 'overlay',
    color: '#f0a020',
    params: [{ key: 'period', label: 'Period', default: 20, min: 2, max: 200 }],
    compute: (bars, p) => donchian(bars, p.period),
  },
  {
    id: 'stddev',
    label: 'Standard Deviation',
    category: 'Volatility',
    description: 'Rolling standard deviation of close',
    pane: 'lower',
    color: '#c678dd',
    params: [{ key: 'period', label: 'Period', default: 20, min: 2, max: 200 }],
    compute: (bars, p) => oneLine('#c678dd', stdev(bars, p.period)),
  },
  {
    id: 'ichimoku',
    label: 'Ichimoku Cloud',
    category: 'Trend',
    description: 'Tenkan/kijun with displaced senkou span and chikou',
    pane: 'overlay',
    color: '#4c9aff',
    params: [
      { key: 'tenkan', label: 'Tenkan', default: 9, min: 1, max: 100 },
      { key: 'kijun', label: 'Kijun', default: 26, min: 1, max: 200 },
      { key: 'senkouB', label: 'Senkou B', default: 52, min: 1, max: 400 },
      { key: 'disp', label: 'Displacement', default: 26, min: 0, max: 200 },
    ],
    compute: (bars, p) => ichimoku(bars, p.tenkan, p.kijun, p.senkouB, p.disp),
  },
  {
    id: 'pivots',
    label: 'Pivot Points Standard',
    category: 'Trend',
    description: 'Classic daily pivots (P, R1–R3, S1–S3) from the prior day',
    pane: 'overlay',
    color: '#f0a020',
    // Period is fixed to daily: param specs are numeric-only (see pivotPoints).
    params: [],
    compute: (bars) => pivotPoints(bars),
  },
  {
    id: 'zigzag',
    label: 'ZigZag',
    category: 'Trend',
    description: 'Swing line connecting pivots beyond a deviation %',
    pane: 'overlay',
    color: '#f0a020',
    params: [{ key: 'deviation', label: 'Deviation %', default: 5, min: 0.1, max: 50, float: true }],
    compute: (bars, p) => oneLine('#f0a020', zigzag(bars, p.deviation)),
  },
  {
    id: 'aroon',
    label: 'Aroon',
    category: 'Trend',
    description: 'Bars since period high/low, scaled 0–100',
    pane: 'lower',
    color: '#26a69a',
    params: [{ key: 'length', label: 'Length', default: 25, min: 1, max: 200 }],
    compute: (bars, p) => aroon(bars, p.length),
  },
  {
    id: 'vortex',
    label: 'Vortex',
    category: 'Trend',
    description: 'VI+ / VI− trend-change crossovers',
    pane: 'lower',
    color: '#26a69a',
    params: [{ key: 'length', label: 'Length', default: 14, min: 1, max: 200 }],
    compute: (bars, p) => vortex(bars, p.length),
  },
  {
    id: 'trix',
    label: 'TRIX',
    category: 'Oscillators',
    description: 'Triple-smoothed EMA rate of change (%)',
    pane: 'lower',
    color: '#c678dd',
    params: [{ key: 'length', label: 'Length', default: 18, min: 1, max: 100 }],
    compute: (bars, p) => oneLine('#c678dd', trix(bars, p.length)),
  },
  {
    id: 'dpo',
    label: 'DPO',
    category: 'Oscillators',
    description: 'Detrended price oscillator',
    pane: 'lower',
    color: '#4c9aff',
    params: [{ key: 'length', label: 'Length', default: 21, min: 1, max: 200 }],
    compute: (bars, p) => oneLine('#4c9aff', dpo(bars, p.length)),
  },
  {
    id: 'envelopes',
    label: 'MA Envelopes',
    category: 'Moving Averages',
    description: 'SMA basis ± fixed percent bands',
    pane: 'overlay',
    color: '#4c9aff',
    params: [
      { key: 'period', label: 'Period', default: 20, min: 1, max: 500 },
      { key: 'percent', label: 'Percent', default: 2.5, min: 0.1, max: 50, float: true },
    ],
    compute: (bars, p) => envelopes(bars, p.period, p.percent),
  },
  {
    id: 'dema',
    label: 'DEMA',
    category: 'Moving Averages',
    description: 'Double exponential moving average',
    pane: 'overlay',
    color: '#56b6c2',
    params: [{ key: 'length', label: 'Length', default: 20, min: 1, max: 500 }],
    compute: (bars, p) => oneLine('#56b6c2', dema(bars, p.length)),
  },
  {
    id: 'tema',
    label: 'TEMA',
    category: 'Moving Averages',
    description: 'Triple exponential moving average',
    pane: 'overlay',
    color: '#c678dd',
    params: [{ key: 'length', label: 'Length', default: 20, min: 1, max: 500 }],
    compute: (bars, p) => oneLine('#c678dd', tema(bars, p.length)),
  },
  {
    id: 'stochrsi',
    label: 'Stochastic RSI',
    category: 'Oscillators',
    description: 'Stochastic oscillator computed over the RSI (%K / %D)',
    pane: 'lower',
    color: '#4c9aff',
    params: [
      { key: 'rsiLen', label: 'RSI length', default: 14, min: 1, max: 100 },
      { key: 'stochLen', label: 'Stoch length', default: 14, min: 1, max: 100 },
      { key: 'smoothK', label: 'Smooth %K', default: 3, min: 1, max: 50 },
      { key: 'smoothD', label: 'Smooth %D', default: 3, min: 1, max: 50 },
    ],
    compute: (bars, p) => stochRsi(bars, p.rsiLen, p.stochLen, p.smoothK, p.smoothD),
  },
  {
    id: 'fisher',
    label: 'Fisher Transform',
    category: 'Oscillators',
    description: 'Gaussian-normalized price extreme detector with trigger',
    pane: 'lower',
    color: '#4c9aff',
    params: [{ key: 'length', label: 'Length', default: 9, min: 1, max: 100 }],
    compute: (bars, p) => fisher(bars, p.length),
  },
  {
    id: 'cmo',
    label: 'Chande Momentum',
    category: 'Oscillators',
    description: 'Chande Momentum Oscillator',
    pane: 'lower',
    color: '#e5c07b',
    params: [{ key: 'length', label: 'Length', default: 9, min: 1, max: 100 }],
    compute: (bars, p) => oneLine('#e5c07b', cmo(bars, p.length)),
  },
  {
    id: 'percentb',
    label: 'Bollinger %B',
    category: 'Oscillators',
    description: 'Position of price within the Bollinger Bands',
    pane: 'lower',
    color: '#61afef',
    params: [
      { key: 'period', label: 'Period', default: 20, min: 1, max: 200 },
      { key: 'mult', label: 'Mult', default: 2, min: 0.1, max: 10, float: true },
    ],
    compute: (bars, p) => oneLine('#61afef', bollingerPercentB(bars, p.period, p.mult)),
  },
  {
    id: 'bandwidth',
    label: 'Bollinger Bandwidth',
    category: 'Volatility',
    description: 'Bollinger Band width relative to the middle band (%)',
    pane: 'lower',
    color: '#e06c75',
    params: [
      { key: 'period', label: 'Period', default: 20, min: 1, max: 200 },
      { key: 'mult', label: 'Mult', default: 2, min: 0.1, max: 10, float: true },
    ],
    compute: (bars, p) => oneLine('#e06c75', bollingerBandwidth(bars, p.period, p.mult)),
  },
  {
    id: 'coppock',
    label: 'Coppock Curve',
    category: 'Oscillators',
    description: 'WMA of summed rate-of-change — long-term momentum',
    pane: 'lower',
    color: '#98c379',
    params: [
      { key: 'wmaLen', label: 'WMA length', default: 10, min: 1, max: 100 },
      { key: 'roc1', label: 'ROC 1', default: 14, min: 1, max: 100 },
      { key: 'roc2', label: 'ROC 2', default: 11, min: 1, max: 100 },
    ],
    compute: (bars, p) => oneLine('#98c379', coppock(bars, p.wmaLen, p.roc1, p.roc2)),
  },
]

export const indicatorById = (id: string): IndicatorDef | undefined =>
  INDICATORS.find((d) => d.id === id)

/** Distinct categories in first-seen order (for the dialog's sidebar). */
export const indicatorCategories = (): string[] => [...new Set(INDICATORS.map((d) => d.category))]

/**
 * Search + category filter for the indicator dialog. Empty query matches all;
 * `category === null` matches all categories. Matches label, id, and blurb.
 */
export function searchIndicators(query: string, category: string | null): IndicatorDef[] {
  const q = query.trim().toLowerCase()
  return INDICATORS.filter((d) => {
    if (category && d.category !== category) return false
    if (!q) return true
    return (
      d.label.toLowerCase().includes(q) ||
      d.id.toLowerCase().includes(q) ||
      (d.description?.toLowerCase().includes(q) ?? false)
    )
  })
}

/** Default params for a def, e.g. when adding a fresh instance from the menu. */
export const defaultParams = (def: IndicatorDef): Record<string, number> =>
  Object.fromEntries(def.params.map((p) => [p.key, p.default]))

/** A short label like "SMA 20" for the chart legend. */
export const instanceLabel = (def: IndicatorDef, params: Record<string, number>): string =>
  `${def.label} ${def.params.map((p) => params[p.key] ?? p.default).join(' ')}`.trim()
