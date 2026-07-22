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
  /** Export the open document to a standalone .json file. */
  onExport: () => void
  /** Import a document from a .json file and switch into it. */
  onImport: () => void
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
  const {
    layout,
    onLayout,
    docId,
    docName,
    onOpenDoc,
    onSaveAs,
    onRenameDoc,
    onDeleteDoc,
    onExport,
    onImport,
  } = props
  const [open, setOpen] = useState(false)
  // Saved docs are read fresh each time the menu opens — the store is the truth.
  const [docs, setDocs] = useState<LayoutDoc[]>([])
  const [name, setName] = useState('')
  // Non-null while the active doc's row is an inline rename editor.
  const [renaming, setRenaming] = useState<string | null>(null)
  const nameTaken = docs.some(
    (d) => d.name === name.trim() || (d.id === docId && docName === name.trim()),
  )
  const toggle = () => {
    if (!open) {
      setDocs(listLayoutDocs())
      setName('')
      setRenaming(null)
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
            {docs.map((d) => {
              const isActive = d.id === docId
              if (isActive && renaming !== null) {
                // Inline rename of the open doc — prefilled with its current
                // name, committed on Enter, abandoned on Escape/blur. A
                // separate flow from Save-as so text typed for one action can
                // never be applied by the other.
                return (
                  <div key={d.id} className="layout-doc active">
                    <input
                      className="layout-doc-input"
                      value={renaming}
                      autoFocus
                      onChange={(e) => setRenaming(e.target.value)}
                      onBlur={() => setRenaming(null)}
                      onKeyDown={(e) => {
                        if (e.key === 'Escape') setRenaming(null)
                        if (e.key === 'Enter' && renaming.trim()) {
                          onRenameDoc(renaming)
                          setRenaming(null)
                          setOpen(false)
                        }
                      }}
                    />
                  </div>
                )
              }
              return (
                <div key={d.id} className={`layout-doc ${isActive ? 'active' : ''}`}>
                  <button
                    className="layout-doc-name"
                    title={new Date(d.updatedAt).toLocaleString()}
                    onClick={() => {
                      onOpenDoc(d.id)
                      setOpen(false)
                    }}
                  >
                    {isActive ? `● ${docName}` : d.name}
                  </button>
                  {isActive ? (
                    <button
                      className="layout-doc-del"
                      title="Rename this layout"
                      onClick={() => setRenaming(docName)}
                    >
                      ✎
                    </button>
                  ) : (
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
              )
            })}
            <div className="layout-doc-new">
              <input
                className="layout-doc-input"
                placeholder="New layout name…"
                value={name}
                onChange={(e) => setName(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === 'Enter' && name.trim() && !nameTaken) {
                    onSaveAs(name)
                    setOpen(false)
                  }
                }}
              />
              <button
                className="layout-doc-act"
                disabled={!name.trim() || nameTaken}
                title={
                  nameTaken
                    ? `A layout named "${name.trim()}" already exists`
                    : 'Save the current workspace as a new layout'
                }
                onClick={() => {
                  onSaveAs(name)
                  setOpen(false)
                }}
              >
                Save as
              </button>
            </div>
            <div className="layout-doc-io">
              <button
                className="layout-doc-act"
                title="Export the open layout to a .json file"
                onClick={() => {
                  onExport()
                  setOpen(false)
                }}
              >
                Export…
              </button>
              <button
                className="layout-doc-act"
                title="Import a layout from a .json file"
                onClick={() => {
                  onImport()
                  setOpen(false)
                }}
              >
                Import…
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
  )
}
