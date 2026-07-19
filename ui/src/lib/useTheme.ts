import { useCallback, useEffect, useMemo, useState } from 'react'
import { applyPalette, themeById, THEMES, type Palette, type ThemeVar } from './themes'

const KEY = 'quant.theme'

interface Stored {
  themeId: string
  custom: Partial<Palette>
}

function load(): Stored {
  try {
    const raw = localStorage.getItem(KEY)
    if (raw) {
      const parsed = JSON.parse(raw) as Partial<Stored>
      return { themeId: parsed.themeId ?? 'tv-dark', custom: parsed.custom ?? {} }
    }
  } catch {
    /* fall through */
  }
  return { themeId: 'tv-dark', custom: {} }
}

export interface ThemeControls {
  themeId: string
  palette: Palette
  custom: Partial<Palette>
  setTheme: (id: string) => void
  setVar: (key: ThemeVar, value: string) => void
  resetCustom: () => void
}

/**
 * Resolve and apply the active theme. The effective palette is the chosen
 * preset overlaid with any per-swatch customizations; it is written to :root so
 * every `var(--x)` updates live, and returned so the chart (which paints on a
 * canvas, not in CSS) can match.
 */
export function useTheme(): ThemeControls {
  const [stored, setStored] = useState<Stored>(load)

  const base = useMemo(
    () => (themeById(stored.themeId) ?? THEMES[0]).palette,
    [stored.themeId],
  )
  const palette = useMemo<Palette>(() => ({ ...base, ...stored.custom }), [base, stored.custom])

  useEffect(() => {
    applyPalette(palette)
  }, [palette])

  useEffect(() => {
    localStorage.setItem(KEY, JSON.stringify(stored))
  }, [stored])

  const setTheme = useCallback((id: string) => setStored((s) => ({ ...s, themeId: id })), [])
  const setVar = useCallback(
    (key: ThemeVar, value: string) =>
      setStored((s) => ({ ...s, custom: { ...s.custom, [key]: value } })),
    [],
  )
  const resetCustom = useCallback(() => setStored((s) => ({ ...s, custom: {} })), [])

  return {
    themeId: stored.themeId,
    palette,
    custom: stored.custom,
    setTheme,
    setVar,
    resetCustom,
  }
}
