// Desktop notifications: routes through the native Tauri notification plugin
// (proper OS notification center integration) inside the desktop build, and
// the plain browser Notification API otherwise. Both paths are permission-
// gated and best-effort — a denied/unavailable permission is a silent no-op,
// matching how alerts.ts already treated the browser path.
import { isTauri } from './tauriEnv'

export async function ensureNotificationPermission(): Promise<void> {
  if (isTauri()) {
    const { isPermissionGranted, requestPermission } = await import('@tauri-apps/plugin-notification')
    if (!(await isPermissionGranted())) await requestPermission().catch(() => {})
    return
  }
  if (typeof Notification !== 'undefined' && Notification.permission === 'default') {
    await Notification.requestPermission().catch(() => {})
  }
}

export async function notify(title: string, body: string): Promise<void> {
  if (isTauri()) {
    const { isPermissionGranted, sendNotification } = await import('@tauri-apps/plugin-notification')
    if (await isPermissionGranted()) sendNotification({ title, body })
    return
  }
  if (typeof Notification !== 'undefined' && Notification.permission === 'granted') {
    try {
      new Notification(title, { body })
    } catch {
      // Some webviews reject the constructor form; caller's in-app UI still updates.
    }
  }
}
