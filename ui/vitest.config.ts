import { defineConfig } from 'vitest/config'
import react from '@vitejs/plugin-react'

// Kept separate from vite.config.ts so tests don't drag in the SciChart WASM
// static-copy step. jsdom gives the DOM globals (localStorage, Notification,
// canvas stubs) the lib modules touch.
export default defineConfig({
  plugins: [react()],
  test: {
    environment: 'jsdom',
    globals: true,
    include: ['src/**/*.test.{ts,tsx}'],
  },
})
