/// <reference types="vitest/config" />
import { defineConfig } from 'vite'
import react from '@vitejs/plugin-react'
import { viteStaticCopy } from 'vite-plugin-static-copy'

// Tauri expects a fixed dev-server port and leaves the console for its own logs.
// https://v2.tauri.app/start/frontend/vite/
export default defineConfig({
  plugins: [
    react(),
    // SciChart 3D loads its WebAssembly at runtime. Serve the .wasm from the app
    // root (dev + build) rather than a CDN so the desktop app works offline. As
    // of SciChart v4 the .data file is embedded in the .wasm, so only the .wasm
    // (plus the no-simd fallback) needs copying.
    viteStaticCopy({
      targets: [
        { src: 'node_modules/scichart/_wasm/scichart3d.wasm', dest: '' },
        { src: 'node_modules/scichart/_wasm/scichart3d-nosimd.wasm', dest: '' },
      ],
    }),
  ],
  clearScreen: false,
  // First suites are pure logic (stores/transforms/indicators) — plain node
  // environment, no jsdom. DOM-needing layers add their own environment later.
  test: {
    environment: 'node',
    include: ['src/**/*.test.ts'],
  },
  server: {
    port: 5173,
    strictPort: true,
    host: false,
    watch: {
      // src-tauri is a Rust project — Vite has no business watching it.
      ignored: ['**/src-tauri/**'],
    },
  },
})
