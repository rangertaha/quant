# Widget bar — watchlist, details, news, data window

> Mirrors TV docs: **Trading Platform → Widget Bar** (watchlist, details,
> news, data window) and `TradingTerminalWidgetOptions.widgetbar`.

![Widget bar wireframe](watchlist-details-news.svg)

## TV feature surface

TV enables panels via the widget option `WidgetBarParams`:
`widgetbar: { watchlist, details, news, datawindow: boolean (all default
false), watchlist_settings?: WatchlistSettings }` where `WatchlistSettings`
is exactly `{ default_symbols: string[], readonly?: boolean }` (defaults
`[]` / `false`) — any `default_symbols` entry prefixed `###` is a section
divider, e.g. `['###TOP', 'AAPL', 'IBM', '###SECOND', 'MSFT']`.

| Panel | What it does |
|---|---|
| Watchlist | Multiple named lists (create / rename / delete); **sections** — any row prefixed `###` is a named, movable divider; columns **last / chg / chg%** with click-to-sort (also by name / volume); row context menu (flag color, remove, section ops); click loads the chart; `default_symbols` seed; `readonly` locks editing |
| Details | Last / change, **bid/ask**, trading hours (session), day O/H/L range, 52-week range where available |
| News | Per-symbol headline stream — RSS or callback provider (contract below) |
| Data window | OHLCV + per-study values at the crosshair |

**Quote contract** — watchlist, details, and news all sit on the quote API:
`getQuotes` / `subscribeQuotes` / `unsubscribeQuotes`
(`IDatafeedQuotesApi`, → [02-datafeed](../02-datafeed/README.md)).

**Watchlist API** — `widget.watchList(): Promise<IWatchListApi>` (Trading
Platform only). Full surface, mapped to the store API `lib/watchGroups.ts`
grows into (so panels, bots, and the command palette drive watchlists without
touching components):

| TV method | Signature | Ours (planned `lib/watchGroups.ts` store) |
|---|---|---|
| `getList` | `(id?) → string[]` | `getList(id?)` — omit id → active list |
| `setList` | `(symbols: string[]) → void` | `setList(symbols)` — replace active list contents |
| `updateList` | `(listId, symbols[]) → void` | `updateList(id, symbols)` |
| `renameList` | `(listId, newName) → void` | `renameList(id, name)` |
| `createList` | `(listName?, symbols?, listId?) → WatchListSymbolList` | `createList(name?, symbols?)` |
| `deleteList` | `(listId) → void` | `deleteList(id)` |
| `saveList` | `(list: WatchListSymbolList) → boolean` | `saveList(list)` — upsert by id |
| `getAllLists` | `() → WatchListSymbolListMap` (id → list) | `getAllLists()` |
| `getActiveListId` | `() → string` | `getActiveListId()` |
| `setActiveList` | `(listId) → void` | `setActiveList(id)` |
| `defaultList` | `() → string[]` | the `default_symbols` seed |
| `onListChanged` · `onListAdded` · `onListRemoved` · `onListRenamed` · `onActiveListChanged` | `() → ISubscription<…>` (subscribe/unsubscribe pairs) | store subscriptions (also what `BroadcastChannel` sync rides on) |

List payload — `WatchListSymbolListData { title: string, symbols: string[] }`;
`WatchListSymbolList` extends it with the assigned `id`. Sections travel
*inside* `symbols` as `###Name` rows — one flat array persists everything.
tradingview.com additionally has list **import/export** (plain-text/CSV) and
cross-tab active-list sync; the embeddable library leaves both to the
embedder (we build them, plan below).

**News provider contract** — either `rss_news_feed` (map of symbol-type →
`{ url, name }`, `default` key required, per-type keys win over `default`;
`{SYMBOL}` / `{TYPE}` / `{EXCHANGE}` placeholders substituted per request)
**or** `news_provider: GetNewsFunction(symbol, callback)` where the callback
takes `GetNewsResponse { title?: string, newsItems: NewsItem[] }` (`title`
renames the panel section, e.g. "Latest News Stories"). RSS is ignored when
both are set.

| `NewsItem` field | Type | Notes |
|---|---|---|
| `title` | string | required headline |
| `source` | string | shown beneath the headline |
| `published` | number (ms epoch) | sort key |
| `shortDescription` | string? | preview text in the list |
| `link` | string? | when set, clicking opens it externally |
| `fullDescription` | string? | rendered inline **only when `link` is absent** |

Refresh cadence: the widget re-requests when the chart symbol changes; there
is **no automatic polling**. `widget.news(): Promise<INewsApi>` exposes one
method, `refresh()`, for event-driven re-pulls ("request news from scratch
when an event occurs") — cadence is the embedder's job.

## Our state

| Panel | Status | Where |
|---|---|---|
| Watchlist | 🟡 client-derived quotes (`GET /quote` 404 until B1 populates the cache); flag color groups scaffolded in `lib/watchGroups.ts`; single list, no sections, no columns/sorting, no import/export; localStorage only | `ui/src/components/Watchlist.tsx` |
| Details | 🟡 client-side aggregates computed from `/bars`; no bid/ask, 52-week, sector, fundamentals | `tv/DetailsPanel.tsx` |
| News | ⛔️ext honest dimmed placeholder — no fake headlines | `tv/RightRail.tsx` |
| Data window | ✅ crosshair OHLCV + study values | `tv/DataWindowPanel.tsx` |
| Panel on/off (≈ `widgetbar` option) | ✅ `panelRegistry` toggles in `RightRail` | `lib/panelRegistry.tsx` |

## Plan

### Watchlist

1. **Live quotes (B1)** — rows subscribe to the B1 quote pipeline:
   `GET /quote/{symbol}` for the snapshot, then quote events over the `/events`
   SSE stream (`lib/useQuotes.ts` seam) — our `IDatafeedQuotesApi` equivalent.
   Bar-derived numbers remain the offline fallback, visibly marked stale.
2. **Columns + sorting** — column set (last, chg, chg%, volume) with
   click-to-sort; per-list column config persisted with the list.
3. **Sections + multiple lists** — adopt TV's model: named section dividers
   inside a list (`###`-equivalent stored as typed rows) and multiple named
   lists with create/rename/delete/switch; the list store API is the
   `IWatchListApi` parity table above, method for method, with
   `WatchListSymbolListData`-shaped payloads (`###` rows for sections) and
   store subscriptions standing in for the five `ISubscription` events.
4. **Color groups** — finish the flag model in `lib/watchGroups.ts`: per-row
   flag menu (TV's color set), filter by flag, flags orthogonal to sections.
5. **Import / export** — export the active list as plain text/CSV (one symbol
   per line, `###Section` headers preserved); import merges the same format.
   Cross-tab/window sync via a `BroadcastChannel` on the list store (Tauri
   multi-window later).
6. **Server persistence** — watchlists (lists, sections, flags, columns) move
   into the layout / user-settings document and round-trip through
   [07-storage](../07-storage/README.md) (B3); localStorage becomes the cache.

### Details

1. **Backend symbol-metadata route** — `GET /symbol/{sym}/meta` returning what
   the venue actually provides: description, exchange/venue, session, 52-week
   high/low, sector/industry and fundamentals where they exist (equities);
   omitted fields are omitted, never invented.
2. **Panel rendering** — keep the client-side last/chg/O-H-L aggregates; add
   bid/ask once B1 quotes carry them; add a metadata section that renders only
   the fields the route returns.

### News

🟡 **un-blocked** — the "needs a keyed source" assumption dissolved:
**user-managed RSS/Atom feeds** need no API key, and source/feed/word-filter
management is now a full app — see
[10-apps/news-center.md](../10-apps/news-center.md) (the framework:
`NewsSource`/`NewsFeed`/`WordFilter` entities, server fetcher, `/news` +
SSE). This panel is the compact headline view of that store: it renders TV's
exact response shape — `GetNewsResponse { title?, newsItems: NewsItem[] }`
with the field table above (honoring the `link` XOR `fullDescription`
rendering rule) — follows the link group's symbol, and keeps TV's refresh
model (re-pull on symbol change plus event-driven `refresh()`, no timer
polling). Until the user adds a first source, the panel shows a real
"no sources configured — open News Center" state, never sample headlines.
Richer processing (entity linking, RAG) still rides the data-platform work.

**Done when:** the watchlist ticks live off B1 without polling `/bars`;
columns sort and persist; sections, multiple named lists, flags, and
import/export round-trip through 07-storage and sync across windows; the
store exposes every row of the `IWatchListApi` parity table (a palette
command or bot can create/rename/switch lists with no component code); the
details panel shows `GET /symbol/{sym}/meta` fields (plus bid/ask from B1) for
symbols that have them; and the news panel remains visibly "not connected"
until a real `NewsItem` source is wired.
