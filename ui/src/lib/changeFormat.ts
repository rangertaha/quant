// Formatting for the "(±x.xx%)" percent-change suffix shown after an absolute
// price change in the chart legend, details panel, and data window.
//
// Kept as one pure helper so the three call sites can't drift, and so the
// zero-base case is handled in exactly one place: percent change measured
// against a prior close of exactly 0 is mathematically undefined (0 → anything
// is an infinite change), and prediction-market bars (Kalshi/Polymarket) can
// legitimately close at 0. The callers guard the division with a truthy check
// (`prev?.close ? …`), so a 0 base yields `undefined` rather than `Infinity` —
// but the render still emitted a malformed "(+%)" around a blank number. Return
// an empty suffix instead, so the caller shows just the absolute change.

/**
 * The parenthetical percent suffix, e.g. `" (+1.23%)"` or `" (-0.50%)"`.
 * Includes a leading space so it appends directly after the absolute change.
 * Returns `""` when `pct` is undefined or non-finite (undefined percent change).
 */
export function changePctSuffix(pct: number | undefined): string {
  if (pct == null || !Number.isFinite(pct)) return ''
  const sign = pct >= 0 ? '+' : ''
  return ` (${sign}${pct.toFixed(2)}%)`
}
