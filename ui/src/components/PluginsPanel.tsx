import { useCallback, useEffect, useState } from 'react'
import {
  ApiError,
  QuantClient,
  type PluginConfigUpdate,
  type PluginField,
  type PluginInfo,
} from '../lib/api'

interface Props {
  client: QuantClient
}

type Draft = { fields: Record<string, unknown>; enabled?: boolean }

// Configure any plugin: values default from the server's conf.d drop-in and are
// overridable here via PUT /plugins/{name}/config. Non-secret fields go in the
// `config` map; secret-typed fields bind to a secret NAME in the SecretStore
// (created on the Secrets tab) — values never travel through here.
//
// Until the server exposes /plugins this degrades to an honest empty state.
export function PluginsPanel({ client }: Props) {
  const [plugins, setPlugins] = useState<PluginInfo[]>()
  const [error, setError] = useState<Error>()
  const [drafts, setDrafts] = useState<Record<string, Draft>>({})
  const [savedMsg, setSavedMsg] = useState<string>()

  const load = useCallback(async () => {
    try {
      setPlugins(await client.plugins())
      setError(undefined)
    } catch (e) {
      setError(e as Error)
    }
  }, [client])

  useEffect(() => {
    load()
  }, [load])

  const notImplemented =
    error instanceof ApiError && (error.status === 404 || error.code.startsWith('HTTP_404'))
  const authNeeded = error instanceof ApiError && (error.code === 'NO_TOKEN' || error.status === 401)

  if (authNeeded) return <div className="panel-note">Set an API token to configure plugins.</div>

  if (notImplemented || (error && !plugins)) {
    return (
      <div className="plugins-empty">
        <div className="panel-note">This server doesn&apos;t expose plugin configuration.</div>
        <p className="muted">
          The panel uses <code>GET /plugins</code> and{' '}
          <code>PUT /plugins/&#123;name&#125;/config</code> — every plugin reports its config fields
          (defaults from the config file), editable here, with secret-typed fields bound to the
          Secrets store by name. A <code>404</code> means the connected server predates those routes;
          update it and this panel becomes a full editor with no frontend changes.
        </p>
      </div>
    )
  }

  const setField = (plugin: string, key: string, value: unknown) =>
    setDrafts((d) => ({
      ...d,
      [plugin]: { ...d[plugin], fields: { ...d[plugin]?.fields, [key]: value } },
    }))

  const setEnabled = (plugin: string, enabled: boolean) =>
    setDrafts((d) => ({ ...d, [plugin]: { ...d[plugin], fields: d[plugin]?.fields ?? {}, enabled } }))

  const save = async (p: PluginInfo) => {
    const draft = drafts[p.name]
    const update: PluginConfigUpdate = { config: {}, secrets: {} }
    if (draft?.enabled !== undefined) update.enabled = draft.enabled
    for (const f of p.fields) {
      if (!draft || !(f.key in draft.fields)) continue
      const v = draft.fields[f.key]
      if (f.type === 'secret') {
        // Only a real string binds a secret name; guarding on `typeof` avoids
        // sending "undefined"/"[object Object]" from a stray non-string draft.
        if (typeof v === 'string' && v.trim()) update.secrets![f.key] = v.trim()
      } else {
        update.config![f.key] = v
      }
    }
    try {
      await client.setPluginConfig(p.name, update)
      setSavedMsg(`Saved ${p.name}`)
      setDrafts((d) => ({ ...d, [p.name]: { fields: {} } }))
      await load()
    } catch (e) {
      setError(e as Error)
    }
  }

  return (
    <div className="plugins">
      {error && <div className="panel-error">{error.message}</div>}
      {savedMsg && <div className="test-msg">{savedMsg}</div>}
      {(plugins ?? []).map((p) => {
        const draft = drafts[p.name]
        const enabled = draft?.enabled ?? p.enabled
        return (
          <div key={p.name} className="plugin-card">
            <div className="plugin-head">
              <span className="plugin-name">{p.name}</span>
              <span className="badge">{p.kind}</span>
              <label className="plugin-enable">
                <input
                  type="checkbox"
                  checked={enabled}
                  onChange={(e) => setEnabled(p.name, e.target.checked)}
                />
                <span>enabled</span>
              </label>
            </div>
            <div className="plugin-fields">
              {p.fields.map((f) => (
                <FieldRow
                  key={f.key}
                  field={f}
                  draftValue={draft?.fields[f.key]}
                  onChange={(v) => setField(p.name, f.key, v)}
                />
              ))}
            </div>
            <div className="plugin-actions">
              <button className="btn primary" onClick={() => save(p)}>
                Save {p.name}
              </button>
            </div>
          </div>
        )
      })}
      {plugins && plugins.length === 0 && <div className="empty">No plugins reported</div>}
    </div>
  )
}

function FieldRow({
  field: f,
  draftValue,
  onChange,
}: {
  field: PluginField
  draftValue: unknown
  onChange: (v: unknown) => void
}) {
  const label = (
    <span title={f.help}>
      {f.key}
      {f.required ? ' *' : ''}
      {f.type === 'secret' ? ' 🔑' : ''}
      {f.requiredUnset ? <span className="req-warn"> unset</span> : ''}
    </span>
  )

  if (f.type === 'boolean') {
    const current = draftValue ?? f.value ?? false
    return (
      <label className="field row">
        {label}
        <input type="checkbox" checked={Boolean(current)} onChange={(e) => onChange(e.target.checked)} />
      </label>
    )
  }

  if (f.type === 'enum') {
    const current = String(draftValue ?? f.value ?? f.default ?? '')
    return (
      <label className="field">
        {label}
        <select className="input" value={current} onChange={(e) => onChange(e.target.value)}>
          {(f.options ?? []).map((o) => (
            <option key={o} value={o}>
              {o}
            </option>
          ))}
        </select>
      </label>
    )
  }

  if (f.type === 'secret') {
    // Bind a secret NAME (managed in the Secrets tab), never a value.
    const current = String(draftValue ?? f.secretRef ?? '')
    return (
      <label className="field">
        {label}
        <div className="secret-bind">
          <input
            className="input"
            placeholder="secret name"
            value={current}
            spellCheck={false}
            onChange={(e) => onChange(e.target.value)}
          />
          {f.secretSet && <span className="badge state-running">bound</span>}
        </div>
      </label>
    )
  }

  const current = String(draftValue ?? f.value ?? f.default ?? '')
  return (
    <label className="field">
      {label}
      <input
        className="input"
        type={f.type === 'number' ? 'number' : 'text'}
        value={current}
        onChange={(e) => onChange(f.type === 'number' ? Number(e.target.value) : e.target.value)}
      />
    </label>
  )
}
