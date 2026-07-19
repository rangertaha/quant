import { useEffect, useState } from 'react'
import type { Bot } from '../types'
import { ApiError, QuantClient } from '../lib/api'

interface Props {
  client: QuantClient
  bots: Bot[] | undefined
}

// The quant analogue of TradingView's Pine editor. This slice: pick a scripted
// bot, view its source (read-only), and run the custom actions it registered
// (`fn action_*`). Actions run in the script sandbox — they return a value and
// cannot place orders. Editing/reloading source is the next slice (needs
// PUT /bots/{name}/source + supervisor hot-reload).
export function RhaiPanel({ client, bots }: Props) {
  const [selected, setSelected] = useState<string>()
  const [source, setSource] = useState<string | null>(null)
  const [scripted, setScripted] = useState(true)
  const [actions, setActions] = useState<string[]>([])
  const [result, setResult] = useState<string>()
  const [error, setError] = useState<Error>()

  const names = (bots ?? []).map((b) => b.name)
  const active = selected ?? names[0]

  useEffect(() => {
    if (!active) return
    let alive = true
    ;(async () => {
      try {
        const [src, acts] = await Promise.all([client.botSource(active), client.botActions(active)])
        if (!alive) return
        setSource(src.source)
        setScripted(src.scripted)
        setActions(acts)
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
    setResult(`Running ${action}…`)
    try {
      const r = await client.runBotAction(active!, action)
      setResult(JSON.stringify(r, null, 2))
    } catch (e) {
      setResult(String(e))
    }
  }

  const authNeeded = error instanceof ApiError && (error.code === 'NO_TOKEN' || error.status === 401)

  return (
    <div className="rhai">
      <div className="rhai-head">
        <select
          className="input"
          value={active ?? ''}
          onChange={(e) => setSelected(e.target.value)}
        >
          {names.length === 0 && <option value="">no bots</option>}
          {names.map((n) => (
            <option key={n} value={n}>
              {n}
            </option>
          ))}
        </select>
        <div className="action-buttons">
          {actions.map((a) => (
            <button key={a} className="btn small primary" onClick={() => run(a)}>
              ▶ {a}
            </button>
          ))}
          {active && actions.length === 0 && <span className="muted">no custom actions</span>}
        </div>
      </div>

      {authNeeded ? (
        <div className="panel-note">Set an API token to view bot source and actions.</div>
      ) : error ? (
        <div className="panel-error">{error.message}</div>
      ) : (
        <textarea
          className="rhai-editor"
          spellCheck={false}
          readOnly
          value={
            scripted
              ? (source ?? '')
              : `// ${active ?? 'this bot'} is a compiled-in Rust strategy — no editable source.`
          }
        />
      )}

      {result && <pre className="result-box">{result}</pre>}
    </div>
  )
}
