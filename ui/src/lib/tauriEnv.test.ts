import { afterEach, describe, expect, it } from 'vitest'
import { isTauri } from './tauriEnv'

describe('isTauri', () => {
  afterEach(() => {
    delete (globalThis as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__
  })

  it('is false in a plain browser/node environment', () => {
    expect(isTauri()).toBe(false)
  })

  it('is true once __TAURI_INTERNALS__ is present on globalThis', () => {
    ;(globalThis as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ = {}
    expect(isTauri()).toBe(true)
  })
})
