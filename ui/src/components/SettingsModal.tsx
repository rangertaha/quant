import { useMemo, useState } from 'react'
import { QuantClient } from '../lib/api'
import type { Connection } from '../lib/settings'
import type { ThemeControls } from '../lib/useTheme'
import { SecretsPanel } from './SecretsPanel'
import { PluginsPanel } from './PluginsPanel'
import { AppearancePanel } from './AppearancePanel'
import { AboutPanel } from './AboutPanel'

interface Props {
  connection: Connection
  onSave: (c: Connection) => void
  theme: ThemeControls
  onClose: () => void
  /** Verified auth state from the AuthProvider, shown beside the form. */
  authStatus: 'unauthenticated' | 'checking' | 'authenticated' | 'error'
  authError: string | null
  /** Drop the token (public-data mode). */
  onLogout: () => void
  /** Reset the connection to defaults. */
  onReset: () => void
}

type Tab = 'connection' | 'appearance' | 'plugins' | 'secrets' | 'about'

export function SettingsModal({
  connection,
  onSave,
  theme,
  onClose,
  authStatus,
  authError,
  onLogout,
  onReset,
}: Props) {
  const [tab, setTab] = useState<Tab>('connection')
  const [draft, setDraft] = useState<Connection>(connection)
  const [testMsg, setTestMsg] = useState<string>()

  // A client bound to the *draft* connection, so Secrets/Plugins tabs and the
  // connection test act against what you're editing, not the saved value.
  // Memoized on the draft: a fresh client identity each render would re-arm the
  // Secrets/Plugins load effects (their deps key on `client`) on every keystroke.
  const client = useMemo(
    () => new QuantClient({ baseUrl: draft.baseUrl.replace(/\/+$/, ''), token: draft.token }),
    [draft.baseUrl, draft.token],
  )

  // Test both layers: server reachability (public /health) and — when a token
  // is entered — token validity against the cheapest authed route. A green
  // "Connected" from /health alone was misleading next to a token field: a
  // wrong token still tested green.
  const test = async () => {
    setTestMsg('Testing…')
    try {
      const ok = await client.health()
      if (!draft.token) {
        setTestMsg(`Server ok: ${ok} — no token entered (public data only)`)
        return
      }
      try {
        await client.account()
        setTestMsg(`Server ok: ${ok} — token accepted`)
      } catch (e) {
        setTestMsg(`Server ok: ${ok} — token REJECTED: ${String(e)}`)
      }
    } catch (e) {
      setTestMsg(String(e))
    }
  }

  return (
    <div className="modal-backdrop" onClick={onClose}>
      <div className="modal" onClick={(e) => e.stopPropagation()}>
        <div className="modal-head">
          <h2>Settings</h2>
          <button className="icon-btn" onClick={onClose}>
            ×
          </button>
        </div>

        <div className="tabs">
          {(['connection', 'appearance', 'plugins', 'secrets', 'about'] as Tab[]).map((t) => (
            <button key={t} className={`tab ${tab === t ? 'active' : ''}`} onClick={() => setTab(t)}>
              {t[0].toUpperCase() + t.slice(1)}
            </button>
          ))}
        </div>

        <div className="modal-body">
          {tab === 'connection' && (
            <div className="conn-form">
              <label className="field">
                <span>Server URL</span>
                <input
                  className="input"
                  value={draft.baseUrl}
                  spellCheck={false}
                  placeholder="http://127.0.0.1:8080"
                  onChange={(e) => setDraft({ ...draft, baseUrl: e.target.value })}
                />
              </label>
              <label className="field">
                <span>API token (Bearer)</span>
                <input
                  className="input"
                  type="password"
                  value={draft.token}
                  spellCheck={false}
                  placeholder="QUANT_TOKEN"
                  onChange={(e) => setDraft({ ...draft, token: e.target.value })}
                />
              </label>
              <div className="conn-auth-status">
                {authStatus === 'authenticated' && <span className="auth-ok">● Signed in — token verified</span>}
                {authStatus === 'checking' && <span className="auth-checking">● Verifying token…</span>}
                {authStatus === 'unauthenticated' && (
                  <span className="auth-none">○ No token — public market data only</span>
                )}
                {authStatus === 'error' && (
                  <span className="auth-err" title={authError ?? undefined}>
                    ● Token rejected{authError ? ` — ${authError}` : ''}
                  </span>
                )}
              </div>
              <div className="conn-actions">
                <button className="btn" onClick={test}>
                  Test connection
                </button>
                <button
                  className="btn"
                  disabled={!connection.token}
                  title="Drop the token and continue with public data"
                  onClick={() => {
                    onLogout()
                    setDraft((d) => ({ ...d, token: '' }))
                  }}
                >
                  Log out
                </button>
                <button
                  className="btn"
                  title="Reset server URL and token to defaults"
                  onClick={() => {
                    onReset()
                    onClose()
                  }}
                >
                  Reset
                </button>
                <button
                  className="btn primary"
                  onClick={() => {
                    onSave(draft)
                    onClose()
                  }}
                >
                  Save &amp; sign in
                </button>
              </div>
              {testMsg && <div className="test-msg">{testMsg}</div>}
            </div>
          )}

          {tab === 'appearance' && <AppearancePanel theme={theme} />}
          {tab === 'plugins' && <PluginsPanel client={client} />}
          {tab === 'secrets' && <SecretsPanel client={client} />}
          {tab === 'about' && <AboutPanel />}
        </div>
      </div>
    </div>
  )
}
