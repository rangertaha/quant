import { useCallback, useEffect, useState } from 'react'
import { ApiError, QuantClient, type SecretInfo, type SecretTestResult } from '../lib/api'

interface Props {
  client: QuantClient
}

// Manage venue/API credentials on the server. Values are write-only: the server
// returns names + fingerprints only (src/server/secrets.rs), never material, so
// this UI can confirm *which* key is loaded but can never read one back.
export function SecretsPanel({ client }: Props) {
  const [secrets, setSecrets] = useState<SecretInfo[]>([])
  const [error, setError] = useState<Error>()
  const [name, setName] = useState('')
  const [value, setValue] = useState('')
  const [busy, setBusy] = useState(false)
  const [tests, setTests] = useState<Record<string, SecretTestResult>>({})

  const load = useCallback(async () => {
    try {
      setSecrets(await client.secrets())
      setError(undefined)
    } catch (e) {
      setError(e as Error)
    }
  }, [client])

  useEffect(() => {
    load()
  }, [load])

  const authNeeded = error instanceof ApiError && (error.code === 'NO_TOKEN' || error.status === 401)

  const save = async () => {
    if (!name.trim() || !value) return
    setBusy(true)
    try {
      await client.setSecret(name.trim(), value)
      setName('')
      setValue('')
      await load()
    } catch (e) {
      setError(e as Error)
    } finally {
      setBusy(false)
    }
  }

  const remove = async (n: string) => {
    if (!confirm(`Delete secret "${n}"?`)) return
    try {
      await client.removeSecret(n)
      await load()
    } catch (e) {
      setError(e as Error)
    }
  }

  const test = async (n: string) => {
    try {
      const r = await client.testSecret(n)
      setTests((t) => ({ ...t, [n]: r }))
    } catch (e) {
      setError(e as Error)
    }
  }

  if (authNeeded) {
    return <div className="panel-note">Set an API token to manage secrets.</div>
  }

  return (
    <div className="secrets">
      {error && <div className="panel-error">{error.message}</div>}

      <div className="secret-form">
        <input
          className="input"
          placeholder="name (e.g. coinbase-api-key)"
          value={name}
          spellCheck={false}
          onChange={(e) => setName(e.target.value)}
        />
        <input
          className="input"
          type="password"
          placeholder="value (write-only)"
          value={value}
          onChange={(e) => setValue(e.target.value)}
        />
        <button className="btn" disabled={busy || !name.trim() || !value} onClick={save}>
          {busy ? 'Saving…' : 'Set'}
        </button>
      </div>

      <table className="secret-table">
        <thead>
          <tr>
            <th>Name</th>
            <th>Fingerprint</th>
            <th></th>
          </tr>
        </thead>
        <tbody>
          {secrets.map((s) => {
            const t = tests[s.name]
            return (
              <tr key={s.name}>
                <td className="mono">{s.name}</td>
                <td className="mono fingerprint">{s.fingerprint}</td>
                <td className="secret-actions">
                  {t && (
                    <span className={`badge ${t.ok ? 'state-running' : 'state-paused'}`}>
                      {t.ok ? 'ok' : (t.code ?? 'fail')}
                    </span>
                  )}
                  <button className="btn small" onClick={() => test(s.name)}>
                    Test
                  </button>
                  <button className="btn small danger" onClick={() => remove(s.name)}>
                    Delete
                  </button>
                </td>
              </tr>
            )
          })}
          {secrets.length === 0 && (
            <tr>
              <td colSpan={3} className="empty">
                No secrets set
              </td>
            </tr>
          )}
        </tbody>
      </table>
    </div>
  )
}
