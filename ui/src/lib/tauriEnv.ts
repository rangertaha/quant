// Shared Tauri-vs-browser environment detection. `__TAURI_INTERNALS__` is
// injected onto the global object only inside a Tauri webview, so its
// presence is the standard way to branch desktop-native vs plain-browser code
// paths. Checked via `globalThis` (not `window`) so this is also safe to
// import under vitest's node test environment, where `window` is undefined.
export function isTauri(): boolean {
  return '__TAURI_INTERNALS__' in globalThis
}
