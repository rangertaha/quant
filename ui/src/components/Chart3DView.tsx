import { useMemo, useState } from 'react'
import { Chart3D } from './Chart3D'
import { chart3dAlgoById, chart3dAlgos, defaultParams } from '../lib/chart3dRegistry'
import type { Bar } from '../types'

interface Props {
  bars: Bar[]
}

/**
 * The 3D chart pane: pick a 3D algorithm, tune its parameters, and orbit the
 * resulting x/y/z surface or point cloud. Data-driven algorithms read the same
 * keyless OHLCV `bars` the 2D chart loaded.
 */
export function Chart3DView({ bars }: Props) {
  const algos = useMemo(() => chart3dAlgos(), [])
  const [algoId, setAlgoId] = useState(algos[0].id)
  const [params, setParams] = useState<Record<string, number>>(() => defaultParams(algos[0]))

  const algo = chart3dAlgoById(algoId)

  const selectAlgo = (id: string) => {
    setAlgoId(id)
    setParams(defaultParams(chart3dAlgoById(id)))
  }

  return (
    <div className="chart3d-view">
      <div className="chart3d-controls">
        <label className="chart3d-algo">
          <span>Algorithm</span>
          <select value={algoId} onChange={(e) => selectAlgo(e.target.value)}>
            {algos.map((a) => (
              <option key={a.id} value={a.id}>
                {a.title}
              </option>
            ))}
          </select>
        </label>
        <p className="chart3d-desc">{algo.description}</p>
        {algo.usesBars && bars.length === 0 && (
          <p className="chart3d-warn">This algorithm needs bar data — load a symbol first.</p>
        )}
        <div className="chart3d-params">
          {algo.params.map((p) => (
            <label key={p.key} className="chart3d-param">
              <span>
                {p.label}
                <em>{params[p.key]}</em>
              </span>
              <input
                type="range"
                min={p.min}
                max={p.max}
                step={p.step}
                value={params[p.key]}
                onChange={(e) => setParams((prev) => ({ ...prev, [p.key]: Number(e.target.value) }))}
              />
            </label>
          ))}
        </div>
      </div>
      <div className="chart3d-canvas-wrap">
        <Chart3D algo={algo} params={params} bars={bars} />
      </div>
    </div>
  )
}
