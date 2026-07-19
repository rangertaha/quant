import { useState } from 'react'
import { QuantClient } from '../lib/api'
import type { Connection } from '../lib/settings'
import { SecretsPanel } from './SecretsPanel'
import { PluginsPanel } from './PluginsPanel'

interface Props {
  connection: Connection
  onSave: (c: Connection) => void
  onClose: () => void
}

type Tab = 'connection' | 'plugins' | 'secrets'

export function SettingsModal({ connection, onSave, onClose }: Props) {
  const [tab, setTab] = useState<Tab>('connection')
  const [draft, setDraft] = useState<Connection>(connection)
  const [testMsg, setTestMsg] = useState<string>()

  // A client bound to the *draft* connection, so Secrets/Plugins tabs and the
  // connection test act against what you're editing, not the saved value.
  const client = new QuantClient({
    baseUrl: draft.baseUrl.replace(/\/+$/, ''),
    token: draft.token,
  })

  const test = async () => {
    setTestMsg('Testing…')
    try {
      const ok = await client.health()
      setTestMsg(`Connected: ${ok}`)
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
          {(['connection', 'plugins', 'secrets'] as Tab[]).map((t) => (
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
              <div className="conn-actions">
                <button className="btn" onClick={test}>
                  Test connection
                </button>
                <button
                  className="btn primary"
                  onClick={() => {
                    onSave(draft)
                    onClose()
                  }}
                >
                  Save
                </button>
              </div>
              {testMsg && <div className="test-msg">{testMsg}</div>}
            </div>
          )}

          {tab === 'plugins' && <PluginsPanel client={client} />}
          {tab === 'secrets' && <SecretsPanel client={client} />}
        </div>
      </div>
    </div>
  )
}
