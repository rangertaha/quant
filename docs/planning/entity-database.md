# Entity database — profiles for groups, people, places, things, assets

> **Status: in progress.** Stage 1 (the Rust `EntityStore` + meta-schema) is being
> built; stages 2–3 (HTTP API, auto-generated CRUD UI) are planned. Confirmed with
> the user 2026-07-22.

## What it is

A general **entity / knowledge-graph store** on the embedded SurrealDB (SurrealKV,
pure-Rust, no external service — same engine as the config store). It holds
**profiles** of five fixed kinds — **group, person, place, thing, asset** — where
each kind hosts **user-defined types** (e.g. "Hedge Fund" under *group*, "Exchange"
under *place*), and each type declares **properties** and **relationships**. A
schema-driven UI is generated automatically from the type definitions.

This is the concrete build-out of the `surrealdb-plugin-store` backlog item
(entities/relations/news/RAG) and ties to `data-platform.md` (entity resolution).

## Confirmed design decisions

1. **Type definitions are META-SCHEMA AS DATA** — stored as SurrealDB records, not
   DDL or Rust code. Types can be added/edited at runtime through the UI, and both
   the backend validation and the UI render from these defs. This is what makes the
   CRUD UI genuinely auto-generated.
2. **Fixed 5 kinds, user types under each** — group/person/place/thing/asset are
   built-in top-level categories; users define specific types (with properties +
   relationships) under them.

## Data model (meta-schema)

- `EntityKind` = Group | Person | Place | Thing | Asset (fixed).
- `PropType` = Text | Number | Date | Bool | Enum(options) | Reference(target type).
- `PropDef { key, label, ptype, required }`.
- `RelationDef { edge, target_type, cardinality: One|Many }`.
- `TypeDef { name, kind, properties: [PropDef], relations: [RelationDef] }` — one
  user-defined type under a kind.
- `Entity { id, type_name, props: {key -> value} }`; relationships are native
  SurrealDB `RELATE` graph edges, defined by the type's `RelationDef`s.

Validation (meta-schema-driven): required props present, values match their
`PropType`, enum values in range, references resolve to an entity of the target type.

## Stages

- **Stage 1a — store layer (Rust). DONE.** `src/store/entity.rs`: the model above +
  an `EntityStore` on embedded SurrealDB (ns `quant` / db `entities`): type-def CRUD,
  entity CRUD with full meta-schema validation (required / type / enum / unknown-prop
  / reference-resolution / name-safety). Unit-tested with the `Mem` engine (7 tests).
- **Stage 1b — relationship edges (Rust). NEXT.** `relate`/`list_related`/`unrelate`
  via SurrealDB `RELATE` graph edges, validated against the type's `RelationDef`s
  (edge name declared, target type matches, cardinality enforced).
- **Stage 2 — HTTP API.** RBAC-gated axum endpoints: `/entity/types`,
  `/entity/entities`, `/entity/relations` (list/create/read/update/delete),
  validated by the store. New `ManageEntities` (or reuse a config permission).
- **Stage 3 — auto-generated CRUD UI.** A schema-driven React renderer in `ui/`:
  fetch type defs → render a list/table + create/edit forms (a widget per
  `PropType`, relation-pickers for references), following the existing two-pane
  admin-console pattern. vitest-tested.
- **Stage 4 — seed + polish.** Seed the 5 kinds and a few starter types; search,
  validation UX, relationship browsing.
- **Stage 5 (FUTURE) — DAG-based analysis tasks.** Requested 2026-07-22: DAG tasks
  that analyze/transform the stored entity data (traverse relationships, aggregate,
  derive/enrich profiles, feed downstream). Future work — a task-graph engine over
  the entity store, run as jobs. Not near-term.

## Invariants

- All-Rust, embedded, zero external services (matches the distributed/all-Rust
  constraint). Off the money path — no risk-gate/determinism impact.
- Names/ids validated against an allowlist before becoming record ids (as the
  config store does) so a write can't orphan against a stricter read path.
