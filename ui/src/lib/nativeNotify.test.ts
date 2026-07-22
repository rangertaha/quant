// Node test environment never sets __TAURI_INTERNALS__, so these exercise the
// plain-browser Notification path; the Tauri path is a thin dynamic-import
// call gated behind the same isTauri() check exercised in tauriEnv.test.ts.
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { ensureNotificationPermission, notify } from './nativeNotify'

class FakeNotification {
  static permission: NotificationPermission = 'default'
  static requestPermission = vi.fn(async () => FakeNotification.permission)
  title: string
  body?: string
  constructor(title: string, opts?: { body?: string }) {
    this.title = title
    this.body = opts?.body
    FakeNotification.instances.push(this)
  }
  static instances: FakeNotification[] = []
}

beforeEach(() => {
  FakeNotification.instances = []
  FakeNotification.permission = 'default'
  FakeNotification.requestPermission = vi.fn(async () => FakeNotification.permission)
  ;(globalThis as unknown as { Notification: unknown }).Notification = FakeNotification
})

afterEach(() => {
  delete (globalThis as unknown as { Notification?: unknown }).Notification
})

describe('ensureNotificationPermission (browser path)', () => {
  it('requests permission when default', async () => {
    await ensureNotificationPermission()
    expect(FakeNotification.requestPermission).toHaveBeenCalledTimes(1)
  })

  it('does not re-request once granted', async () => {
    FakeNotification.permission = 'granted'
    await ensureNotificationPermission()
    expect(FakeNotification.requestPermission).not.toHaveBeenCalled()
  })

  it('does not re-request once denied', async () => {
    FakeNotification.permission = 'denied'
    await ensureNotificationPermission()
    expect(FakeNotification.requestPermission).not.toHaveBeenCalled()
  })
})

describe('notify (browser path)', () => {
  it('fires a Notification when permission is granted', async () => {
    FakeNotification.permission = 'granted'
    await notify('Price alert', 'BTC-USD ↗ 50000 — now 50001')
    expect(FakeNotification.instances).toHaveLength(1)
    expect(FakeNotification.instances[0].title).toBe('Price alert')
    expect(FakeNotification.instances[0].body).toBe('BTC-USD ↗ 50000 — now 50001')
  })

  it('stays silent when permission is not granted', async () => {
    FakeNotification.permission = 'default'
    await notify('Price alert', 'x')
    expect(FakeNotification.instances).toHaveLength(0)
  })
})
