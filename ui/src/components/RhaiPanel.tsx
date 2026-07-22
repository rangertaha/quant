import { useEffect, useRef, useState } from 'react'
import type { Bot } from '../types'
import { ApiError, QuantClient } from '../lib/api'

interface Props {
  client: QuantClient
  bots: Bot[] | undefined
  /** The bots poll's error — gates the panel after logout so the last
   * authenticated fleet's names don't linger (same pattern as AccountPanel). */
  botsError: Error | undefined
}

// The quant analogue of TradingView's Pine editor: pick a scripted bot, edit its
// source, hot-reload it (PUT /bots/{name}/source → supervisor swaps the decision
// logic in place, keeping the bot's position), and run the custom actions it
// registered (`fn action_*`). Actions run in the script sandbox — they return a
// value and cannot place orders. A compile error or a change to the deploy-time
// contract (instrument / signals) comes back as a domain no and the running
// script is left untouched.
export function RhaiPanel({ client, bots, botsError }: Props) {
  const [selected, setSelected] = useState<string>()
  const [source, setSource] = useState<string>('')
  const [scripted, setScripted] = useState(true)
  const [dirty, setDirty] = useState(false)
  const [saving, setSaving] = useState(false)
  const [running, setRunning] = useState(false)
  const [actions, setActions] = useState<string[]>([])
  const [argsText, setArgsText] = useState('')
  const [result, setResult] = useState<string>()
  const [error, setError] = useState<Error>()

  const names = (bots ?? []).map((b) => b.name)
  const active = selected ?? names[0]
  // Tracks the CURRENT active bot for async continuations below — `active`
  // itself is a derived value, not stable across an await, so run()/save()
  // capture the bot they started against and compare against this ref when
  // they resolve, dropping the update if the user switched bots meanwhile.
  const activeRef = useRef(active)
  activeRef.current = active

  useEffect(() => {
    if (!active) return
    let alive = true
    ;(async () => {
      try {
        const [src, acts] = await Promise.all([client.botSource(active), client.botActions(active)])
        if (!alive) return
        setSource(src.source ?? '')
        setScripted(src.scripted)
        setActions(acts)
        setDirty(false)
        setResult(undefined)
        setError(undefined)
      } catch (e) {
        if (alive) setError(e as Error)
      }
    })()
    return () => {
      alive = false
    }
  }, [client, active])

  const run = async (action: string) => {
    if (running) return // one in-flight action at a time — see the `running` guard on the buttons
    // Parse the optional args JSON once, up front — a malformed body should
    // fail here with a clear message, not reach the server.
    let args: unknown
    const trimmed = argsText.trim()
    if (trimmed) {
      try {
        args = JSON.parse(trimmed)
      } catch {
        setResult(`✗ args is not valid JSON: ${trimmed}`)
        return
      }
    }
    const botAtRun = active
    setRunning(true)
    setResult(`Running ${action}…`)
    try {
      const r = await client.runBotAction(botAtRun!, action, args)
      if (activeRef.current === botAtRun) setResult(JSON.stringify(r, null, 2))
    } catch (e) {
      if (activeRef.current === botAtRun) setResult(String(e))
    } finally {
      if (activeRef.current === botAtRun) setRunning(false)
    }
  }

  const save = async () => {
    if (!active) return
    const botAtSave = active
    setSaving(true)
    setResult('Reloading…')
    try {
      const r = await client.putBotSource(botAtSave, source)
      if (activeRef.current !== botAtSave) return // bot switched mid-save — its own load effect owns the UI now
      if (r.reloaded) {
        setActions(r.actions ?? [])
        setDirty(false)
        setResult(`✓ Reloaded ${botAtSave}`)
      } else {
        // Domain no: compile error or contract change — running script untouched.
        setResult(`✗ ${r.code ?? 'REJECTED'}: ${r.message ?? 'reload refused'}`)
      }
    } catch (e) {
      if (activeRef.current === botAtSave) setResult(String(e))
    } finally {
      if (activeRef.current === botAtSave) setSaving(false)
    }
  }

  // Auth gate from either signal: the source-load error (this panel's own
  // request) or the bots poll error (which otherwise leaves the previous
  // session's bot names in the dropdown after logout). The early return gates
  // the whole panel, dropdown included.
  const isAuthErr = (e: Error | undefined) =>
    e instanceof ApiError && (e.code === 'NO_TOKEN' || e.status === 401)
  const authNeeded = isAuthErr(error) || isAuthErr(botsError)
  if (authNeeded) {
    return (
      <div className="rhai">
        <div className="panel-note">Set an API token in Settings to edit bot scripts.</div>
      </div>
    )
  }

  return (
    <div className="rhai">
      <div className="rhai-head">
        <select
          className="input"
          value={active ?? ''}
          disabled={saving || running}
          onChange={(e) => setSelected(e.target.value)}
        >
          {names.length === 0 && <option value="">no bots</option>}
          {names.map((n) => (
            <option key={n} value={n}>
              {n}
            </option>
          ))}
        </select>
        {scripted && (
          <button
            className="btn small"
            disabled={!dirty || saving || !active}
            onClick={save}
            title="Hot-reload this bot's source (PUT /bots/{name}/source)"
          >
            {saving ? 'Reloading…' : dirty ? '● Save & reload' : 'Saved'}
          </button>
        )}
        <div className="action-buttons">
          {actions.map((a) => (
            <button
              key={a}
              className="btn small primary"
              disabled={running}
              onClick={() => void run(a)}
            >
              ▶ {a}
            </button>
          ))}
          {active && actions.length === 0 && <span className="muted">no custom actions</span>}
        </div>
      </div>

      {actions.length > 0 && (
        <input
          className="input rhai-args"
          value={argsText}
          spellCheck={false}
          placeholder='args JSON (optional) — e.g. {"factor": 2}'
          onChange={(e) => setArgsText(e.target.value)}
        />
      )}

      {error ? (
        <div className="panel-error">{error.message}</div>
      ) : (
        <textarea
          className="rhai-editor"
          spellCheck={false}
          readOnly={!scripted}
          value={
            scripted
              ? source
              : `// ${active ?? 'this bot'} is a compiled-in Rust strategy — no editable source.`
          }
          onChange={(e) => {
            setSource(e.target.value)
            setDirty(true)
          }}
        />
      )}

      {result && <pre className="result-box">{result}</pre>}
    </div>
  )
}
