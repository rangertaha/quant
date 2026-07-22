// Encodes/decodes an OrderPanel command target for use as a DOM <option>
// value. DOM option values must be strings, so "all bots" needs a sentinel —
// but a bare '__all__' would collide with a real bot literally named that
// (broadening a kill/flatten from one bot to the whole fleet). Every real-bot
// option value carries a prefix the sentinel can never match. Kept in its own
// module (not alongside the OrderPanel component) so this pure logic is
// unit-testable without rendering, and so it doesn't trip the
// only-export-components fast-refresh lint rule.
export const ALL_BOTS_SENTINEL = '__all__'
const BOT_PREFIX = 'bot:'

/** null ("all bots") or a bot name → the <option value> string. */
export function encodeTarget(t: string | null): string {
  return t === null ? ALL_BOTS_SENTINEL : `${BOT_PREFIX}${t}`
}

/** The reverse of encodeTarget — a real bot named literally "__all__" decodes
 * to that name, not to "all bots", because its option value is "bot:__all__". */
export function decodeTarget(v: string): string | null {
  return v === ALL_BOTS_SENTINEL ? null : v.slice(BOT_PREFIX.length)
}
