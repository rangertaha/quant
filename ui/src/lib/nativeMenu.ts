// Bridges native OS menu clicks (File/View/Help, built in src-tauri/src/lib.rs)
// into the React app. Menu items that need workspace state (export/import,
// update check) emit a `menu://*` event from Rust; this just subscribes and
// forwards to the handlers the caller supplies. No-op in the browser build —
// there is no native menu outside the Tauri window.
import { isTauri } from './tauriEnv'

export interface NativeMenuHandlers {
  onExportLayout: () => void
  onImportLayout: () => void
  onCheckUpdates: () => void
}

export function listenNativeMenu(handlers: NativeMenuHandlers): () => void {
  if (!isTauri()) return () => {}
  let cancelled = false
  let unlisten: Array<() => void> = []
  import('@tauri-apps/api/event').then(({ listen }) =>
    Promise.all([
      listen('menu://export-layout', () => handlers.onExportLayout()),
      listen('menu://import-layout', () => handlers.onImportLayout()),
      listen('menu://check-updates', () => handlers.onCheckUpdates()),
    ]).then((fns) => {
      if (cancelled) {
        fns.forEach((f) => f())
        return
      }
      unlisten = fns
    }),
  )
  return () => {
    cancelled = true
    unlisten.forEach((f) => f())
  }
}
