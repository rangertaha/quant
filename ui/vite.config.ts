import { defineConfig } from 'vite'
import react from '@vitejs/plugin-react'

// Tauri expects a fixed dev-server port and leaves the console for its own logs.
// https://v2.tauri.app/start/frontend/vite/
export default defineConfig({
  plugins: [react()],
  clearScreen: false,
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
