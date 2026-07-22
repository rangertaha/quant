# Config overrides in SurrealDB + secret-store consolidation

**Status:** planned, staged. Security-sensitive (moves secret handling) and pulls
in a major new dependency (SurrealDB). Being done in reviewable stages, not one
cram. Owner: me (credential-adjacent). Ties to [[surrealdb-plugin-store]].

## Target architecture (what the user asked for)

1. **Layered plugin config:** *defaults from files* (`conf.d/<name>.toml`)
   **⊕ overrides from SurrealDB**. `serve` reads `file defaults` then applies the
   SurrealDB override layer on top per field.
2. **`quant plugin config <plugin>`** writes the operator's edits to **SurrealDB**
   (the override layer), NOT to `conf.d`. The file stays the shipped default; the
   DB holds the deployment's overrides.
3. **Secrets in the form:** a `Secret` field is editable via a **masked** input.
   The material goes to the secret store (see stage 4), the config carries only the
   reference name — never the value in a file or the config table.
4. **Remove the HTTP secret get/set** (`POST /secrets`, `DELETE /secrets/{name}`)
   in favor of `quant plugin config`. Secret management moves from the running
   API to the CLI form + its store.

## What exists today (grounding)

- `PluginStore` (`src/server/plugins.rs`) reads/writes `conf.d/<name>.toml`
  (`PluginConfig { plugin.enabled, config: map, secrets: map<field,name> }`).
- `SecretStore` (`src/server/secrets.rs`) is **in-memory**, set via `POST /secrets`;
  `load_file` exists but `serve` starts EMPTY and never loads a file. There is no
  `save_file`. Secrets today are runtime-only, API-set.
- The form (`src/tui_plugin.rs`, commit e0a0636) already renders every field kind
  + validation + save-on-valid; it writes to `conf.d` and shows secrets read-only.

## Staged plan (each stage lands green + committed)

### Stage 1 — a `ConfigSource` seam (storage-agnostic layering)
Introduce a trait the form and `serve` both use:
`load_effective(name) -> PluginConfig` (file defaults ⊕ overrides) and
`save_override(name, PluginConfig)`. Back it initially with the **file** store
(behavior identical to today) so the seam lands without SurrealDB. The form and
`serve` switch to calling the seam. No dependency added yet.

### Stage 2 — SurrealDB override backend (the dependency)
Add `surrealdb` as an **optional feature** (`--features surrealdb`), config
`[surrealdb] { enabled, url, namespace, database }` (token/creds by env, never
config). Implement the `ConfigSource` override half against SurrealDB: read the
override doc per plugin, merge over the file defaults; `save_override` upserts.
When disabled/unreachable, fall back to file-only with a loud log (never silently
lose overrides). Async: the form runs a tiny runtime for the one call.

### Stage 3 — form writes overrides to SurrealDB
Point `quant plugin config` at the `ConfigSource.save_override` (SurrealDB when
enabled). The file remains the read-only default shown when no override exists.

### Stage 4 — secret store consolidation + form secret entry
Decide the secret backing store (SurrealDB table with at-rest handling, or a
gitignored `secrets` file the form writes and `serve` loads). Make the form's
`Secret` field a **masked** input that writes material to that store and the
reference name to the config; never the value to a file/table in cleartext, never
logged. Wire `serve` to load it.

### Stage 5 — remove the HTTP secret get/set
Delete `POST /secrets` and `DELETE /secrets/{name}` (keep a value-less `GET
/secrets` listing if still useful for the dashboard). Update the status codes and
docs. This is the irreversible API change — do it last, after the CLI path fully
replaces it.

## Decisions (confirmed 2026-07-22)
- **Secret store:** SurrealDB, at-rest — credentials live in SurrealDB with
  at-rest protection (stage 4 must implement encryption-at-rest, not plaintext).
- **Dependency:** SurrealDB is a DEFAULT dependency (always compiled in), not a
  feature flag. Config still falls back to file-only when SurrealDB is unreachable
  (loud log), so a missing server degrades rather than breaks.
- **HTTP secret API:** remove `POST /secrets` + `DELETE /secrets/{name}` — do it
  last (stage 5), once the form path fully replaces it.

## Progress
- Stage 0 (form UI/validation): DONE (commit e0a0636).
- Stages 1-2 (SurrealDB dep + ConfigStore, file ⊕ DB overrides): DONE (commit 182635d).
- Stage 3+ blocked on an access-model decision (below).

## Three-tier layering (added 2026-07-22, with multi-user)
Config resolves in three layers, each winning over the one before:
1. **File defaults** — `conf.d/<name>.toml` (shipped/operator baseline).
2. **Global overrides** — admin, in SurrealDB. **This is the single-scope override
   layer already built (stages 1-4)** — keyed by plugin name today; it becomes the
   `global` scope.
3. **Per-user overrides** — each user, in SurrealDB. A user's personal config on
   top of global.

Effective config for user U = `file ⊕ global ⊕ user:U`. **Permissions (ties to
the auth work):** `admin` edits the `global` layer; every user edits only their
own `user:<id>` layer. Implementation: the override record gains a **scope key**
(`global` | `user:<id>`); `load_effective(name, scope)` merges file → global →
user; `save_override(name, scope, cfg)` writes the caller's scope. The
`GET/PUT /plugins/{name}/override` endpoints resolve the authenticated user →
scope (admin may target `global`). Depends on [[auth-multiuser-2fa]] for identity,
so it lands WITH the multi-user build, not before.

## Access model (DECIDED: A — form is a client of `serve`)
`serve` owns the embedded ConfigStore; the form reads/writes overrides through a
new authenticated endpoint (`GET/PUT /plugins/{name}/override`) and requires
`serve` running (like `quant tui`). This avoids the single-process DB lock.

Embedded SurrealKV is single-process. The CLI form and a running `serve` are two
processes; both opening the same embedded DB contend for the lock. Options:
- **(A) Form is a client of `serve`.** `serve` owns the embedded DB; the form
  reads/writes overrides through a new authenticated endpoint (e.g.
  `GET/PUT /plugins/{name}/override`). No lock conflict; one DB owner. Cost:
  `quant plugin config` requires `serve` running (like `quant tui`).
- **(B) Form writes the embedded DB directly.** Works offline; conflicts if
  `serve` holds the lock. Simpler but the concurrency hole is real.
- **(C) SurrealDB as a server** (ws/http) both connect to — reintroduces an
  external server, against the embedded/"part of the program" intent.
