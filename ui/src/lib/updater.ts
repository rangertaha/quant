// Desktop auto-update check (Tauri plugin-updater). Inert in the browser
// build. Also inert in the desktop build until a real signing keypair +
// release manifest endpoint are configured in tauri.conf.json — see
// docs/desktop-updater-setup.md; that step is left to the user because it
// mints a private signing key, which this assistant must never generate or
// handle on someone's behalf.
import { isTauri } from './tauriEnv'

export type UpdateCheckResult =
  | { status: 'unsupported' }
  | { status: 'error'; message: string }
  | { status: 'up-to-date' }
  | { status: 'available'; version: string; installAndRestart: () => Promise<void> }

export async function checkForUpdates(): Promise<UpdateCheckResult> {
  if (!isTauri()) return { status: 'unsupported' }
  try {
    const { check } = await import('@tauri-apps/plugin-updater')
    const update = await check()
    if (!update) return { status: 'up-to-date' }
    return {
      status: 'available',
      version: update.version,
      installAndRestart: async () => {
        await update.downloadAndInstall()
        const { relaunch } = await import('@tauri-apps/plugin-process')
        await relaunch()
      },
    }
  } catch (e) {
    // Surfaced verbatim rather than pattern-matched into a friendlier
    // "not configured" status: a real network/DNS failure against a
    // genuinely-configured endpoint can also mention "endpoint" or similar
    // in its message, and guessing wrong there would hide an actual outage
    // behind a reassuring "not set up yet" — worse than a plain error. The
    // caller's copy (see AboutPanel.tsx) points at the setup doc for anyone
    // seeing this before completing docs/desktop-updater-setup.md.
    return { status: 'error', message: String(e) }
  }
}
