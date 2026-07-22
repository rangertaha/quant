/// <reference types="vitest/config" />
import { readFileSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import { defineConfig } from 'vite'
import react from '@vitejs/plugin-react'

// package.json is the single source of truth for the app version — read at
// config-load time and injected as a build-time constant (see the About tab
// in SettingsModal) rather than duplicated as a hardcoded string.
const pkg = JSON.parse(readFileSync(fileURLToPath(new URL('./package.json', import.meta.url)), 'utf-8'))

// Tauri expects a fixed dev-server port and leaves the console for its own logs.
// https://v2.tauri.app/start/frontend/vite/
export default defineConfig({
  plugins: [react()],
  clearScreen: false,
  define: {
    __APP_VERSION__: JSON.stringify(pkg.version),
  },
  build: {
    // The main chunk is React + React-DOM + lightweight-charts (the app's
    // core charting dependency) — investigated and confirmed necessary
    // weight, not bloat: every optional/native-shell import already goes
    // through a dynamic `import()` (updater.ts, layoutIO.ts, nativeNotify.ts,
    // nativeMenu.ts, fullscreen.ts), and this is a Tauri desktop build loaded
    // once from local disk into the webview, not fetched over a network per
    // session, so the gzip-over-the-wire framing behind Vite's default
    // warning doesn't apply. Raised rather than chasing a manualChunks split
    // that would add complexity purely to silence a message with no real
    // load-time consequence here.
    chunkSizeWarningLimit: 600,
  },
  // The single test config (a separate ui/vitest.config.ts existed briefly —
  // added independently while this branch still had the SciChart WASM
  // static-copy step it was trying to avoid dragging into test runs; now that
  // SciChart is gone entirely, two competing test configs was a pure landmine
  // — Vitest silently prefers vitest.config.ts over this block, so edits here
  // did nothing. jsdom (not node) because alerts.test.ts etc. need real DOM
  // globals (localStorage, Notification) via @testing-library/react.
  test: {
    environment: 'jsdom',
    globals: true,
    include: ['src/**/*.test.{ts,tsx}'],
  },
  server: {
    port: 5173,
    strictPort: true,
    host: false,
    watch: {
      // src-tauri is a Rust project — Vite has no business watching it.
      ignored: ['**/src-tauri/**'],
    },
    // Browser-dev proxy to `quant serve`. The server only opens CORS on the
    // public /events stream (by design — the Tauri build uses native HTTP), so
    // plain-browser dev points the app's Server URL at THIS origin and vite
    // forwards the API routes. Override the target with QUANT_SERVE_URL —
    // read once at config load, so changing it requires a dev-server restart.
    // Keys are anchored regexes (exact segment, then /, ? or end) — a bare
    // string key is a prefix match, which would also hijack e.g. /barsomething.
    proxy: Object.fromEntries(
      [
        'health', 'bars', 'symbols', 'search', 'quote', 'indicators', 'events',
        'account', 'bots', 'runs', 'jobs', 'alerts', 'brokers', 'commands',
        'plugins', 'secrets', 'signals', 'docs', 'openapi\\.yaml',
      ].map((p) => [
        `^/${p}(/|\\?|$)`,
        { target: process.env.QUANT_SERVE_URL ?? 'http://127.0.0.1:8088', changeOrigin: true },
      ]),
    ),
  },
})
