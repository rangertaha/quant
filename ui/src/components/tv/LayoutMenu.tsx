import { useState } from 'react'
import { LAYOUTS, listLayoutDocs, type LayoutDoc, type LayoutId } from '../../lib/layouts'

interface Props {
  layout: LayoutId
  onLayout: (id: LayoutId) => void
  /** The open layout document (autosave target). */
  docId: string
  docName: string
  onOpenDoc: (id: string) => void
  onSaveAs: (name: string) => void
  onRenameDoc: (name: string) => void
  onDeleteDoc: (id: string) => void
}

// Grid icon for a layout id — a tiny schematic of the cell arrangement.
function LayoutGlyph({ id }: { id: LayoutId }) {
  const cls = `lg lg-${id}`
  const cells = { '1': 1, '2h': 2, '2v': 2, '3': 3, '4': 4 }[id]
  return (
    <span className={cls}>
      {Array.from({ length: cells }, (_, i) => (
        <span key={i} className="lg-cell" />
      ))}
    </span>
  )
}

// Multi-chart layout picker + named layout documents. The top row switches the
// grid; below it, saved layout documents can be opened, saved-as, renamed, and
// deleted (the open one autosaves continuously, so there is no explicit save).
export function LayoutMenu(props: Props) {
  const { layout, onLayout, docId, docName, onOpenDoc, onSaveAs, onRenameDoc, onDeleteDoc } = props
  const [open, setOpen] = useState(false)
  // Saved docs are read fresh each time the menu opens — the store is the truth.
  const [docs, setDocs] = useState<LayoutDoc[]>([])
  const [name, setName] = useState('')
  const toggle = () => {
    if (!open) {
      setDocs(listLayoutDocs())
      setName('')
    }
    setOpen((v) => !v)
  }
  return (
    <div className="layout-menu" onMouseLeave={() => setOpen(false)}>
      <button className="tb-icon" title={`Chart layout — ${docName}`} onClick={toggle}>
        <LayoutGlyph id={layout} />
      </button>
      {open && (
        <div className="layout-pop">
          <div className="layout-grid-row">
            {LAYOUTS.map((l) => (
              <button
                key={l.id}
                className={`layout-opt ${l.id === layout ? 'active' : ''}`}
                title={l.label}
                onClick={() => {
                  onLayout(l.id)
                  setOpen(false)
                }}
              >
                <LayoutGlyph id={l.id} />
              </button>
            ))}
          </div>
          <div className="layout-docs">
            <div className="layout-docs-title">Layouts</div>
            {docs.map((d) => (
              <div key={d.id} className={`layout-doc ${d.id === docId ? 'active' : ''}`}>
                <button
                  className="layout-doc-name"
                  title={new Date(d.updatedAt).toLocaleString()}
                  onClick={() => {
                    onOpenDoc(d.id)
                    setOpen(false)
                  }}
                >
                  {d.id === docId ? `● ${docName}` : d.name}
                </button>
                {d.id !== docId && (
                  <button
                    className="layout-doc-del"
                    title={`Delete "${d.name}"`}
                    onClick={() => {
                      onDeleteDoc(d.id)
                      setDocs(listLayoutDocs().filter((x) => x.id !== d.id))
                    }}
                  >
                    ×
                  </button>
                )}
              </div>
            ))}
            <div className="layout-doc-new">
              <input
                className="layout-doc-input"
                placeholder="Layout name…"
                value={name}
                onChange={(e) => setName(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === 'Enter' && name.trim()) {
                    onSaveAs(name)
                    setOpen(false)
                  }
                }}
              />
              <button
                className="layout-doc-act"
                disabled={!name.trim()}
                title="Save the current workspace as a new layout"
                onClick={() => {
                  onSaveAs(name)
                  setOpen(false)
                }}
              >
                Save as
              </button>
              <button
                className="layout-doc-act"
                disabled={!name.trim()}
                title="Rename the open layout"
                onClick={() => {
                  onRenameDoc(name)
                  setOpen(false)
                }}
              >
                Rename
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
  )
}
