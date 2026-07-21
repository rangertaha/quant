// Registry of 3D ALGORITHMS — each produces x/y/z data the SciChart 3D chart
// renders. Mirrors the indicator / chart-type / panel registries: one entry per
// algorithm, declaring its params and a pure `compute`. Adding a 3D algorithm is
// one entry here; Chart3D picks the renderer from the returned `kind`.
//
// Two output shapes:
//   - 'surface'  a uniform grid height-map  y = f(x, z)   (a mesh)
//   - 'scatter'  an explicit list of (x, y, z) points     (a point cloud)
//
// Algorithms are pure and self-contained (no API keys); the bar-driven ones read
// the same OHLCV `bars` the 2D chart already loads from a keyless feed.
import type { Bar } from '../types'

/** A uniform-grid height-map: `y[zi][xi]` over `x = xStart + xi*xStep`, etc. */
export interface Surface3D {
  kind: 'surface'
  y: number[][]
  xStart: number
  xStep: number
  zStart: number
  zStep: number
}

/** An explicit point cloud / trajectory. */
export interface Scatter3D {
  kind: 'scatter'
  points: { x: number; y: number; z: number }[]
}

export type Data3D = Surface3D | Scatter3D

export interface Algo3DParam {
  key: string
  label: string
  min: number
  max: number
  step: number
  default: number
}

export interface Algo3D {
  id: string
  title: string
  description: string
  /** Axis titles, in order [x, y, z]. */
  axes: [string, string, string]
  params: Algo3DParam[]
  /** Whether `compute` reads `bars` (a data feed); false = purely generated. */
  usesBars?: boolean
  compute(params: Record<string, number>, bars: Bar[]): Data3D
}

// -- helpers ----------------------------------------------------------------

/** Build a `size × size` grid of `f(x, z)` centred on the origin over `±extent`. */
function grid(size: number, extent: number, f: (x: number, z: number) => number): Surface3D {
  const step = (2 * extent) / (size - 1)
  const start = -extent
  const y: number[][] = []
  for (let zi = 0; zi < size; zi++) {
    const row: number[] = []
    const z = start + zi * step
    for (let xi = 0; xi < size; xi++) {
      row.push(f(start + xi * step, z))
    }
    y.push(row)
  }
  return { kind: 'surface', y, xStart: start, xStep: step, zStart: start, zStep: step }
}

const p = (key: string, label: string, min: number, max: number, step: number, def: number): Algo3DParam => ({
  key,
  label,
  min,
  max,
  step,
  default: def,
})

// -- algorithms -------------------------------------------------------------

/** A radial ripple `y = A·sin(f·r)/(1+r)` — the classic 3D surface demo. */
const ripple: Algo3D = {
  id: 'ripple',
  title: 'Radial ripple',
  description: 'y = A·sin(f·r) / (1 + r), r = √(x²+z²). A radially-decaying wave.',
  axes: ['x', 'y', 'z'],
  params: [p('res', 'Resolution', 16, 128, 1, 64), p('amp', 'Amplitude', 1, 100, 1, 40), p('freq', 'Frequency', 0.1, 2, 0.05, 0.5)],
  compute: (q) =>
    grid(Math.round(q.res), 40, (x, z) => {
      const r = Math.sqrt(x * x + z * z)
      return (q.amp * Math.sin(q.freq * r)) / (1 + 0.15 * r)
    }),
}

/** A hyperbolic paraboloid `y = (x² − z²)·k` — a saddle. */
const saddle: Algo3D = {
  id: 'saddle',
  title: 'Saddle (hyperbolic paraboloid)',
  description: 'y = k·(x² − z²). A saddle surface with one up and one down axis.',
  axes: ['x', 'y', 'z'],
  params: [p('res', 'Resolution', 16, 128, 1, 64), p('k', 'Curvature ×100', 1, 20, 1, 6)],
  compute: (q) => {
    const k = q.k / 1000
    return grid(Math.round(q.res), 40, (x, z) => k * (x * x - z * z))
  },
}

/** A 2-D Gaussian peak `y = A·exp(−(x²+z²)/2σ²)`. */
const gaussian: Algo3D = {
  id: 'gaussian',
  title: 'Gaussian peak',
  description: 'y = A·exp(−(x²+z²)/2σ²). A single smooth bell.',
  axes: ['x', 'y', 'z'],
  params: [p('res', 'Resolution', 16, 128, 1, 64), p('amp', 'Amplitude', 1, 100, 1, 60), p('sigma', 'Spread σ', 4, 40, 1, 14)],
  compute: (q) =>
    grid(Math.round(q.res), 40, (x, z) => q.amp * Math.exp(-(x * x + z * z) / (2 * q.sigma * q.sigma))),
}

/** The Lorenz attractor — a deterministic-chaos trajectory in x/y/z. */
const lorenz: Algo3D = {
  id: 'lorenz',
  title: 'Lorenz attractor',
  description: 'The Lorenz system integrated forward — a chaotic (x, y, z) trajectory.',
  axes: ['x', 'y', 'z'],
  params: [p('steps', 'Steps', 500, 20000, 100, 8000), p('sigma', 'σ', 1, 20, 0.5, 10), p('rho', 'ρ', 1, 60, 0.5, 28), p('beta', 'β ×10', 5, 60, 1, 27)],
  compute: (q) => {
    const beta = q.beta / 10
    const dt = 0.008
    let x = 0.1
    let y = 0
    let z = 0
    const points: { x: number; y: number; z: number }[] = []
    const n = Math.round(q.steps)
    for (let i = 0; i < n; i++) {
      const dx = q.sigma * (y - x)
      const dy = x * (q.rho - z) - y
      const dz = x * y - beta * z
      x += dx * dt
      y += dy * dt
      z += dz * dt
      points.push({ x, y: z, z: y }) // map Lorenz z -> chart height (y)
    }
    return { kind: 'scatter', points }
  },
}

/** A price surface from the loaded bars: x = bar index, z = lag, y = close.
 *  Renders how the recent close series looks lagged against itself — a simple
 *  data-driven surface off the keyless OHLCV feed. */
const priceSurface: Algo3D = {
  id: 'price-surface',
  title: 'Price lag surface (from bars)',
  description: 'x = bar, z = lag, y = close at (bar − lag). A surface off the loaded OHLCV.',
  axes: ['bar', 'price', 'lag'],
  usesBars: true,
  params: [p('bars', 'Bars', 20, 400, 10, 160), p('lags', 'Lags', 4, 60, 1, 24)],
  compute: (q, bars) => {
    const nBars = Math.min(Math.round(q.bars), bars.length)
    const nLags = Math.round(q.lags)
    const slice = bars.slice(bars.length - nBars)
    const y: number[][] = []
    for (let lag = 0; lag < nLags; lag++) {
      const row: number[] = []
      for (let i = 0; i < nBars; i++) {
        const j = i - lag
        row.push(j >= 0 ? slice[j].close : slice[0].close)
      }
      y.push(row)
    }
    return { kind: 'surface', y, xStart: 0, xStep: 1, zStart: 0, zStep: 1 }
  },
}

const ALGOS: Algo3D[] = [ripple, saddle, gaussian, lorenz, priceSurface]

export const chart3dAlgos = (): Algo3D[] => ALGOS
export const chart3dAlgoById = (id: string): Algo3D => ALGOS.find((a) => a.id === id) ?? ALGOS[0]

/** Default params for an algorithm (each param at its `default`). */
export function defaultParams(algo: Algo3D): Record<string, number> {
  return Object.fromEntries(algo.params.map((pp) => [pp.key, pp.default]))
}
