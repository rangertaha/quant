# News Center — the `NEWS` app + headlines panel

> Un-blocks the 06-shell news placeholder: instead of waiting on a keyed news
> API, **the user manages their own sources** — RSS/Atom feeds and news sites,
> with word filters. Keyless, real data, fully under user control. TV's own
> news widget takes an `rss_news_feed` config; we go further and make source
> management a first-class app.

![News center wireframe](news-center.svg)

## Two surfaces, one store

| Surface | What it shows |
|---|---|
| **News panel** (RightRail slot, replaces the dimmed placeholder) | headline stream: source badge, age, symbol chips, highlight/mute filter effects applied; follows the link group's symbol (or shows all); click → `link` in browser, or `fullDescription` inline (TV's XOR rule) |
| **News Center app** (`NEWS`) | management: Sources, Feeds, Filters tabs + a live preview pane |

## The model (zod-schemad entities, managed via `<SchemaForm>` + `<DataTable>`)

| Entity | Contract |
|---|---|
| `NewsSource` (site) | `{id, name, homepage, enabled, kind: 'rss' \| 'atom' \| 'scrape'}` — a publisher; groups its feeds; **enable/disable cascades** to its feeds. `scrape` kind is declared-but-deferred: HTML scraping needs per-site adapters, which arrive as ingress **plugins** (the existing `PluginKind` seam), not core code |
| `NewsFeed` (URL) | `{id, sourceId, url, enabled, symbols?: string[], pollSecs?}` — one RSS/Atom endpoint; full **add / remove / update / enable / disable**; optional default symbol tags for everything it emits |
| `WordFilter` | `{id, pattern, match: 'word' \| 'phrase' \| 'regex', fields: ('title' \| 'body')[], action: 'mute' \| 'highlight' \| 'tag-symbol' \| 'alert', arg?, enabled}` — full CRUD + enable/disable; `mute` hides, `highlight` colors, `tag-symbol` maps headlines → symbol chips (e.g. "bitcoin" → BTC-USD), `alert` fires through the notifier path (B2 squawk ties in) |
| `NewsItem` | TV's shape from 06 (`title`, `source`, `published`, `link` XOR `fullDescription`, + our `symbols[]`, `feedId`) — the panel renders exactly what 06 already specced |

## Backend (rows for [backend-contract](../00-architecture/backend-contract.md))

1. **Feed/source/filter CRUD** — `/news/sources`, `/news/feeds`,
   `/news/filters` (the `alerts.rs` JSON-store pattern; entity-store later,
   [[data-platform]] already earmarks a news store).
2. **Fetcher task** — polls enabled feeds (per-feed interval, default ~120s;
   honors `ETag`/`Last-Modified`; jittered), parses RSS/Atom (`feed_rs`),
   dedupes by guid/link hash, applies server-side filter actions, stores items
   (ring buffer per feed, queryable via B7 for history).
3. **Delivery** — `GET /news?symbol=&limit=` snapshot + `news` SSE topic;
   TV's refresh model (re-pull on symbol change, event-driven refresh, no
   client timer polling).

## Composition (nothing new below L4)

`useNews(symbol?)` hook (snapshot + SSE, standard shape) · `<DataTable>`
streaming list for headlines · `<SchemaForm>` for source/feed/filter editors ·
`<PanelFrame>` · filters evaluated server-side so every consumer (panel, app
preview, alerts) sees the same stream. The app registers contribution points:
`news.mute-word` context-menu entry on any headline, palette commands
("Add feed…"), and the `NEWS` shortcode.

## Plan

1. Backend CRUD + fetcher + `/news` + SSE topic; seed with nothing —
   the panel shows a real "no sources configured → open News Center" state.
2. News Center app: Feeds/Sources tabs (`<DataTable>` + `<SchemaForm>`
   add/edit dialogs, enable toggles), live preview.
3. News panel: headline stream, symbol chips, link-group follow, mute/highlight
   rendering.
4. Filters tab: word-filter CRUD, `tag-symbol` mapping, `alert` action wired
   to notifiers (B2).
5. Later: `scrape` sources as ingress plugins; news history → data-platform
   store (RAG/entity linking per that backlog).

**Done when:** a user adds an RSS URL and sees live headlines within one poll
interval; disabling a source silences all its feeds; a `mute` filter hides
matching items everywhere; a `tag-symbol` filter makes headlines appear on
that symbol's chart-side panel; all management is possible with zero config
files.
