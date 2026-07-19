import type { Bot } from '../types'

interface Props {
  bots: Bot[] | undefined
}

// Bottom-panel "Rhai" tab — the quant analogue of TradingView's Pine editor.
// Editing/compiling bot scripts and running custom registered actions requires
// server endpoints that don't exist yet (GET/PUT /bots/{name}/source, an action
// registry + /actions). Until then this lists the scripted bots and states the
// contract, matching the forward-compatible pattern used for Plugins.
export function RhaiPanel({ bots }: Props) {
  return (
    <div className="rhai">
      <div className="rhai-head">
        <span className="panel-header" style={{ background: 'transparent', padding: 0 }}>
          Rhai bots (Pine-equivalent)
        </span>
      </div>
      <div className="bot-strip">
        {(bots ?? []).map((b) => (
          <span key={b.name} className="badge">
            {b.name}
          </span>
        ))}
        {bots && bots.length === 0 && <span className="empty">No bots</span>}
      </div>
      <textarea
        className="rhai-editor"
        spellCheck={false}
        placeholder={
          '// Editing rhai bot source in-app needs server support:\n' +
          '//   GET/PUT /bots/{name}/source   (read + compile/reload)\n' +
          '//   custom actions: a rhai register-action API + /actions endpoints\n' +
          '// Tracked in docs/desktop-app-plan.md §4. Until then this is a preview.'
        }
        readOnly
      />
    </div>
  )
}
