# Widget bar — watchlist, details, news

> Mirrors TV docs: **UI Elements → Widget Bar** (watchlist, details, news).

![Widget bar wireframe](watchlist-details-news.svg)

## TV feature surface

| Panel | What it does |
|---|---|
| Watchlist | Multiple named lists; columns (last / chg / chg% / vol) with sorting; flagged symbols in color groups; add/remove; click loads chart |
| Details | Last, change, bid/ask, open/high/low, 52-week range, sector/industry, fundamentals where available |
| News | Per-symbol headline stream from a news provider |

## Our state

| Panel | Status | Where |
|---|---|---|
| Watchlist | 🟡 client-derived quotes (`GET /quote` 404 until B1 populates the cache); flag color groups scaffolded in `lib/watchGroups.ts`; no columns/sorting; localStorage only | `ui/src/components/Watchlist.tsx` |
| Details | 🟡 client-side aggregates computed from `/bars`; no 52-week / sector / fundamentals | `tv/DetailsPanel.tsx` |
| News | ⛔️ext honest dimmed placeholder — no fake headlines | `tv/RightRail.tsx` |

## Plan

### Watchlist

1. **Live quotes (B1)** — rows subscribe to the B1 quote pipeline:
   `GET /quote/{symbol}` for the snapshot, then quote events over the `/events`
   SSE stream (`lib/useQuotes.ts` seam). Bar-derived numbers remain the
   offline fallback, visibly marked stale.
2. **Columns + sorting** — column set (last, chg, chg%, volume) with
   click-to-sort; per-list column config persisted with the list.
3. **Color groups** — finish the flag model in `lib/watchGroups.ts`: per-row
   flag menu (TV's color set), group section headers, filter by group.
4. **Server persistence** — watchlists (lists, flags, columns) move into the
   layout / user-settings document and round-trip through
   [07-storage](../07-storage/README.md) (B3); localStorage becomes the cache.

### Details

1. **Backend symbol-metadata route** — `GET /symbol/{sym}/meta` returning what
   the venue actually provides: description, exchange/venue, session, 52-week
   high/low, sector/industry and fundamentals where they exist (equities);
   omitted fields are omitted, never invented.
2. **Panel rendering** — keep the client-side last/chg/O-H-L aggregates, add a
   metadata section that renders only the fields the route returns; wired to
   live quotes once B1 lands.

### News

⛔️ext — deliberately deferred. Blocked on an external keyed news source; a
natural consumer of the future data-platform / SurrealDB work (entities +
news + RAG). Until a real source exists the panel stays a dimmed placeholder
that says so — per the real-data-only rule we never render sample headlines.

**Done when:** the watchlist ticks live off B1 without polling `/bars`,
columns sort and persist, flag groups round-trip through 07-storage, the
details panel shows `GET /symbol/{sym}/meta` fields for symbols that have
them, and the news panel remains visibly "not connected" until a real source
is wired.
