// Desktop notifications: routes through the native Tauri notification plugin
// (proper OS notification center integration) inside the desktop build, and
// the plain browser Notification API otherwise. Both paths are permission-
// gated and best-effort — a denied/unavailable permission is a silent no-op,
// matching how alerts.ts already treated the browser path.
import { isTauri } from './tauriEnv'

export async function ensureNotificationPermission(): Promise<void> {
  try {
    if (isTauri()) {
      const { isPermissionGranted, requestPermission } = await import('@tauri-apps/plugin-notification')
      if (!(await isPermissionGranted())) await requestPermission()
      return
    }
    if (typeof Notification !== 'undefined' && Notification.permission === 'default') {
      await Notification.requestPermission()
    }
  } catch {
    // Best-effort, as documented above — a plugin/permission-API failure
    // here must never surface as an unhandled rejection.
  }
}

export async function notify(title: string, body: string): Promise<void> {
  try {
    if (isTauri()) {
      const { isPermissionGranted, sendNotification } = await import('@tauri-apps/plugin-notification')
      if (await isPermissionGranted()) sendNotification({ title, body })
      return
    }
    if (typeof Notification !== 'undefined' && Notification.permission === 'granted') {
      new Notification(title, { body })
    }
  } catch {
    // Best-effort, as documented above — some webviews reject the
    // constructor form, and the plugin can throw if not yet initialized;
    // either way the caller's in-app UI still updates regardless.
  }
}
