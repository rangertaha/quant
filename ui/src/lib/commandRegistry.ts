// Command registry — the source of truth for the Cmd/Ctrl+K command palette.
// Like every other registry in the app, a command is data: the palette renders
// whatever `buildCommands` returns. Commands are assembled from the other
// registries (chart types, indicators, drawing tools) plus the app's actions,
// so the palette automatically gains entries as those registries grow — no
// palette code changes.

import { TIMEFRAMES } from '../types'
import { toolbarChartTypes } from './chartTypeRegistry'
import { INDICATORS } from './indicatorRegistry'
import { DRAW_TOOLS } from './drawToolRegistry'

export interface Command {
  id: string
  title: string
  group: string
  /** Short trailing hint (e.g. a category or shortcut). */
  hint?: string
  run: () => void
}

/** The app actions/state a command needs. Wired from App.tsx. */
export interface CommandContext {
  symbols: string[]
  onSymbol: (s: string) => void
  onTimeframe: (t: string) => void
  onChartType: (id: string) => void
  onAddIndicator: (defId: string) => void
  onTool: (id: string) => void
  openSearch: () => void
  openIndicators: () => void
  openSettings: () => void
  /** Export the active chart (with drawings) as a PNG (F1 snapshot). */
  snapshot: () => void
  /** Toggle app fullscreen (Tauri window / browser document). */
  fullscreen: () => void
}

/** Every command available right now, grouped for display. */
export function buildCommands(ctx: CommandContext): Command[] {
  const cmds: Command[] = [
    { id: 'act-search', title: 'Symbol search', group: 'Actions', hint: '⌘', run: ctx.openSearch },
    { id: 'act-indicators', title: 'Indicators…', group: 'Actions', run: ctx.openIndicators },
    { id: 'act-settings', title: 'Settings', group: 'Actions', run: ctx.openSettings },
    { id: 'act-snapshot', title: 'Snapshot — export chart as PNG', group: 'Actions', run: ctx.snapshot },
    { id: 'act-fullscreen', title: 'Toggle fullscreen', group: 'Actions', run: ctx.fullscreen },
  ]
  for (const s of ctx.symbols) {
    cmds.push({ id: `sym-${s}`, title: `Go to ${s}`, group: 'Symbol', run: () => ctx.onSymbol(s) })
  }
  for (const t of TIMEFRAMES) {
    cmds.push({ id: `tf-${t}`, title: `Interval: ${t}`, group: 'Interval', run: () => ctx.onTimeframe(t) })
  }
  for (const c of toolbarChartTypes()) {
    cmds.push({ id: `ct-${c.id}`, title: `Chart: ${c.title}`, group: 'Chart type', run: () => ctx.onChartType(c.id) })
  }
  for (const d of INDICATORS) {
    cmds.push({
      id: `ind-${d.id}`,
      title: `Add ${d.label}`,
      group: 'Indicator',
      hint: d.category,
      run: () => ctx.onAddIndicator(d.id),
    })
  }
  for (const t of DRAW_TOOLS) {
    if (!t.kind) continue // skip pure cursors
    cmds.push({ id: `draw-${t.id}`, title: `Draw: ${t.title}`, group: 'Tools', run: () => ctx.onTool(t.id) })
  }
  return cmds
}

/** Case-insensitive substring filter over title + group. */
export function filterCommands(cmds: Command[], query: string): Command[] {
  const q = query.trim().toLowerCase()
  if (!q) return cmds
  return cmds.filter((c) => c.title.toLowerCase().includes(q) || c.group.toLowerCase().includes(q))
}
