import { useEffect, useRef } from 'react'
import {
  AreaSeries,
  BarSeries,
  CandlestickSeries,
  ColorType,
  CrosshairMode,
  HistogramSeries,
  LineSeries,
  LineStyle,
  createChart,
  type IChartApi,
  type IPriceLine,
  type ISeriesApi,
  type MouseEventParams,
  type UTCTimestamp,
} from 'lightweight-charts'
import type { Bar } from '../types'
import type { ChartType, Crosshair, DrawTool, IndicatorConfig } from '../lib/chartConfig'
import type { LinePoint } from '../lib/indicators'
import { indicatorById, instanceLabel } from '../lib/indicatorRegistry'
import { crosshairModeFor, drawToolById } from '../lib/drawToolRegistry'
import type { Palette } from '../lib/themes'

const toLine = (pts: LinePoint[]) => pts.map((p) => ({ time: p.time as UTCTimestamp, value: p.value }))

interface Props {
  bars: Bar[]
  chartType: ChartType
  indicators: IndicatorConfig
  tool: DrawTool
  palette: Palette
  onCrosshair?: (c: Crosshair | undefined) => void
}

// A hex color with an alpha suffix, for translucent fills/volume bars.
const alpha = (hex: string, a: string) => `${hex}${a}`

export function Chart({ bars, chartType, indicators, tool, palette, onCrosshair }: Props) {
  const containerRef = useRef<HTMLDivElement | null>(null)
  const chartRef = useRef<IChartApi | null>(null)
  const mainRef = useRef<ISeriesApi<'Candlestick' | 'Line' | 'Area' | 'Bar'> | null>(null)
  const volumeRef = useRef<ISeriesApi<'Histogram'> | null>(null)
  // Every indicator series (overlay or lower-pane), rebuilt from the registry.
  const indicatorSeriesRef = useRef<ISeriesApi<'Line'>[]>([])
  const priceLinesRef = useRef<IPriceLine[]>([])

  // Latest props for imperative subscriptions, without re-subscribing.
  const toolRef = useRef(tool)
  toolRef.current = tool
  const barsRef = useRef(bars)
  barsRef.current = bars
  // Latest palette for imperative (re)builds, without threading it through deps.
  const paletteRef = useRef(palette)
  paletteRef.current = palette

  // Create the chart once.
  useEffect(() => {
    const el = containerRef.current
    if (!el) return
    const p = paletteRef.current

    const chart = createChart(el, {
      layout: {
        background: { type: ColorType.Solid, color: p['--bg'] },
        textColor: p['--text-dim'],
        fontFamily: 'Inter, system-ui, sans-serif',
        panes: { separatorColor: p['--border'] },
      },
      grid: {
        vertLines: { color: p['--bg-2'] },
        horzLines: { color: p['--bg-2'] },
      },
      crosshair: { mode: CrosshairMode.Normal },
      rightPriceScale: { borderColor: p['--border'] },
      timeScale: { borderColor: p['--border'], timeVisible: true, secondsVisible: false },
      autoSize: true,
    })
    chartRef.current = chart

    const findBar = (t: unknown): Bar | undefined =>
      typeof t === 'number' ? barsRef.current.find((b) => b.time === t) : undefined

    chart.subscribeCrosshairMove((param: MouseEventParams) => {
      if (!onCrosshair) return
      const b = findBar(param.time)
      onCrosshair(
        b
          ? { time: b.time, open: b.open, high: b.high, low: b.low, close: b.close, volume: b.volume }
          : undefined,
      )
    })

    // Click-to-draw: registry-driven. A tool whose def declares `place: 'hline'`
    // drops a horizontal price line at the clicked price.
    chart.subscribeClick((param: MouseEventParams) => {
      if (drawToolById(toolRef.current)?.place !== 'hline' || !param.point || !mainRef.current)
        return
      const price = mainRef.current.coordinateToPrice(param.point.y)
      if (price == null) return
      const line = mainRef.current.createPriceLine({
        price,
        color: paletteRef.current['--warn'],
        lineWidth: 1,
        lineStyle: LineStyle.Dashed,
        axisLabelVisible: true,
        title: '',
      })
      priceLinesRef.current.push(line)
    })

    return () => {
      chart.remove()
      chartRef.current = null
      mainRef.current = null
      volumeRef.current = null
      indicatorSeriesRef.current = []
      priceLinesRef.current = []
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [])

  // Clear drawings when a tool that declares `clears` is selected, and reflect
  // the tool's crosshair mode (cursor = magnet, crosshair = normal).
  useEffect(() => {
    const chart = chartRef.current
    if (drawToolById(tool)?.clears && mainRef.current) {
      for (const l of priceLinesRef.current) mainRef.current.removePriceLine(l)
      priceLinesRef.current = []
    }
    if (chart) chart.applyOptions({ crosshair: { mode: crosshairModeFor(tool) } })
  }, [tool])

  // (Re)create the main price series when the chart type OR palette changes, so
  // a theme switch recolors the candles/line and redraws.
  useEffect(() => {
    const chart = chartRef.current
    if (!chart) return
    const p = palette
    if (mainRef.current) {
      chart.removeSeries(mainRef.current)
      mainRef.current = null
      priceLinesRef.current = []
    }

    if (chartType === 'candles') {
      mainRef.current = chart.addSeries(CandlestickSeries, {
        upColor: p['--up'],
        downColor: p['--down'],
        borderVisible: false,
        wickUpColor: p['--up'],
        wickDownColor: p['--down'],
      })
    } else if (chartType === 'bars') {
      mainRef.current = chart.addSeries(BarSeries, { upColor: p['--up'], downColor: p['--down'] })
    } else if (chartType === 'line') {
      mainRef.current = chart.addSeries(LineSeries, { color: p['--accent'], lineWidth: 2 })
    } else {
      mainRef.current = chart.addSeries(AreaSeries, {
        lineColor: p['--accent'],
        topColor: alpha(p['--accent'], '66'),
        bottomColor: alpha(p['--accent'], '05'),
        lineWidth: 2,
      })
    }
    syncData()
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [chartType, palette])

  // Recolor the chart frame (background, grid, axes) on a theme change.
  useEffect(() => {
    const chart = chartRef.current
    if (!chart) return
    chart.applyOptions({
      layout: {
        background: { type: ColorType.Solid, color: palette['--bg'] },
        textColor: palette['--text-dim'],
        panes: { separatorColor: palette['--border'] },
      },
      grid: {
        vertLines: { color: palette['--bg-2'] },
        horzLines: { color: palette['--bg-2'] },
      },
      rightPriceScale: { borderColor: palette['--border'] },
      timeScale: { borderColor: palette['--border'] },
    })
  }, [palette])

  // Push data whenever bars or indicator config change.
  useEffect(() => {
    syncData()
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [bars, indicators])

  function syncData() {
    const chart = chartRef.current
    const main = mainRef.current
    if (!chart || !main) return

    // Main series — shape depends on chart type.
    if (chartType === 'candles' || chartType === 'bars') {
      main.setData(
        bars.map((b) => ({
          time: b.time as UTCTimestamp,
          open: b.open,
          high: b.high,
          low: b.low,
          close: b.close,
        })),
      )
    } else {
      main.setData(bars.map((b) => ({ time: b.time as UTCTimestamp, value: b.close })))
    }

    // Volume.
    if (volumeRef.current) {
      chart.removeSeries(volumeRef.current)
      volumeRef.current = null
    }
    if (indicators.showVolume) {
      const vol = chart.addSeries(HistogramSeries, {
        priceFormat: { type: 'volume' },
        priceScaleId: '',
      })
      chart.priceScale('').applyOptions({ scaleMargins: { top: 0.82, bottom: 0 } })
      vol.setData(
        bars.map((b) => ({
          time: b.time as UTCTimestamp,
          value: b.volume,
          color: alpha(paletteRef.current[b.close >= b.open ? '--up' : '--down'], '55'),
        })),
      )
      volumeRef.current = vol
    }

    // Indicators, from the registry. Overlays draw on the price pane (0);
    // each lower-pane indicator gets its own pane (1, 2, …). Adding an
    // indicator to the app is adding a registry entry — nothing changes here.
    for (const s of indicatorSeriesRef.current) chart.removeSeries(s)
    indicatorSeriesRef.current = []
    let lowerPane = 0
    for (const item of indicators.items) {
      const def = indicatorById(item.defId)
      if (!def) continue
      const paneIndex = def.pane === 'lower' ? ++lowerPane : 0
      const line = chart.addSeries(
        LineSeries,
        {
          color: def.color,
          lineWidth: 1,
          priceLineVisible: false,
          lastValueVisible: false,
          title: instanceLabel(def, item.params),
        },
        paneIndex,
      )
      line.setData(toLine(def.compute(bars, item.params)))
      indicatorSeriesRef.current.push(line)
    }

    if (bars.length) chart.timeScale().fitContent()
  }

  return <div ref={containerRef} className="chart-canvas" />
}
