# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project aims to
follow [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Changed

- **Run artifacts are now append-only** (was an O(bars²) rewrite). `serve`'s
  `LiveRecorder` rewrote the *entire*, growing run artifact (equity curve + all
  fills + decisions) on every bar — O(bars) per bar, **O(bars²) per session**. The
  growing arrays now live in per-type NDJSON **sidecar** files (`equity.ndjson`,
  `fills.ndjson`, …), so the recorder **appends only the new rows each bar** —
  O(new). `run.json` holds just the small header (summary + metrics); only that
  header is rewritten (and its metrics recompute is throttled to once per second).
  `GET /runs/{id}` reconstructs the full artifact from the header + sidecars, and
  is **backward-compatible** — an old `run.json` with the full arrays and no
  sidecars reads unchanged. A torn final sidecar line (a crash mid-append) is
  skipped. (`paper`/backtest still write the artifact once, at the end.)
- **`quant paper` no longer re-aggregates the whole session every tick** (was
  O(n²)). It pushed each tick to one buffer and re-ran `aggregate` over the entire
  accumulated history on every tick. It now aggregates over a SEPARATE buffer
  pruned past the last closed bar (O(recent ticks) — the same pruning the live
  runner uses), while the full tick history is kept in a second buffer for the
  end-of-session venue reconciliation and `--record`. Proven to emit the identical
  bar sequence.
- **The sweep grid search now runs in parallel** (`rayon`). Each `(fast, slow)`
  combo is an independent backtest over the same shared, read-only bars, so the
  grid is embarrassingly parallel — it now uses every core (near-linear speedup)
  via `par_iter` inside a `spawn_blocking`, so the CPU-bound sweep does not block
  the async runtime serving other requests. Deterministic: `collect` preserves
  combo order and each backtest is pure, so the Sharpe ranking is byte-identical
  across runs.
- **Paper trading now fills at the just-closed bar's close**, matching the
  live/server recorder, instead of deferring to the next bar's open. The backtest
  deliberately keeps next-open fills (no look-ahead in historical replay); the
  cross-mode difference is a documented, priced property (`quant compare` reports
  it as slippage). See `docs/concepts/architecture/parity.md` § "Fill timing by
  mode".
- **Relicensed from `MIT OR Apache-2.0` to `GPL-3.0-or-later`.** Added the
  `LICENSE` file and aligned `Cargo.toml`, `README`, and `CONTRIBUTING`.
- The catch-all error code `INTERNAL` is now the format-consistent `INTERNAL.IO`
  and `INTERNAL.UNEXPECTED`, and is documented in the status catalogue.

### Added

- **Bot-to-bot signals now work under `quant serve`.** The server registers each
  bot's `publish` declarations, rejects a publish/subscribe cycle at boot, and
  rejects two bots publishing the same signal name — previously the whole feature
  was silently inert (publications dropped, subscriptions read `()`).
- **Backfill resilience**: a missing range is fetched and persisted in chunks
  with retry + capped backoff on rate limits, so an interrupted or throttled
  backfill resumes instead of restarting from scratch.
- Input validation on `POST /alerts` (positive/finite price, non-blank symbol →
  `400 VALIDATION.BAD_ALERT`).
- **Prometheus metrics** — `serve` installs a recorder when
  `[observability].metrics` is enabled and exposes the money-path counters
  (orders proposed/approved/rejected-by-code, fills) at an authenticated
  `GET /metrics`; 404 when disabled.
- **Alert notifier wired into `serve`** — `[notifier].enabled` routes gate
  rejections (and the off-gate `RISK.UNVALUABLE_MARK` halt) to a log notifier and
  an optional webhook (`QUANT_NOTIFIER_WEBHOOK`, read by name), filtered by
  severity (default `critical`) and edge-triggered so a stuck halt does not storm.
- **Live L1 quotes** — `serve` runs a resilient Coinbase quote feed, so
  `GET /quote/{symbol}` serves live bid/ask/mid/spread (404 until the first
  quote) instead of always 404-ing.
- **Durable event store wired into `serve`** (behind `[state].enabled`, default
  off) — when enabled, `serve` opens the append-only event log, replays and
  integrity-verifies it on boot (a corrupt or forked log fails the session
  loudly rather than trading on unknown state), records a boot reconciliation so
  the log stays coherent across restarts (a restarted paper session is flat, so
  each recovered position is reset to flat via a `PositionAdjusted`), and appends
  every fill (`OrderSubmitted` + `OrderFilled`) and gate rejection forward. The
  append-before-dispatch crash-safety ordering and seeding recovered state back
  into the running engine land with the real broker (they only matter for a
  network order and a venue-held position). `RunStore` still holds the dashboard
  artifact.
- **Coinbase live order placement — built, gated, opt-in.** `CoinbaseBroker::place_order`
  signs and POSTs a market order and parses the executed size/value/fees into a
  `Fill` (a zero-filled response is an error, never a phantom fill; a 429 is
  retryable). It is deliberately **not** invoked by the engine's `submit` dispatch
  path, so arming the four gates alone still cannot trade — wiring `submit` to it
  is a separate explicit step. The default gates remain fully disarmed and `serve`
  still runs `PaperBroker`. Polymarket order placement stays unbuilt: it needs
  EIP-712 (secp256k1) signing with no crypto deps in the workspace and no way to
  validate a signature against the venue — a scoped follow-up rather than blind
  money-path crypto.
- **Server-side price-alert firing** — `serve` now evaluates stored alerts
  against the live quote feed and fires on a *crossing* (a transition through
  the level, not a level-satisfied state; the first quote only sets a baseline,
  so an alert never fires on the stale price it was created at). A fired alert is
  disarmed once and stamped with `triggered_at` (visible via `GET /alerts`), and
  an `events` refresh is pushed. Previously alerts fired only client-side, so a
  headless `serve` never triggered them.
- **Desktop app (`ui/` + `src-tauri/`)**: named/multi layout documents with
  native export/import to `.json`, an Object Tree panel (indicators + drawings:
  select/toggle-visibility/delete), Renko and Line Break chart types, 16 new
  indicators (DEMA/TEMA/CMO/Bollinger %B+Bandwidth/StochRSI/Fisher/Coppock/
  Ichimoku/Pivot Points/ZigZag/Aroon/Vortex/TRIX/DPO/Envelopes), an
  `AuthProvider` (login/logout/reset), an `appEvents` pub-sub bus (typed,
  cross-window via `BroadcastChannel`), and native Tauri desktop-shell
  integration: system tray, a native File/View/Help menu, single-instance
  lock, OS notifications for price alerts, native file dialogs, and an
  auto-updater scaffold (deliberately left unconfigured — see
  `docs/desktop-updater-setup.md`).

### Removed

- **The SciChart-based 3D chart view.** Explored as an alternate visualization
  mode, then removed at the user's request — the desktop app is 2D
  (`lightweight-charts`) only. Dropped the `scichart` dependency and its WASM
  static-copy build step along with it.

### Fixed

- **Notifier alert dedup is now time-based, not order-flow-based**: the prior
  edge-trigger (cleared when the previous realize's reject set differed) was
  defeated by any allowed-only realize — including deliberately-allowed
  exposure-reducing orders during a persistent halt — silently resuming the
  per-bar webhook storm. `Supervisor` now throttles each alert code to at most
  once per 5-minute cooldown, immune to what a given realize's order flow does.
- **Desktop app (`ui/`)**: right-click "Create alert"/"Copy price" produced a
  meaningless price when clicked inside a lower indicator pane (RSI/MACD/etc.)
  — bounded against the main pane's own height instead of the whole
  container. Hollow candles colored by same-bar close-vs-open instead of
  TradingView's close-vs-prior-close (wrong on gaps/dojis). The chart legend
  showed stale OHLC under the new symbol's name after switching symbols
  without moving the mouse. Switching tabs discarded any in-progress panel
  state (an unsaved Rhai script edit, a draft alert) — tabs now stay mounted,
  hidden rather than unmounted. Alert sync had two races: deleting an alert
  while the initial hydration fetch was in flight could resurrect it, and
  removing one before its create round-tripped could leave an orphaned
  "ghost" alert on the server. `AlertsPanel` had no double-submit guard,
  accepted non-positive prices, and gave no indication when signed-out alerts
  had silently stopped syncing. Found live rather than by code review: the
  right-dock's tab strip (7 labels) overflowed its own width with no
  `overflow-x` boundary anywhere in the ancestor chain, so that overflow
  silently leaked all the way to the document root — any horizontal scroll
  of the page (e.g. Tab-key focus navigation through the tab buttons) shifted
  the entire fixed-width app layout and pushed the left toolbar/drawing rail
  off-screen. All 41 client-side chart indicators now have golden-vector
  regression tests (previously untested, verified correct by hand-trace).
- **Gate equity is valued in the base currency** (`Portfolio::equity_in`) instead
  of an implicit 1:1 sum: a held position whose quote currency has no FX rate
  halts (`RISK.UNVALUABLE_MARK`) rather than silently misreporting the daily-loss
  anchor and concentration denominator. The FX table seeds the USD-pegged
  stablecoins (USDT/USDC → USD), so every USD-denominated Coinbase product still
  values with no rate feed; only a genuinely foreign quote (EUR, ETH-BTC) halts.
- **Storage `[storage]` is honored on every catalogue path** — the CLI commands
  and `serve`'s background jobs now read/write the configured backend (not just
  serve's HTTP reads), fixing a cloud split-brain; and the cloud `Query::open`
  path no longer doubles the object-store prefix.
- **Risk gate** now enforces the `Reduce` verdict invariant: a malformed reduction
  (≤ 0, or larger than the order) from a plugin check fails closed as
  `RISK.INVALID_REDUCE` instead of executing an unexamined order.
- **`--cash` / `--equity` / job `cash`** are validated (positive, finite,
  in-range, non-rounds-to-zero) instead of silently defaulting; a bad `--equity`
  previously ran a live session with the daily-loss and concentration checks
  disabled (they short-circuit at `equity <= 0`).
- **Alerts store**: concurrent create/delete no longer lose updates or write torn
  JSON — mutations are serialized and writes are atomic (temp + fsync + rename).
- **Signals store** (`batch_to_values`) no longer panics on a truncated, foreign,
  or version-mismatched parquet; it returns `DATA.SCHEMA_MISMATCH`.
- **Kraken L2 book** truncates each side to the subscribed depth, so levels pushed
  out of the window cannot linger as a stale false top-of-book.
- **Crossed-book detection across every L2 feed** (`BookSnapshot::is_crossed`),
  with recovery matched to the venue's book model. On a delta-folded crypto book
  (Kraken, Polymarket) a best bid at or above the best ask is a desync, so the
  feed surfaces a `VENUE.UNAVAILABLE` and the driver reconnects for a fresh
  snapshot rather than emitting or compounding a corrupt book. Binance pushes a
  full snapshot each tick, so a crossed frame is skipped and the next replaces
  it. Kalshi is deliberately exempt from resync: its YES/NO derived book crosses
  when the best YES and NO bids sum past 100¢ — a real transient arb, not
  corruption — so it is logged and still emitted.
- **Massive feed** surfaces a rejected/expired API key as a named
  `VENUE.AUTH_FAILED` instead of an eternal silent reconnect.
- **Webhook signals**: undrained channels are closed at startup when no bot is
  present, so `POST /signals/:name` fails fast rather than accepting a channel's
  worth of values into a void.
- **UI indicators** `atr`, `adx`, and `ultimate` guard against a negative period
  that previously threw during render and blanked the terminal.
- **`quant paper --record`** no longer discards the completed session's run
  artifact when the tick-recording write fails (e.g. a missing parent directory);
  the recording is a secondary artifact and now warns instead of aborting.
- Signed-money formatting no longer shows a misleading `-$0.00` for an amount
  that rounds to zero.

### Security

- **Public read routes** `GET /bars` and `GET /indicators/{kind}` cap the returned
  series at 50,000 points (default and maximum), closing a memory-exhaustion DoS;
  internal `500` responses no longer echo backend error detail (e.g. object-store
  bucket/key/path) to unauthenticated callers.
- **`Symbol::new`** rejects path-traversal characters (`/`, `\`, `..`) since a
  symbol is used verbatim as a storage path component (defense-in-depth).

### Documentation

- Corrected the plugin-secrets guarantee to describe what is actually enforced
  (the `config` map blocks secrets; the `secrets` map holds reference names by
  operator convention).
- Status catalogue reconciled with the codes emitted in the source
  (`RISK.INVALID_REDUCE`, `VALIDATION.BAD_ALERT`, `INTERNAL.*`,
  `DATA.SCHEMA_MISMATCH`, and previously-undocumented `RUN.*`, `AUTH.*`,
  `STORE.*`, `STATE.*` codes).
- Fill-timing, config precedence, `parse_decimal` precision, and the OpenAPI
  `limit` parameter documentation corrected to match the code.
