import { useRef, useState } from 'react'
import { isTauri } from '../lib/tauriEnv'
import { checkForUpdates } from '../lib/updater'

// App version + the desktop-build update check. Reuses SettingsModal's
// existing conn-form/field/btn/test-msg classes rather than new CSS.
export function AboutPanel() {
  const [msg, setMsg] = useState<string>()
  const [installer, setInstaller] = useState<(() => Promise<void>) | null>(null)
  const [checking, setChecking] = useState(false)
  // Guards a double-click: two concurrent checks would otherwise both write
  // `msg`/`installer` on resolution, and whichever landed LAST would win —
  // not whichever was clicked last. `checking` disables the button so a
  // second click can't fire while one is in flight; `seq` is the belt-and-
  // suspenders check in case that's ever bypassed (e.g. a future keyboard
  // shortcut wired straight to `check`).
  const seq = useRef(0)

  const check = async () => {
    const mine = ++seq.current
    setChecking(true)
    setMsg('Checking…')
    setInstaller(null)
    const result = await checkForUpdates()
    if (mine !== seq.current) return
    if (result.status === 'unsupported') setMsg('Update checks are only available in the desktop build.')
    else if (result.status === 'up-to-date') setMsg('You are on the latest version.')
    else if (result.status === 'error')
      setMsg(`Update check failed: ${result.message} — if updates aren't set up yet, see docs/desktop-updater-setup.md.`)
    else {
      setMsg(`Update ${result.version} is available.`)
      setInstaller(() => result.installAndRestart)
    }
    setChecking(false)
  }

  return (
    <div className="conn-form">
      <div className="field">
        <span>Quant Terminal</span>
        <div className="test-msg">
          v{__APP_VERSION__} · {isTauri() ? 'Desktop (Tauri)' : 'Browser'}
        </div>
      </div>
      <div className="conn-actions">
        <button className="btn" disabled={checking} onClick={() => void check()}>
          {checking ? 'Checking…' : 'Check for Updates'}
        </button>
        {installer && (
          <button className="btn primary" onClick={() => void installer()}>
            Install &amp; Restart
          </button>
        )}
      </div>
      {msg && <div className="test-msg">{msg}</div>}
    </div>
  )
}
