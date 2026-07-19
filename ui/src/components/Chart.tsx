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
import { ema, rsi, sma, type LinePoint } from '../lib/indicators'

const toLine = (pts: LinePoint[]) => pts.map((p) => ({ time: p.time as UTCTimestamp, value: p.value }))

interface Props {
  bars: Bar[]
  chartType: ChartType
  indicators: IndicatorConfig
  tool: DrawTool
  onCrosshair?: (c: Crosshair | undefined) => void
}

const SMA_COLORS = ['#4c9aff', '#f5a623', '#9b59b6']
const EMA_COLORS = ['#2ecc71', '#e74c3c', '#1abc9c']

export function Chart({ bars, chartType, indicators, tool, onCrosshair }: Props) {
  const containerRef = useRef<HTMLDivElement | null>(null)
  const chartRef = useRef<IChartApi | null>(null)
  const mainRef = useRef<ISeriesApi<'Candlestick' | 'Line' | 'Area' | 'Bar'> | null>(null)
  const volumeRef = useRef<ISeriesApi<'Histogram'> | null>(null)
  const overlaysRef = useRef<ISeriesApi<'Line'>[]>([])
  const rsiRef = useRef<ISeriesApi<'Line'> | null>(null)
  const priceLinesRef = useRef<IPriceLine[]>([])

  // Latest props for imperative subscriptions, without re-subscribing.
  const toolRef = useRef(tool)
  toolRef.current = tool
  const barsRef = useRef(bars)
  barsRef.current = bars

  // Create the chart once.
  useEffect(() => {
    const el = containerRef.current
    if (!el) return

    const chart = createChart(el, {
      layout: {
        background: { type: ColorType.Solid, color: '#131722' },
        textColor: '#b2b5be',
        fontFamily: 'Inter, system-ui, sans-serif',
        panes: { separatorColor: '#2a2e39' },
      },
      grid: {
        vertLines: { color: '#1e222d' },
        horzLines: { color: '#1e222d' },
      },
      crosshair: { mode: CrosshairMode.Normal },
      rightPriceScale: { borderColor: '#2a2e39' },
      timeScale: { borderColor: '#2a2e39', timeVisible: true, secondsVisible: false },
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

    // Click-to-draw: horizontal price line at the clicked price.
    chart.subscribeClick((param: MouseEventParams) => {
      if (toolRef.current !== 'hline' || !param.point || !mainRef.current) return
      const price = mainRef.current.coordinateToPrice(param.point.y)
      if (price == null) return
      const line = mainRef.current.createPriceLine({
        price,
        color: '#f5a623',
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
      rsiRef.current = null
      overlaysRef.current = []
      priceLinesRef.current = []
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [])

  // Clear drawings when the tool is switched to 'clear'.
  useEffect(() => {
    if (tool === 'clear' && mainRef.current) {
      for (const l of priceLinesRef.current) mainRef.current.removePriceLine(l)
      priceLinesRef.current = []
    }
  }, [tool])

  // (Re)create the main price series when the chart type changes.
  useEffect(() => {
    const chart = chartRef.current
    if (!chart) return
    if (mainRef.current) {
      chart.removeSeries(mainRef.current)
      mainRef.current = null
      priceLinesRef.current = []
    }

    if (chartType === 'candles') {
      mainRef.current = chart.addSeries(CandlestickSeries, {
        upColor: '#26a69a',
        downColor: '#ef5350',
        borderVisible: false,
        wickUpColor: '#26a69a',
        wickDownColor: '#ef5350',
      })
    } else if (chartType === 'bars') {
      mainRef.current = chart.addSeries(BarSeries, { upColor: '#26a69a', downColor: '#ef5350' })
    } else if (chartType === 'line') {
      mainRef.current = chart.addSeries(LineSeries, { color: '#4c9aff', lineWidth: 2 })
    } else {
      mainRef.current = chart.addSeries(AreaSeries, {
        lineColor: '#4c9aff',
        topColor: 'rgba(76,154,255,0.4)',
        bottomColor: 'rgba(76,154,255,0.02)',
        lineWidth: 2,
      })
    }
    syncData()
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [chartType])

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
          color: b.close >= b.open ? '#26a69a55' : '#ef535055',
        })),
      )
      volumeRef.current = vol
    }

    // MA overlays (pane 0).
    for (const s of overlaysRef.current) chart.removeSeries(s)
    overlaysRef.current = []
    indicators.smaPeriods.forEach((p, i) => {
      const line = chart.addSeries(LineSeries, {
        color: SMA_COLORS[i % SMA_COLORS.length],
        lineWidth: 1,
        priceLineVisible: false,
        lastValueVisible: false,
        title: `SMA ${p}`,
      })
      line.setData(toLine(sma(bars, p)))
      overlaysRef.current.push(line)
    })
    indicators.emaPeriods.forEach((p, i) => {
      const line = chart.addSeries(LineSeries, {
        color: EMA_COLORS[i % EMA_COLORS.length],
        lineWidth: 1,
        priceLineVisible: false,
        lastValueVisible: false,
        title: `EMA ${p}`,
      })
      line.setData(toLine(ema(bars, p)))
      overlaysRef.current.push(line)
    })

    // RSI in a lower pane (pane 1).
    if (rsiRef.current) {
      chart.removeSeries(rsiRef.current)
      rsiRef.current = null
    }
    if (indicators.rsiPeriod) {
      const rsiSeries = chart.addSeries(
        LineSeries,
        { color: '#c678dd', lineWidth: 1, priceLineVisible: false, title: `RSI ${indicators.rsiPeriod}` },
        1,
      )
      rsiSeries.setData(toLine(rsi(bars, indicators.rsiPeriod)))
      rsiRef.current = rsiSeries
    }

    if (bars.length) chart.timeScale().fitContent()
  }

  return <div ref={containerRef} className="chart-canvas" />
}
