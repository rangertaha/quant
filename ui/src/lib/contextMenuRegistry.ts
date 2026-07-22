// Chart right-click menu — registry-driven like the rest of the app. The items
// are data built from a small action context the Chart supplies; adding an item
// is one entry here (plus its action wired in Chart.tsx). Mirrors TradingView's
// chart context menu (reset, copy price, add line, save image…).

export interface CtxMenuItem {
  id: string
  label: string
  /** Right-aligned hint (shortcut or value). */
  hint?: string
  run: () => void
  /** Draw a divider above this item. */
  separatorBefore?: boolean
  /** Render in the danger color (destructive). */
  danger?: boolean
}

/** Actions + state the Chart hands the menu. `price` is the value under the cursor. */
export interface CtxMenuContext {
  price: number | null
  resetView: () => void
  copyPrice: () => void
  addHLine: () => void
  clearDrawings: () => void
  hasDrawings: boolean
  saveImage: () => void
  openSettings: () => void
  addAlert: () => void
  /** True for a chart type whose x-axis isn't real bar time (Renko/Line
   * Break) — Chart.tsx suppresses ALL drawing rendering there (with a
   * visible hint chip explaining why), so offering to add one here would be
   * a silently-inert action rather than a real one. */
  syntheticTime: boolean
}

const fmt = (p: number) => p.toLocaleString(undefined, { maximumFractionDigits: 2 })

export function buildContextMenu(ctx: CtxMenuContext): CtxMenuItem[] {
  const items: CtxMenuItem[] = []
  if (ctx.price != null) {
    items.push({ id: 'add-alert', label: `Create alert at ${fmt(ctx.price)}`, run: ctx.addAlert })
    items.push({ id: 'copy-price', label: `Copy price ${fmt(ctx.price)}`, run: ctx.copyPrice })
    if (!ctx.syntheticTime) {
      items.push({ id: 'add-hline', label: 'Add horizontal line here', run: ctx.addHLine })
    }
  }
  items.push({ id: 'reset', label: 'Reset chart view', hint: 'fit', separatorBefore: items.length > 0, run: ctx.resetView })
  items.push({ id: 'save', label: 'Save chart image…', run: ctx.saveImage })
  items.push({ id: 'settings', label: 'Chart settings…', run: ctx.openSettings })
  if (ctx.hasDrawings) {
    items.push({ id: 'clear', label: 'Remove all drawings', separatorBefore: true, danger: true, run: ctx.clearDrawings })
  }
  return items
}
