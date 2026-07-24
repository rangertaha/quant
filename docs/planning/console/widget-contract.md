# Widget contract, concurrency & performance

The implementation-facing spec: the core abstraction every widget implements,
the threading model, the performance requirements, and the remaining coverage
checklist. Companion to [tiling.md](tiling.md) (layout) and
[architecture.md](architecture.md) (diagrams 7 = concurrency). **On hold.**

## 1. The `Widget` trait (the core abstraction)

Built-in and scripted widgets are the SAME interface — TEA at the leaf. A
widget is pure over its own state + a data snapshot; it never does I/O, never
draws to the terminal directly, and returns effects as requests.

```rust
trait Widget {
    /// Static shape — drives the picker and the min-size render rule.
    fn meta(&self) -> WidgetMeta;            // { title, min_w, min_h, refresh }

    /// Which server data this widget needs THIS frame, as route keys. The
    /// runtime fetches/coalesces these; the widget never calls the network.
    fn data_needs(&self, cfg: &Config) -> Vec<DataKey>;   // e.g. [Route("/bots")]

    /// PURE: build rows from the current snapshot. Called only when the
    /// widget is visible and something it depends on changed. Rows carry a
    /// stable `key` per row → identity-stable selection under refresh.
    fn view(&self, cfg: &Config, snap: &Snapshot, area: Rect) -> Vec<Row>;

    /// PURE: a key routed to the focused widget → outcome. `Consumed` stops
    /// propagation to the tile layer; `Effect` requests a mutation
    /// (GraphOp / nav) that the runtime executes through the funnel.
    fn on_key(&mut self, key: Key, cfg: &Config, snap: &Snapshot) -> KeyOutcome;
    // enum KeyOutcome { Ignored, Consumed, Effect(Vec<Request>) }
}
```

- **`state` is runtime-only** (cursor/scroll/filter) — never serialized;
  `config` is the persisted part (which type, filter default, script name).
- **Scripted widgets** are one `impl Widget` (`ScriptWidget`) whose
  `view`/`on_key` call the Rhai functions; the Rhai row shape maps 1:1 to
  `Row` (per-row `key` required). So the tiler, renderer, table engine, and
  selection logic treat built-in and scripted widgets identically.
- **Lifecycle**: created on `Add`/restore, dropped on `Close`. A widget owns
  no connection and no thread — it only declares `data_needs`; the runtime
  owns all fetching. Drop = free its `state`; nothing to clean up.

## 2. Concurrency model (diagram 7)

**One UI thread owns the Model; effects run on a tokio pool; results return
as messages.** The UI thread never blocks.

- **Event select** on the UI thread awaits: key/mouse, the refresh tick,
  the result channel (mpsc), and resize — whichever fires produces a `Msg`.
- **`update` + `normalize` are pure and synchronous** on that thread; they
  mutate the Model and **enqueue effect requests** (`Fetch`, `Persist`,
  `Submit`) — they do not perform them.
- **The fetch pool** (tokio tasks) runs `Fetch`/`Submit` against the reqwest
  client. Each completion sends `Msg::Fetched(key, data, generation)` back
  through the channel; the UI thread folds it into the **snapshot cache**.
- **`view` reads the snapshot cache**, never the network. First frame shows
  "loading" until data arrives; thereafter last-good values (never blocks,
  never a blank on a slow route).
- **The refetch race dies here** (review 3.2): each `(widget-kind, route)`
  carries a monotonic generation; a result with a stale generation is
  dropped on arrival, so a slow tick can't overwrite a fresh SSE nudge.

## 3. Performance — the issues, and the requirements that answer them

Real risks in an immediate-mode tiling TUI, each with the design rule that
prevents it (these are REQUIREMENTS, not optimizations-for-later):

1. **Full-tree re-render every tick is wasteful.** ratatui rebuilds all
   `Line`/`Span` vecs each draw; at a fixed 3 s tick × a deep tree that is
   constant allocation churn.
   → **Event-driven redraw**: draw only when state actually changed (a key,
   a folded `Fetched`, a resize) — not on a blind timer. The tick only
   *schedules fetches*; it triggers a redraw only if a snapshot changed.
   ratatui already diffs its back-buffer, so terminal writes stay minimal;
   this cuts the Rust-side build cost too.

2. **N widgets each polling their route = fetch storm.** 8 tabs × several
   widgets each hitting `/bots`/`/account` per tick is dozens of calls/sec.
   → **Coalesce by route** (many widgets sharing `/bots` = one fetch, shared
   snapshot) **and fetch only VISIBLE widgets** — hidden tabs fetch nothing.
   A 5-tab layout costs one tab's worth of traffic.

3. **Hidden tabs cost nothing.** Only the focused tab's subtree is rendered
   and its widgets' `data_needs` are active. Switching tabs triggers that
   tab's first fetch (shows last-good if cached).

4. **Big record lists rebuilt each frame.** Content-fit column measurement is
   O(rows×cols); a 10k-row `Records` widget must not remeasure 10k rows/frame.
   → **Viewport windowing**: `view` receives its `Rect` and builds only the
   visible rows (+ a small overscan); column widths measure the window, not
   the dataset. The server already caps series at 50k; lists page.

5. **Layout-persist storm.** Holding `Ctrl-w +` writes `tree.json` on every
   ppt step = fsync per keystroke.
   → **Debounce persistence**: coalesce layout writes to ~250 ms after the
   last mutation (crash-window is one debounce interval, acceptable for
   layout; content still writes immediately through the funnel).

6. **Script `view()` eval cost.** Each scripted widget runs Rhai per refresh.
   → The `refresh_secs >= 1` clamp + visible-only + snapshot-cached
   `ctx.get` bound it; a scripted widget is never on the keystroke path.

7. **`apply(tree,cmd)` cloning the tree per keystroke.** For the UI tree
   (dozens of nodes) a clone-on-write is negligible; noted only so a builder
   doesn't reach for an arena prematurely. Revisit only if trees get huge
   (they won't — it's a human-arranged layout).

Net: with event-driven redraw + visible-only coalesced fetch + windowed
tables + debounced persistence, the console stays flat regardless of how many
tabs/widgets the operator creates. These four are stage-3 acceptance criteria.

## 4. Migration mechanics (current `Pane` code → tiling)

Strangler-fig, not big-bang:

1. Introduce `Widget` + the tree behind the existing `Command::Console`
   unchanged (stage 1–2 land pure, untested-by-UI).
2. **Adapter widgets**: wrap today's `Records`, `Form`, `Monitor` panes as
   `impl Widget` so they tile without rewrite; the current `Pane` enum
   becomes a thin `WidgetKind` set.
3. Flip the entry to render the tree (blank-start); the old flat navigation
   is gone, but each pane's *logic* is reused inside its adapter.
4. Delete `Pane::Deck` (traversal is tiled master–detail); retire the
   remaining `Pane` scaffolding once every pane is a widget.

Each step lands green through the full gate; no stage leaves the console
non-working.

## 5. Remaining coverage checklist (fill as each stage begins)

- [ ] **Terminal-compat matrix** — min usable size (below → "resize me"
      cell), truecolor→ANSI fallback, resize mid-pending-sequence,
      non-UTF8/box-drawing fallback.
- [ ] **Error/edge states** — server unreachable AT STARTUP (banner covers
      running, not boot), a widget whose route 403s (per-widget "no
      permission" cell), JWT/token expiry mid-session (re-auth prompt, don't
      crash), partial snapshot (some routes up, some down).
- [ ] **Mouse depth** — scroll-wheel (scroll focused widget), coordinate→tree
      hit-testing for click-to-focus, click on a tab strip vs. a widget.
- [ ] **`:` command namespace** — collision rule: built-in > user-alias >
      tab-name > script-registered; unknown command → error line, never a
      no-op; script commands ops-logged when they mutate.
- [ ] **Console self-observability** — a debug log (`--log`?), a way to see a
      widget/script's last error without it corrupting the frame.
- [ ] **Config schema versioning** — `keybindings.json`/`theme.json` version
      fields + the same preserve-unknown/`.bad` policy as `tree.json`.
- [ ] **Which-key/help completeness** — generated help must cover tile layer,
      per-widget keys, and script-registered bindings in one overlay.
