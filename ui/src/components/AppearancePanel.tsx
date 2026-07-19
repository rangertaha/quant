import type { ThemeControls } from '../lib/useTheme'
import { THEMES, THEME_VARS, type ThemeVar } from '../lib/themes'

interface Props {
  theme: ThemeControls
}

// The swatches worth exposing for quick customization. The rest still theme via
// the preset; power users can extend this list — it is just a subset of
// THEME_VARS with friendly labels.
const EDITABLE: { key: ThemeVar; label: string }[] = [
  { key: '--bg', label: 'Background' },
  { key: '--bg-2', label: 'Panel' },
  { key: '--border', label: 'Border' },
  { key: '--text', label: 'Text' },
  { key: '--accent', label: 'Accent' },
  { key: '--up', label: 'Up / bull' },
  { key: '--down', label: 'Down / bear' },
]

export function AppearancePanel({ theme }: Props) {
  return (
    <div className="appearance">
      <div className="menu-section">Theme</div>
      <div className="theme-grid">
        {THEMES.map((t) => (
          <button
            key={t.id}
            className={`theme-card ${theme.themeId === t.id ? 'active' : ''}`}
            onClick={() => theme.setTheme(t.id)}
          >
            <div className="theme-swatches">
              {(['--bg', '--accent', '--up', '--down'] as ThemeVar[]).map((k) => (
                <span key={k} style={{ background: t.palette[k] }} />
              ))}
            </div>
            <span className="theme-name">{t.name}</span>
          </button>
        ))}
      </div>

      <div className="menu-section">
        Customize
        {Object.keys(theme.custom).length > 0 && (
          <button className="btn small" style={{ marginLeft: 8 }} onClick={theme.resetCustom}>
            Reset
          </button>
        )}
      </div>
      <div className="swatch-list">
        {EDITABLE.map(({ key, label }) => (
          <label key={key} className="swatch-row">
            <input
              type="color"
              value={normalizeHex(theme.palette[key])}
              onChange={(e) => theme.setVar(key, e.target.value)}
            />
            <span className="swatch-label">{label}</span>
            <span className="swatch-hex mono">{theme.palette[key]}</span>
            {theme.custom[key] && <span className="tag">custom</span>}
          </label>
        ))}
      </div>

      <p className="muted">
        Themes live in <code>ui/src/lib/themes.ts</code> — adding one is a single entry (
        {THEME_VARS.length} variables). Customizations overlay the preset and persist locally.
      </p>
    </div>
  )
}

// <input type="color"> requires a 6-digit hex; coerce anything else to a safe value.
function normalizeHex(v: string): string {
  return /^#[0-9a-fA-F]{6}$/.test(v) ? v : '#000000'
}
