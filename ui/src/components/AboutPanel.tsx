import { useState } from 'react'
import { isTauri } from '../lib/tauriEnv'
import { checkForUpdates } from '../lib/updater'

// App version + the desktop-build update check. Reuses SettingsModal's
// existing conn-form/field/btn/test-msg classes rather than new CSS.
export function AboutPanel() {
  const [msg, setMsg] = useState<string>()
  const [installer, setInstaller] = useState<(() => Promise<void>) | null>(null)

  const check = async () => {
    setMsg('Checking…')
    setInstaller(null)
    const result = await checkForUpdates()
    if (result.status === 'unsupported') setMsg('Update checks are only available in the desktop build.')
    else if (result.status === 'not-configured') setMsg('Updates are not configured yet for this build.')
    else if (result.status === 'up-to-date') setMsg('You are on the latest version.')
    else if (result.status === 'error') setMsg(`Update check failed: ${result.message}`)
    else {
      setMsg(`Update ${result.version} is available.`)
      setInstaller(() => result.installAndRestart)
    }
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
        <button className="btn" onClick={() => void check()}>
          Check for Updates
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
