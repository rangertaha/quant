import { describe, expect, it } from 'vitest'
import { checkForUpdates } from './updater'

describe('checkForUpdates', () => {
  it('reports unsupported outside the Tauri desktop build', async () => {
    // The node test environment never sets __TAURI_INTERNALS__; the Tauri
    // path (dynamic import of @tauri-apps/plugin-updater) is exercised
    // manually against the real desktop build, not under vitest.
    await expect(checkForUpdates()).resolves.toEqual({ status: 'unsupported' })
  })
})
