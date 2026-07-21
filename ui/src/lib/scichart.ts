// One-time SciChart setup for the 3D charts.
//
// Community version: no commercial license is set. A free community license key
// (registered at scichart.com) may be supplied via `VITE_SCICHART_KEY`; without
// one SciChart runs in its community mode. The WebAssembly is served from the
// app root (see vite.config.ts) rather than a CDN, so the desktop app works
// offline.
import { SciChart3DSurface, SciChartSurface } from 'scichart'

let configured = false

/** Configure SciChart once, before the first surface is created. Idempotent. */
export function initSciChart(): void {
  if (configured) return
  configured = true

  const key = import.meta.env.VITE_SCICHART_KEY
  if (key) {
    SciChart3DSurface.setRuntimeLicenseKey(key)
    SciChartSurface.setRuntimeLicenseKey(key)
  }

  // The .wasm (with its data embedded, as of SciChart v4) is copied to the app
  // root by vite-plugin-static-copy; the no-simd fallback sits beside it.
  const wasmUrl = `${import.meta.env.BASE_URL}scichart3d.wasm`
  SciChart3DSurface.configure({ wasmUrl })
}
