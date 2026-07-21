import { useEffect, useRef } from 'react'
import {
  CameraController,
  EDrawMeshAs,
  GradientColorPalette,
  MouseWheelZoomModifier3D,
  NumericAxis3D,
  OrbitModifier3D,
  ResetCamera3DModifier,
  SciChart3DSurface,
  SciChartJsNavyTheme,
  ScatterRenderableSeries3D,
  SpherePointMarker3D,
  SurfaceMeshRenderableSeries3D,
  UniformGridDataSeries3D,
  Vector3,
  XyzDataSeries3D,
  zeroArray2D,
  type TWebAssemblyChart3D,
} from 'scichart'
import type { Algo3D, Data3D } from '../lib/chart3dRegistry'
import { initSciChart } from '../lib/scichart'
import type { Bar } from '../types'

interface Props {
  algo: Algo3D
  params: Record<string, number>
  bars: Bar[]
}

// A viridis-like ramp for the surface height palette.
const GRADIENT = [
  { offset: 0, color: '#440154' },
  { offset: 0.25, color: '#3b528b' },
  { offset: 0.5, color: '#21918c' },
  { offset: 0.75, color: '#5ec962' },
  { offset: 1, color: '#fde725' },
]

/** Delete a renderable series and every WASM-backed object hanging off it.
 *  `renderableSeries.clear()` only DETACHES — the native (WASM heap) allocations
 *  are not reclaimed by JS GC, so they must be `.delete()`d explicitly. The
 *  SciChart types don't expose all of these sub-objects, hence the `any` reads. */
function disposeSeries(rs: unknown) {
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  const s = rs as any
  s?.dataSeries?.delete?.()
  s?.meshColorPalette?.delete?.()
  s?.pointMarker?.delete?.()
  s?.delete?.()
}

/** Render one algorithm's x/y/z output onto the surface, reusing nothing. */
function draw(chart: TWebAssemblyChart3D, data: Data3D) {
  const { sciChart3DSurface, wasmContext } = chart
  // Delete the previous series + their data BEFORE clearing, so a redraw (e.g.
  // dragging a parameter slider fires this on every value) doesn't leak native
  // memory that `clear()` merely orphans.
  const previous = sciChart3DSurface.renderableSeries.asArray()
  sciChart3DSurface.renderableSeries.clear()
  previous.forEach(disposeSeries)

  if (data.kind === 'surface') {
    const zCount = data.y.length
    const xCount = data.y[0]?.length ?? 0
    if (zCount === 0 || xCount === 0) return // nothing to draw (e.g. no bars loaded yet)
    // UniformGridDataSeries3D wants a `yValues[z][x]` grid.
    const yValues = zeroArray2D([zCount, xCount])
    for (let z = 0; z < zCount; z++) for (let x = 0; x < xCount; x++) yValues[z][x] = data.y[z][x]

    const dataSeries = new UniformGridDataSeries3D(wasmContext, {
      yValues,
      xStep: data.xStep,
      zStep: data.zStep,
      xStart: data.xStart,
      zStart: data.zStart,
    })
    const palette = new GradientColorPalette(wasmContext, { gradientStops: GRADIENT })
    sciChart3DSurface.renderableSeries.add(
      new SurfaceMeshRenderableSeries3D(wasmContext, {
        dataSeries,
        drawMeshAs: EDrawMeshAs.SOLID_WIREFRAME,
        meshColorPalette: palette,
        opacity: 0.95,
        drawSkirt: false,
      }),
    )
  } else {
    if (data.points.length === 0) return
    const xyz = new XyzDataSeries3D(wasmContext)
    for (const pt of data.points) xyz.append(pt.x, pt.y, pt.z)
    sciChart3DSurface.renderableSeries.add(
      new ScatterRenderableSeries3D(wasmContext, {
        dataSeries: xyz,
        pointMarker: new SpherePointMarker3D(wasmContext, { size: 3, fill: '#5ec962' }),
      }),
    )
  }
}

/**
 * A SciChart 3D surface that renders a selected 3D algorithm's x/y/z output.
 * Orbit with the mouse, wheel to zoom, double-click to reset the camera.
 */
export function Chart3D({ algo, params, bars }: Props) {
  const divRef = useRef<HTMLDivElement | null>(null)
  const chartRef = useRef<TWebAssemblyChart3D | null>(null)
  // The latest inputs, read by the async init once the surface is ready.
  const latest = useRef({ algo, params, bars })
  latest.current = { algo, params, bars }

  // Create the surface once, on mount.
  useEffect(() => {
    initSciChart()
    let disposed = false
    const div = divRef.current
    if (!div) return

    SciChart3DSurface.create(div, { theme: new SciChartJsNavyTheme() })
      .then((chart) => {
        if (disposed) {
          chart.sciChart3DSurface.delete()
          return
        }
        const { sciChart3DSurface, wasmContext } = chart
        const cur = latest.current
        sciChart3DSurface.camera = new CameraController(wasmContext, {
          position: new Vector3(-200, 200, 200),
          target: new Vector3(0, 50, 0),
        })
        sciChart3DSurface.worldDimensions = new Vector3(200, 100, 200)
        sciChart3DSurface.xAxis = new NumericAxis3D(wasmContext, { axisTitle: cur.algo.axes[0] })
        sciChart3DSurface.yAxis = new NumericAxis3D(wasmContext, { axisTitle: cur.algo.axes[1] })
        sciChart3DSurface.zAxis = new NumericAxis3D(wasmContext, { axisTitle: cur.algo.axes[2] })
        sciChart3DSurface.chartModifiers.add(
          new OrbitModifier3D(),
          new MouseWheelZoomModifier3D(),
          new ResetCamera3DModifier(),
        )
        chartRef.current = chart
        draw(chart, cur.algo.compute(cur.params, cur.bars))
      })
      .catch((e) => {
        // A WASM/load failure must not take down the app; the pane stays blank.
        console.error('[Chart3D] failed to create surface', e)
      })

    return () => {
      disposed = true
      chartRef.current?.sciChart3DSurface.delete()
      chartRef.current = null
    }
  }, [])

  // Re-render when the algorithm, its params, or the bars change. Guarded like
  // the initial draw (whose .catch swallows errors) so a throw from compute/draw
  // on a degenerate input leaves the pane as-is instead of crashing React.
  useEffect(() => {
    const chart = chartRef.current
    if (!chart) return
    try {
      chart.sciChart3DSurface.xAxis.axisTitle = algo.axes[0]
      chart.sciChart3DSurface.yAxis.axisTitle = algo.axes[1]
      chart.sciChart3DSurface.zAxis.axisTitle = algo.axes[2]
      draw(chart, algo.compute(params, bars))
    } catch (e) {
      console.error('[Chart3D] draw failed', e)
    }
  }, [algo, params, bars])

  return <div ref={divRef} className="chart-canvas" style={{ width: '100%', height: '100%' }} />
}
