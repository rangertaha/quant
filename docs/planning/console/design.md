# Console — research & widget data sources

> **The IA is void (2026-07-30).** The earlier version of this doc designed
> fixed *places/sections*, task-ranked *screens*, and a *screen anatomy* —
> all of which assumed the console team designs the interface. It doesn't:
> **the operator builds their own interface** from widgets on a tiling tree
> ([tiling.md](tiling.md)), with the forward plan in [plan.md](plan.md).
> What survived that shift, and all this doc now holds, is two things that
> don't depend on a fixed layout: the **TUI research principles** (§1) and
> the **data-source catalog** — what data each widget kind can draw and from
> which route (§2). Everything else was deleted as invalid.

## 1. TUI research principles (layout-independent)

From studying k9s, lazygit, btop/htop, Harlequin, Posting, Bloomberg's
keyboard grammar, and Textual. These are *principles*, not a screen design —
they hold no matter how the operator arranges their widgets:

1. **One universal command line** (`:`) reachable from anywhere — navigation,
   actions, search in one fuzzy prompt. Depth collapses to O(1).
2. **Noun-first grammar, contextual verbs** — select an object, keys act on
   *it* (→ our vim grammar, tiling.md §4).
3. **Hints generated from the real binding table** — cannot drift (→
   which-key + help overlay from the trie).
4. **Esc pops one level, predictably** (→ the 4-level precedence, tiling.md §4).
5. **Selection tracks identity, not row index, under live refresh** — the
   single most consequential detail (→ per-row `key`, tiling.md §9; the fix
   for today's index-based `sel`).
6. **Safety state visible always** — what am I connected to, is it healthy (→
   permanent safety chrome, tiling.md §10).
7. **Show the real commands** — trust from transparency (→ EVENTS ops log of
   every GraphOp).
8. **Friction proportional to consequence** — one key to read, confirm to
   destroy, typed-confirm + 2FA on the money path.

Anti-patterns to avoid: cursor jump under refresh, hidden keymaps,
inconsistent Esc, floating-window soup, magic defaults.

**The friction ladder:**

| Consequence | Cost |
|---|---|
| read / navigate | one key |
| create / edit | form + explicit Save |
| delete a record | `dd` |
| delete a type | refused while records exist (server 409) |
| pause / flatten / kill | typed word confirm + YubiKey OTP (`/commands`) |
| arm real money | **not in the console** — CLI + operator flags only |

## 2. Widget data-source catalog

The operator places widgets; this is what each built-in widget kind draws and
from which server surface (verified against `src/server/http.rs`). New
entity types automatically yield a `Records{type}` widget; `.rhai` scripts
add their own (tiling.md §9).

| Widget | Draws | Source | Refresh |
|---|---|---|---|
| Truth | equity, allocated, exposure, kill-switch, mode | `GET /account` + `/brokers` | tick |
| Bots | name, instrument, state, sleeve, position, target | `GET /bots` | tick |
| Brokers | connected/paper, secrets-ready, active | `GET /brokers` | tick |
| Flow | proposed/approved/rejected{code}/fills | `GET /metrics` (Prometheus text) | tick |
| Runs | id, kind, symbol, return, equity curve, fills, rejections | `GET /runs`, `/runs/{id}` | SSE nudge |
| Alerts | symbol, op, price, armed/fired | `GET /alerts`; write `POST/DELETE /alerts` | SSE nudge |
| Records{type} | records of an entity type; master list | `GET /entity/of/{type}` | tick |
| Detail{id} | one record's props + relation edges | `GET /entity/record/{id}` | on demand |
| Schema | a TypeDef as an editable form (properties, relations, cardinality) | `GET/PUT /entity/types/{name}` | on demand |
| Graph | desired DAG from types + `feeds` edges (computed like the reconciler) | `GET /entity/*` | on demand |
| Plugins | descriptor-generated config form, instance keys, secrets-by-name | `GET/PUT /plugins/{name}/override` | on demand |
| Users/Groups | RBAC admin (permission-gated; server 403 → "no permission" cell) | `GET /users`, `/groups` | on demand |
| OpsLog | every GraphOp the console issued (client-side, `Client::apply`) | in-memory | live |

Notes that constrain widgets:
- **Schema/Graph edits are engine mutations** — editing a type or a `feeds`
  edge reshapes the live DAG via the watcher; the widget must say so.
- **Secrets are shown by name only**, never value (server never returns them).
- **Identity-keyed selection** everywhere (principle 5): rows carry a stable
  id so the cursor holds under refresh.

## 3. Live data discipline

- Idle tick (3s) refreshes visible widgets; **never** a widget in insert
  state (form/filter entry) — now per-widget, not global (tiling.md §8).
- SSE nudges (`alerts`, `{"run":…}`) trigger targeted refetch, not polling.
- Selection re-anchored by id after every refresh.
- `pause` freezes live refresh — but **never** the safety indicator/banner
  data (tiling.md §10).

## 4. Server gaps (backlog, not blockers)

1. **`GET /graph`** — the applied `GraphSpec` + per-node `node_metrics`
   (computed today, filtered before the sink). The Graph widget shows
   desired-state without it; live per-node throughput needs it.
2. **Typed SSE events** — the stream carries two refetch strings; typed
   order/fill/node-metrics events would make widgets push-driven.
3. **`/orders`, `/positions`** — live detail is only aggregated (`/account`,
   `/bots`) or per-run (`/runs/{id}`).
4. **`rhai_node` path allowlist** — security prerequisite (plan.md §4.6).
