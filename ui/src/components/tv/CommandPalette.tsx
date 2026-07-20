import { useMemo, useState, type KeyboardEvent } from 'react'
import { buildCommands, filterCommands, type CommandContext } from '../../lib/commandRegistry'

interface Props {
  ctx: CommandContext
  onClose: () => void
}

// TradingView-style quick search (Cmd/Ctrl+K): one input over the command
// registry, arrow-key navigation, Enter to run. The command list is built from
// the other registries, so it grows automatically.
export function CommandPalette({ ctx, onClose }: Props) {
  const [query, setQuery] = useState('')
  const [active, setActive] = useState(0)
  const all = useMemo(() => buildCommands(ctx), [ctx])
  const results = useMemo(() => filterCommands(all, query), [all, query])

  const run = (i: number) => {
    const c = results[i]
    if (!c) return
    c.run()
    onClose()
  }

  const onKey = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.key === 'ArrowDown') {
      e.preventDefault()
      setActive((a) => Math.min(a + 1, results.length - 1))
    } else if (e.key === 'ArrowUp') {
      e.preventDefault()
      setActive((a) => Math.max(a - 1, 0))
    } else if (e.key === 'Enter') {
      e.preventDefault()
      run(active)
    } else if (e.key === 'Escape') {
      onClose()
    }
  }

  return (
    <div className="menu-backdrop" onClick={onClose}>
      <div className="cmd-palette" onClick={(e) => e.stopPropagation()}>
        <input
          className="cmd-input"
          autoFocus
          placeholder="Search commands — symbol, interval, indicator, tool…"
          value={query}
          onChange={(e) => {
            setQuery(e.target.value)
            setActive(0)
          }}
          onKeyDown={onKey}
        />
        <div className="cmd-list">
          {results.length === 0 && <div className="muted cmd-empty">No matching commands</div>}
          {results.map((c, i) => (
            <button
              key={c.id}
              className={`cmd-item ${i === active ? 'active' : ''}`}
              onMouseEnter={() => setActive(i)}
              onClick={() => run(i)}
            >
              <span className="cmd-title">{c.title}</span>
              <span className="cmd-group">{c.hint ?? c.group}</span>
            </button>
          ))}
        </div>
      </div>
    </div>
  )
}
