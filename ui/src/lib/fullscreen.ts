// Fullscreen toggle (F1): native window fullscreen in the Tauri desktop build,
// document fullscreen in the plain browser build. Both paths are async and
// best-effort — a denied browser request (no user gesture) resolves to no-op.

function isTauri(): boolean {
  return '__TAURI_INTERNALS__' in window
}

export async function toggleFullscreen(): Promise<void> {
  if (isTauri()) {
    // Dynamic import keeps the Tauri API out of the browser bundle path.
    const { getCurrentWindow } = await import('@tauri-apps/api/window')
    const win = getCurrentWindow()
    await win.setFullscreen(!(await win.isFullscreen()))
    return
  }
  if (document.fullscreenElement) {
    await document.exitFullscreen().catch(() => {})
  } else {
    await document.documentElement.requestFullscreen().catch(() => {})
  }
}
