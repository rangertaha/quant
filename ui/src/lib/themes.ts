// Theme registry — the app's palette is a set of CSS custom properties, and a
// theme is just values for them. Adding a theme is adding one entry here
// (mirroring the indicator/plugin registries). The Appearance settings apply a
// preset and let the user override individual swatches on top.

export const THEME_VARS = [
  '--bg',
  '--bg-2',
  '--bg-3',
  '--panel',
  '--border',
  '--border-2',
  '--text',
  '--text-dim',
  '--text-muted',
  '--accent',
  '--up',
  '--down',
  '--danger',
  '--warn',
] as const

export type ThemeVar = (typeof THEME_VARS)[number]
export type Palette = Record<ThemeVar, string>

export interface Theme {
  id: string
  name: string
  dark: boolean
  palette: Palette
}

const TV_DARK: Palette = {
  '--bg': '#131722',
  '--bg-2': '#1e222d',
  '--bg-3': '#2a2e39',
  '--panel': '#1e222d',
  '--border': '#2a2e39',
  '--border-2': '#363a45',
  '--text': '#d1d4dc',
  '--text-dim': '#b2b5be',
  '--text-muted': '#787b86',
  '--accent': '#2962ff',
  '--up': '#26a69a',
  '--down': '#ef5350',
  '--danger': '#e5534b',
  '--warn': '#d9a441',
}

const MIDNIGHT: Palette = {
  '--bg': '#0b0e14',
  '--bg-2': '#12161f',
  '--bg-3': '#1f2430',
  '--panel': '#12161f',
  '--border': '#1f2430',
  '--border-2': '#2a3040',
  '--text': '#cdd6f4',
  '--text-dim': '#a6adc8',
  '--text-muted': '#6c7394',
  '--accent': '#7aa2f7',
  '--up': '#9ece6a',
  '--down': '#f7768e',
  '--danger': '#f7768e',
  '--warn': '#e0af68',
}

const LIGHT: Palette = {
  '--bg': '#ffffff',
  '--bg-2': '#f4f6f8',
  '--bg-3': '#e9edf1',
  '--panel': '#ffffff',
  '--border': '#dfe3e8',
  '--border-2': '#cdd3da',
  '--text': '#131722',
  '--text-dim': '#4a5563',
  '--text-muted': '#8a94a3',
  '--accent': '#2962ff',
  '--up': '#089981',
  '--down': '#f23645',
  '--danger': '#f23645',
  '--warn': '#d99a00',
}

const MATRIX: Palette = {
  '--bg': '#0a0f0a',
  '--bg-2': '#0f160f',
  '--bg-3': '#16211a',
  '--panel': '#0f160f',
  '--border': '#1c2a1e',
  '--border-2': '#2a3d2c',
  '--text': '#c8f7d0',
  '--text-dim': '#7fce8c',
  '--text-muted': '#4c7a55',
  '--accent': '#39d353',
  '--up': '#39d353',
  '--down': '#ff5c57',
  '--danger': '#ff5c57',
  '--warn': '#e3b341',
}

export const THEMES: Theme[] = [
  { id: 'tv-dark', name: 'TradingView Dark', dark: true, palette: TV_DARK },
  { id: 'midnight', name: 'Midnight', dark: true, palette: MIDNIGHT },
  { id: 'matrix', name: 'Matrix', dark: true, palette: MATRIX },
  { id: 'light', name: 'Light', dark: false, palette: LIGHT },
]

export const themeById = (id: string): Theme | undefined => THEMES.find((t) => t.id === id)

/** Write a palette onto :root so every `var(--x)` in the CSS updates live. */
export function applyPalette(palette: Palette): void {
  const root = document.documentElement
  for (const key of THEME_VARS) root.style.setProperty(key, palette[key])
  root.dataset.themeDark = String(isDark(palette))
}

/** Rough luminance test so the chart can pick sensible grid/wick defaults. */
export function isDark(palette: Palette): boolean {
  const hex = palette['--bg'].replace('#', '')
  const r = parseInt(hex.slice(0, 2), 16)
  const g = parseInt(hex.slice(2, 4), 16)
  const b = parseInt(hex.slice(4, 6), 16)
  return 0.299 * r + 0.587 * g + 0.114 * b < 128
}
