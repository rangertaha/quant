// Export/import a LayoutDoc to/from a standalone .json file — the native
// file-dialog counterpart to autosave (which only ever writes to the
// in-browser store). Native save/open dialogs + filesystem access in the
// Tauri desktop build; a Blob download / <input type=file> picker in the
// plain browser build (dev server, or a future web deployment).
import { isLayoutDoc, type LayoutDoc } from './layouts'
import { isTauri } from './tauriEnv'

/** Parses and validates file content as a LayoutDoc. Exported standalone so
 * both I/O paths (and tests) share one validation rule — malformed or
 * hand-edited JSON must never reach the workspace/store unchecked. */
export function parseImportedLayoutDoc(text: string): LayoutDoc | null {
  let parsed: unknown
  try {
    parsed = JSON.parse(text)
  } catch {
    return null
  }
  return isLayoutDoc(parsed) ? parsed : null
}

export async function exportLayoutDoc(doc: LayoutDoc): Promise<void> {
  const json = JSON.stringify(doc, null, 2)
  const suggested = `${doc.name.replace(/[^\w -]+/g, '_') || 'layout'}.json`
  if (isTauri()) {
    const { save } = await import('@tauri-apps/plugin-dialog')
    const { writeTextFile } = await import('@tauri-apps/plugin-fs')
    const path = await save({ defaultPath: suggested, filters: [{ name: 'JSON', extensions: ['json'] }] })
    if (!path) return // user cancelled
    await writeTextFile(path, json)
    return
  }
  const blob = new Blob([json], { type: 'application/json' })
  const url = URL.createObjectURL(blob)
  const a = document.createElement('a')
  a.href = url
  a.download = suggested
  a.click()
  URL.revokeObjectURL(url)
}

/** Returns the imported doc, or null if the user cancelled or the file didn't
 * parse as a valid LayoutDoc (caller decides how to surface that). */
export async function importLayoutDoc(): Promise<LayoutDoc | null> {
  if (isTauri()) {
    const { open } = await import('@tauri-apps/plugin-dialog')
    const { readTextFile } = await import('@tauri-apps/plugin-fs')
    const path = await open({ multiple: false, directory: false, filters: [{ name: 'JSON', extensions: ['json'] }] })
    if (!path || Array.isArray(path)) return null
    return parseImportedLayoutDoc(await readTextFile(path))
  }
  return new Promise((resolve) => {
    const input = document.createElement('input')
    input.type = 'file'
    input.accept = 'application/json'
    input.onchange = () => {
      const file = input.files?.[0]
      if (!file) {
        resolve(null)
        return
      }
      file
        .text()
        .then((text) => resolve(parseImportedLayoutDoc(text)))
        .catch(() => resolve(null))
    }
    input.click()
  })
}
