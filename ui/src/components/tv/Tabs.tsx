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
}

export function Tabs({ tabs, initial, className }: Props) {
  const [active, setActive] = useState(initial ?? tabs[0]?.key)
  const current = tabs.find((t) => t.key === active) ?? tabs[0]

  return (
    <div className={`tabs-container ${className ?? ''}`}>
      <div className="tab-strip">
        {tabs.map((t) => (
          <button
            key={t.key}
            className={`tab-btn ${t.key === current?.key ? 'active' : ''}`}
            onClick={() => setActive(t.key)}
          >
            {t.label}
          </button>
        ))}
      </div>
      <div className="tab-content">{current?.content}</div>
    </div>
  )
}
