import { useState, type ReactNode } from 'react'

export interface TabDef {
  key: string
  label: string
  content: ReactNode
}

interface Props {
  tabs: TabDef[]
  initial?: string
  className?: string
  /** Controlled active key. When set, `onActive` should update it. */
  active?: string
  onActive?: (key: string) => void
}

export function Tabs({ tabs, initial, className, active, onActive }: Props) {
  // Uncontrolled fallback: used only when `active` isn't supplied.
  const [internal, setInternal] = useState(initial ?? tabs[0]?.key)
  const activeKey = active ?? internal
  const current = tabs.find((t) => t.key === activeKey) ?? tabs[0]

  const select = (key: string) => {
    if (onActive) onActive(key)
    else setInternal(key)
  }

  return (
    <div className={`tabs-container ${className ?? ''}`}>
      <div className="tab-strip">
        {tabs.map((t) => (
          <button
            key={t.key}
            className={`tab-btn ${t.key === current?.key ? 'active' : ''}`}
            onClick={() => select(t.key)}
          >
            {t.label}
          </button>
        ))}
      </div>
      <div className="tab-content">
        {/* Every tab's content stays mounted, CSS-hidden when inactive —
            switching away used to fully unmount it, silently discarding any
            in-progress state a panel owned (an unsaved Rhai script edit, an
            alert draft, an order-ticket qty/side) with no warning, since a
            remount reloads from scratch. */}
        {tabs.map((t) => (
          <div key={t.key} className="tab-pane" hidden={t.key !== current?.key}>
            {t.content}
          </div>
        ))}
      </div>
    </div>
  )
}
