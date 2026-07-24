# Console — the working plan

The single forward-looking source of truth for the console. Reconciles every
decision made 2026-07-22..30 and every fix from the 2026-07-30 adversarial
review. Companion specs: **[tiling.md](tiling.md)** (the layout/keys/scripting
core, authoritative) and **[design.md](design.md)** (TUI research
principles + the widget data-source catalog). **Build is on hold** — this is the plan to
build *from* when released.

## 1. What the console is (one paragraph)

A keyboard-first terminal app (ratatui/crossterm) that is an i3-style tiling
window manager over **widgets**, driven by a vim/neovim key grammar, backed
by the server's entity API. It boots to a blank tab bar; the operator builds
their own workspace by placing widgets (`Ctrl-w n`) into a tree of splits and
named tabs; the layout persists as a local JSON file. Widgets are built-in
(bots, brokers, flow, runs, alerts, records-of-a-type, detail, truth) or
`.rhai` scripts. Trading DATA (entities, schema, state) lives in the server; the console's
own config (layout, theme, keybindings, widget scripts) is local — the
console is self-contained (tiling.md §6).

## 2. Built (the tiling console is now the default `quant console`)

The classic pane-based console was removed 2026-07-31; `quant console` now
runs the tiling app. `src/console/` is: tile (tree + verbs), trie (keymap +
local keybindings.json), widget (Widget trait + built-in widgets: account/
bots/brokers/flow/runs/alerts), render (pure walk), fetch (async, diagram 7),
persist (tree.json + lock), tiling (app: dispatch, picker, safety chrome,
live loop), data (minimal HTTP client). ~55 console tests, full gate green.

Not yet ported from the classic console (parity backlog): entity CRUD
(a Records widget + write path), form editing, plugin config, the `:`
command line. These become widgets on the tiling substrate.

## 3. The decisions, settled (what plan.md commits to)

| Area | Decision |
|---|---|
| Layout | one `Tile` tree; root `Tabbed`; blank start; root exempt from flatten (tiling.md §1,§3) |
| Focus | per-container pointer-path markers, re-derived after normalize (§2) |
| Keys | vim sequence trie; `Ctrl-w` window layer; digits = counts; tabs via `gt`/`:tab`; insert/normal boundary (§4) |
| Console config | keybindings, theme, layout, widget scripts all LOCAL in `~/.config/quant/console/`; console is self-contained, server is data-only (§6) |
| Persistence | local JSON (`tree.json`), single-instance lock, preserve-unknown, versioned, `.bad-<n>` (§6) |
| Widgets | built-in + records-of-type + `.rhai` scripts; forms are transient, unsaved-to-disk tiles (§8) |
| Scripting | 5 capabilities, all through TEA requests; trust gate; on_key-only mutation (§9) |
| Traversal | tiled master–detail, deck retired (§12) |
| Safety | permanent one-glyph indicator + three-state banner, non-optional (§10) |

## 4. Security model (asked 2026-07-30) — the one section to get right

The console runs with the operator's token; its scripting surface is the
attack surface. Layered defenses:

1. **Server RBAC is the only real wall.** Every widget/`ctx.get`/`ctx.submit`
   call is authorized server-side by the token's permissions
   (`Read`/`ConfigGlobal`/…). `required_permission` on a tab is a *display*
   hint, never authorization (tiling.md §7).
2. **Reserved output types stay compiled-trusted-only.** No script and no
   entity write can mint `approved_order`/`target`/`fill` — enforced in the
   engine, unchanged by the console.
3. **Real-money arming is operator-CLI-only.** The console never arms; no
   script path reaches it.
4. **Script supply chain is gated.** A `.rhai` in `widgets_dir` is inert
   until `:widgets trust <name>` (recorded locally). Dropping a file does not
   run code (fixes review 4.1).
5. **Scripts mutate only on explicit keystrokes.** `view`/`meta` are pure;
   only `on_key` may `ctx.submit`/`ctx.tile`/`ctx.focus`. Every mutation is
   confirmed (diff prompt for DAG changes) and ops-logged with the script
   name.
6. **`rhai_node` path confinement is an ENGINE fix, not a console one.**
   Console widget scripts and engine `rhai_node` scripts are separate
   subsystems (tiling.md §9). A console script's `ctx.submit` can only write
   an entity record; whether the *engine* then loads it safely is governed
   server-side. The hardening: the entity API / reconciler confines a
   `rhai_node` record's `path` to the server's plugins dir — correct for ANY
   submitter (operator or script), independent of the console. Contained
   today by the Rhai sandbox + reserved-type check + `ConfigGlobal` gate;
   this adds defense-in-depth. Severity LOW–MED (not arbitrary-code-exec).*
7. **Script default-key shadowing needs trust too** — a script rebinding a
   built-in default requires the trust approval; user-file bindings are
   inviolate (fixes 4.4).
8. **Safety cannot be hidden or paused** — the safety indicator + banner are
   permanent chrome; `pause` never pauses their data source (fixes 5.1).

**Non-console prerequisite (engine subsystem, do independently):** the
`rhai_node` path allowlist in `src/dataflow/registry.rs:211,224` — `path`
goes straight to `ScriptNode::load` with no directory confinement. Contained
today by the Rhai sandbox (sync/op-limited/no-custom-syntax) + the
reserved-type check (`check_free_output`) + the `ConfigGlobal` gate, so it is
NOT arbitrary-code-exec; the allowlist is defense-in-depth. Belongs to the
engine's own Rhai-node subsystem, not the console's widget scripts.

## 5. Open risks resolved by the review (traceability)

Every HIGH/MED finding and where it's now handled:

- 1.1 digit grammar → counts-only, opt-in number paths (tiling.md §1,§4).
- 1.2 `n`/`d` collisions → `n`=next-match, delete is `dd` only (§4).
- 1.3 Esc overload → 4-level precedence + Esc-forbidden-in-sequences (§4).
- 1.4 pending indicator / Ctrl-w in text → transient overlay + insert
  boundary (§4).
- 2.1 root normalization → explicit root exemption (§1,§3).
- 2.2 focus after merge → pointer-path re-derivation (§2).
- 2.3 Move at root / Leaf naming → wrap-in-named-split; Leaf carries name (§1,§4).
- 2.4 Add on empty root / resize underflow / equalize rounding → specified (§3,§4).
- 3.1 two-instance clobber → single-instance lock, second is read-only (§6).
- 3.2 refetch races → async snapshot, last-good (§9); per-widget refresh (§8).
- 4.1–4.4 script security → §4 above.
- 5.1 safety visibility → §10, permanent chrome + 3-state banner.
- 6.1–6.3 persistence → preserve-unknown, version policy, `.bad-<n>`, single
  focus source, deleted-target cells (§6).
- 7.1–7.6 doc contradictions → tiling.md rewritten authoritative; design.md
  marked historical; this plan reconciles.
- 8.1–8.5 migration → forms as transient tiles, insert/normal boundary,
  `:` namespace resolution, script rows carry `key`, tab verbs added.

## 6. Build order (on hold; each stage lands green through the full gate)

0. **Prereq (server):** `rhai_node` path allowlist (§4.6). Small, isolated,
   valuable on its own.
1. **Tree core:** `Tile` + pointer-path focus + directional focus +
   `normalize` (pure, property-tested, root exemption). No UI change yet.
2. **Keys:** sequence trie + `Ctrl-w` grammar + insert/normal boundary +
   keybinding-file loader + which-key overlay.
3. **Render + persist + migrate:** tree render; local-JSON persistence
   (lock, preserve-unknown, versioned, `.bad`); migrate MONITOR/Records/Form
   to widgets; delete `Pane::Deck`. **Ships the §10 safety chrome (release
   gate) AND the four performance criteria (widget-contract.md §3:
   event-driven redraw, visible-only coalesced fetch, windowed tables,
   debounced persistence).**
4. **Scripted widgets:** trust gate, async budgeted `ctx.get`, on_key-only
   mutation + confirm + ops log, the 5 capabilities.

Then the deferred sections (SCHEMA designer, EVENTS ops-log, GRAPH, ALERTS)
become widgets/tabs on the tiling substrate rather than bespoke screens.

## 7. Explicitly deferred / not doing

Floating windows, multi-output, marks/scratchpad (tiling.md §11); drag-to-
rearrange (mouse is focus/activate only); sharing layout via the DB (layout
is per-machine by design). Server gaps still open (from design.md §8):
`GET /graph`, typed SSE events, `/orders`+`/positions`.
