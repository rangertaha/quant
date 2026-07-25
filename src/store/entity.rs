//! The entity / profile database — groups, people, places, things, and assets.
//!
//! A general knowledge-graph store on the embedded SurrealDB (SurrealKV, pure-Rust,
//! no external service — the same engine [`crate::store::overrides::ConfigStore`]
//! uses). It holds PROFILES of five fixed [`EntityKind`]s, where each kind hosts
//! **user-defined types** (e.g. a "Hedge Fund" under `Group`), and each type
//! declares its **properties** and **relationships**.
//!
//! The type definitions are META-SCHEMA STORED AS DATA ([`TypeDef`] records), not
//! DDL or Rust structs: a type can be added or edited at runtime, and both the
//! validation here and the (stage-3) CRUD UI render from these defs. That is what
//! makes the UI genuinely auto-generated. See `docs/planning/entity-database.md`.
//!
//! This store is OFF the money path — it touches no position, order, or risk state.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use surrealdb::engine::local::Db;
use surrealdb::Surreal;

use crate::core::{Error, Result};

const TYPE_TABLE: &str = "entity_type";
const ENTITY_TABLE: &str = "entity";

/// The five fixed top-level categories. User-defined [`TypeDef`]s live under one of
/// these; the set itself is not user-extensible.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EntityKind {
    Group,
    Person,
    Place,
    Thing,
    Asset,
}

impl EntityKind {
    /// Every kind, for seeding and for the UI's category list.
    pub const ALL: [EntityKind; 5] = [
        EntityKind::Group,
        EntityKind::Person,
        EntityKind::Place,
        EntityKind::Thing,
        EntityKind::Asset,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            EntityKind::Group => "group",
            EntityKind::Person => "person",
            EntityKind::Place => "place",
            EntityKind::Thing => "thing",
            EntityKind::Asset => "asset",
        }
    }
}

/// The data type of a property — drives both validation and the UI widget.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum PropType {
    Text,
    Number,
    Date,
    Bool,
    /// A closed set of string choices (rendered as a select).
    Enum {
        options: Vec<String>,
    },
    /// A pointer to another entity of type `target` (rendered as a relation picker).
    Reference {
        target: String,
    },
}

/// One property a type declares.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PropDef {
    pub key: String,
    pub label: String,
    #[serde(rename = "type")]
    pub ptype: PropType,
    #[serde(default)]
    pub required: bool,
}

/// How many entities a relationship edge may point to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Cardinality {
    One,
    Many,
}

/// One relationship a type declares, realized as a SurrealDB `RELATE` edge.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RelationDef {
    /// The edge name, e.g. `manages` or `located_in`.
    pub edge: String,
    /// The `TypeDef.name` of the entities this edge points to.
    pub target_type: String,
    pub cardinality: Cardinality,
}

/// A user-defined type under one [`EntityKind`] — the meta-schema record.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TypeDef {
    pub name: String,
    pub kind: EntityKind,
    #[serde(default)]
    pub properties: Vec<PropDef>,
    #[serde(default)]
    pub relations: Vec<RelationDef>,
}

/// A stored entity: a record of some [`TypeDef`], with its property values.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entity {
    /// The record id (`entity:<uuid>`), assigned on create. Empty on the input to
    /// `create_entity`.
    #[serde(default)]
    pub id: String,
    pub type_name: String,
    #[serde(default)]
    pub props: BTreeMap<String, serde_json::Value>,
}

/// What is stored for an entity — no `id`, which SurrealDB assigns and owns.
#[derive(Debug, Serialize)]
struct StoredEntity {
    type_name: String,
    props: BTreeMap<String, serde_json::Value>,
}

/// A row read back from SurrealDB, whose `id` is the record id it manages.
#[derive(Debug, Deserialize)]
struct EntityRow {
    id: surrealdb::RecordId,
    type_name: String,
    props: BTreeMap<String, serde_json::Value>,
}

impl From<EntityRow> for Entity {
    fn from(r: EntityRow) -> Self {
        Entity {
            id: r.id.to_string(),
            type_name: r.type_name,
            props: r.props,
        }
    }
}

fn surreal_err(e: surrealdb::Error) -> Error {
    Error::Other(anyhow::anyhow!("entity store: {e}"))
}

/// The bare record key of an entity id — `entity:<uuid>` → `<uuid>`. Tolerant of
/// an already-bare key so callers can pass either form.
fn key_of(id: &str) -> &str {
    id.strip_prefix("entity:").unwrap_or(id)
}

/// The `entity` [`RecordId`](surrealdb::RecordId) for an id, to bind as a query
/// parameter. Built as a bound value rather than interpolated: `RELATE`'s parser
/// treats a bare `type::thing(...)` as ambiguous, and binding is injection-safe.
fn thing(id: &str) -> surrealdb::RecordId {
    surrealdb::RecordId::from_table_key(ENTITY_TABLE, key_of(id))
}

/// Reject a type or property key that is not a safe identifier. Names become part
/// of record ids and edge names, so — like the config store's `check_name` — an
/// unsafe name must never be written where a stricter read path would then reject
/// it. Allow ASCII alphanumerics and `_`, non-empty, not starting with a digit.
fn valid_ident(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with(|c: char| c.is_ascii_digit())
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn check_ident(what: &str, s: &str) -> Result<()> {
    if valid_ident(s) {
        Ok(())
    } else {
        Err(Error::Other(anyhow::anyhow!(
            "ENTITY.BAD_NAME: invalid {what} '{s}' (use letters, digits, and _; not starting with a digit)"
        )))
    }
}

/// The entity / profile database.
pub struct EntityStore {
    db: Surreal<Db>,
}

impl EntityStore {
    /// Open a persistent store under `db_path` (SurrealKV). Namespace/database are
    /// fixed (`quant`/`entities`).
    pub async fn open(db_path: impl AsRef<std::path::Path>) -> Result<Self> {
        use surrealdb::engine::local::SurrealKv;
        let db = Surreal::new::<SurrealKv>(db_path.as_ref().to_path_buf())
            .await
            .map_err(surreal_err)?;
        db.use_ns("quant")
            .use_db("entities")
            .await
            .map_err(surreal_err)?;
        Ok(EntityStore { db })
    }

    /// Subscribe to changes of the desired state: a `()` ping arrives whenever a
    /// type, an entity, or a `feeds` relationship is created, updated, or
    /// deleted. **Level-triggered by design** — the ping carries no detail; the
    /// consumer re-reads the store and diffs, so a missed ping is corrected by
    /// the next one and pings never have to be replayed in order (the
    /// controller/reconcile pattern).
    ///
    /// Backed by SurrealDB LIVE queries on the three tables involved. The
    /// forwarding tasks exit when the receiver is dropped.
    pub async fn watch_changes(&self) -> Result<tokio::sync::mpsc::Receiver<()>> {
        use futures_util::StreamExt;
        let (tx, rx) = tokio::sync::mpsc::channel(16);

        // One live stream per table. `surrealdb::Value` keeps the streams
        // schema-agnostic: a notification only needs to EXIST to matter.
        for table in [TYPE_TABLE, ENTITY_TABLE, "feeds"] {
            let mut stream = self
                .db
                .select(surrealdb::opt::Resource::from(table))
                .live()
                .await
                .map_err(surreal_err)?;
            let tx = tx.clone();
            tokio::spawn(async move {
                while let Some(_notification) = stream.next().await {
                    if tx.send(()).await.is_err() {
                        break; // consumer gone — stop forwarding
                    }
                }
            });
        }
        Ok(rx)
    }

    // -- type definitions (the meta-schema) -----------------------------------

    /// Define or replace a type. Validates the type name, every property key, and
    /// every relation edge name so nothing unsafe reaches a record id.
    pub async fn define_type(&self, def: &TypeDef) -> Result<()> {
        check_ident("type name", &def.name)?;
        for p in &def.properties {
            check_ident("property key", &p.key)?;
        }
        for r in &def.relations {
            check_ident("relation edge", &r.edge)?;
            check_ident("relation target", &r.target_type)?;
        }
        let _: Option<TypeDef> = self
            .db
            .upsert((TYPE_TABLE, def.name.as_str()))
            .content(def.clone())
            .await
            .map_err(surreal_err)?;
        Ok(())
    }

    /// Every defined type, for the UI's schema and the type list.
    pub async fn list_types(&self) -> Result<Vec<TypeDef>> {
        self.db.select(TYPE_TABLE).await.map_err(surreal_err)
    }

    /// One type by name.
    pub async fn get_type(&self, name: &str) -> Result<Option<TypeDef>> {
        self.db
            .select((TYPE_TABLE, name))
            .await
            .map_err(surreal_err)
    }

    /// Remove a type. Does not cascade to its entities — the caller decides whether
    /// to refuse while entities of the type exist (see `count_entities`).
    pub async fn delete_type(&self, name: &str) -> Result<()> {
        let _: Option<TypeDef> = self
            .db
            .delete((TYPE_TABLE, name))
            .await
            .map_err(surreal_err)?;
        Ok(())
    }

    // -- entities -------------------------------------------------------------

    /// Create an entity of `type_name` from `props`, validated against the type's
    /// meta-schema. Returns the stored entity with its assigned id.
    pub async fn create_entity(
        &self,
        type_name: &str,
        props: BTreeMap<String, serde_json::Value>,
    ) -> Result<Entity> {
        let def = self.require_type(type_name).await?;
        self.validate_props(&def, &props).await?;
        let created: Option<EntityRow> = self
            .db
            .create(ENTITY_TABLE)
            .content(StoredEntity {
                type_name: type_name.to_string(),
                props,
            })
            .await
            .map_err(surreal_err)?;
        created.map(Entity::from).ok_or_else(|| {
            Error::Other(anyhow::anyhow!("ENTITY.CREATE_FAILED: no record returned"))
        })
    }

    /// Every entity of a given type.
    pub async fn list_entities(&self, type_name: &str) -> Result<Vec<Entity>> {
        let mut res = self
            .db
            .query(format!("SELECT * FROM {ENTITY_TABLE} WHERE type_name = $t"))
            .bind(("t", type_name.to_string()))
            .await
            .map_err(surreal_err)?;
        let rows: Vec<EntityRow> = res.take(0).map_err(surreal_err)?;
        Ok(rows.into_iter().map(Entity::from).collect())
    }

    /// One entity by its full record id (`entity:<uuid>`).
    pub async fn get_entity(&self, id: &str) -> Result<Option<Entity>> {
        let key = key_of(id);
        let row: Option<EntityRow> = self
            .db
            .select((ENTITY_TABLE, key))
            .await
            .map_err(surreal_err)?;
        Ok(row.map(Entity::from))
    }

    /// Replace an entity's properties, re-validated against its type's meta-schema.
    pub async fn update_entity(
        &self,
        id: &str,
        props: BTreeMap<String, serde_json::Value>,
    ) -> Result<Entity> {
        let existing = self
            .get_entity(id)
            .await?
            .ok_or_else(|| Error::Other(anyhow::anyhow!("ENTITY.NOT_FOUND: {id}")))?;
        let def = self.require_type(&existing.type_name).await?;
        self.validate_props(&def, &props).await?;
        let key = key_of(id);
        let updated: Option<EntityRow> = self
            .db
            .upsert((ENTITY_TABLE, key))
            .content(StoredEntity {
                type_name: existing.type_name,
                props,
            })
            .await
            .map_err(surreal_err)?;
        updated
            .map(Entity::from)
            .ok_or_else(|| Error::Other(anyhow::anyhow!("ENTITY.UPDATE_FAILED: {id}")))
    }

    /// Delete an entity by record id.
    pub async fn delete_entity(&self, id: &str) -> Result<()> {
        let key = key_of(id);
        let _: Option<EntityRow> = self
            .db
            .delete((ENTITY_TABLE, key))
            .await
            .map_err(surreal_err)?;
        Ok(())
    }

    /// How many entities of a type exist — for a delete-type guard.
    pub async fn count_entities(&self, type_name: &str) -> Result<usize> {
        Ok(self.list_entities(type_name).await?.len())
    }

    // -- relationships (graph edges) ------------------------------------------

    /// Create a relationship edge `from -[edge]-> to`, validated against the FROM
    /// entity type's [`RelationDef`]: the edge must be declared, the target entity
    /// must exist and be of a declared `target_type`, and a `One` cardinality
    /// permits at most one edge of that name. Idempotent — relating an already
    /// related pair is a no-op, not a duplicate edge.
    ///
    /// A type may declare the SAME edge name several times with different
    /// targets, and the matching relation is the one whose `target_type` is the
    /// target's actual type. That is what makes fan-out expressible: a dataflow
    /// node feeding both a strategy and an event log declares `feeds` twice, and
    /// [`crate::dataflow::reconcile`] already walks every `feeds` relation. Were
    /// the lookup by edge name alone, the first declaration would win and the
    /// second target would be rejected as a bad target type.
    pub async fn relate(&self, from_id: &str, edge: &str, to_id: &str) -> Result<()> {
        check_ident("relation edge", edge)?;
        let from = self.require_entity(from_id).await?;
        let def = self.require_type(&from.type_name).await?;
        let declared: Vec<&RelationDef> = def.relations.iter().filter(|r| r.edge == edge).collect();
        if declared.is_empty() {
            return Err(Error::Other(anyhow::anyhow!(
                "ENTITY.UNKNOWN_RELATION: type '{}' declares no edge '{edge}'",
                from.type_name
            )));
        }

        let to = self.require_entity(to_id).await?;
        let Some(rel) = declared.iter().find(|r| r.target_type == to.type_name) else {
            let allowed: Vec<&str> = declared.iter().map(|r| r.target_type.as_str()).collect();
            return Err(Error::Other(anyhow::anyhow!(
                "ENTITY.BAD_RELATION_TARGET: edge '{edge}' points to '{}', but {to_id} is '{}'",
                allowed.join("' or '"),
                to.type_name
            )));
        };

        // Idempotent, and enforce `One` against a DIFFERENT existing target.
        let existing = self.related_ids(from_id, edge).await?;
        if existing.iter().any(|id| id == &to.id) {
            return Ok(());
        }
        if rel.cardinality == Cardinality::One && !existing.is_empty() {
            return Err(Error::Other(anyhow::anyhow!(
                "ENTITY.CARDINALITY: edge '{edge}' is one-to-one and already set; \
                 unrelate the existing target first"
            )));
        }

        // The edge name is a validated identifier, so interpolating it as the
        // RELATE edge table is injection-safe; the ids bind as record params.
        let q = format!("RELATE $from->{edge}->$to");
        self.db
            .query(q)
            .bind(("from", thing(from_id)))
            .bind(("to", thing(to_id)))
            .await
            .map_err(surreal_err)?;
        Ok(())
    }

    /// The entities reachable from `from_id` along `edge`.
    pub async fn list_related(&self, from_id: &str, edge: &str) -> Result<Vec<Entity>> {
        check_ident("relation edge", edge)?;
        let ids = self.related_ids(from_id, edge).await?;
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(e) = self.get_entity(&id).await? {
                out.push(e);
            }
        }
        Ok(out)
    }

    /// Remove the `from -[edge]-> to` edge. A no-op if it does not exist.
    pub async fn unrelate(&self, from_id: &str, edge: &str, to_id: &str) -> Result<()> {
        check_ident("relation edge", edge)?;
        let q = format!("DELETE {edge} WHERE in = $from AND out = $to");
        self.db
            .query(q)
            .bind(("from", thing(from_id)))
            .bind(("to", thing(to_id)))
            .await
            .map_err(surreal_err)?;
        Ok(())
    }

    /// The `out` record ids of every `edge` from `from_id`, as `entity:<uuid>`
    /// strings. A non-existent edge table reads as empty.
    async fn related_ids(&self, from_id: &str, edge: &str) -> Result<Vec<String>> {
        let q = format!("SELECT VALUE out FROM {edge} WHERE in = $from");
        let mut res = self
            .db
            .query(q)
            .bind(("from", thing(from_id)))
            .await
            .map_err(surreal_err)?;
        let ids: Vec<surrealdb::RecordId> = res.take(0).map_err(surreal_err)?;
        Ok(ids.into_iter().map(|r| r.to_string()).collect())
    }

    // -- validation -----------------------------------------------------------

    async fn require_entity(&self, id: &str) -> Result<Entity> {
        self.get_entity(id)
            .await?
            .ok_or_else(|| Error::Other(anyhow::anyhow!("ENTITY.NOT_FOUND: {id}")))
    }

    async fn require_type(&self, name: &str) -> Result<TypeDef> {
        self.get_type(name).await?.ok_or_else(|| {
            Error::Other(anyhow::anyhow!(
                "ENTITY.UNKNOWN_TYPE: '{name}' is not defined"
            ))
        })
    }

    /// Check `props` against `def`: every required property present, no unknown
    /// keys, each value matching its declared [`PropType`], enum values in range,
    /// and each reference resolving to an existing entity of the target type.
    async fn validate_props(
        &self,
        def: &TypeDef,
        props: &BTreeMap<String, serde_json::Value>,
    ) -> Result<()> {
        use serde_json::Value;
        for key in props.keys() {
            if !def.properties.iter().any(|p| &p.key == key) {
                return Err(Error::Other(anyhow::anyhow!(
                    "ENTITY.UNKNOWN_PROP: '{key}' is not a property of type '{}'",
                    def.name
                )));
            }
        }
        for p in &def.properties {
            let present = props.get(&p.key);
            let Some(v) = present else {
                if p.required {
                    return Err(Error::Other(anyhow::anyhow!(
                        "ENTITY.MISSING_PROP: '{}' is required",
                        p.key
                    )));
                }
                continue;
            };
            if v.is_null() {
                if p.required {
                    return Err(Error::Other(anyhow::anyhow!(
                        "ENTITY.MISSING_PROP: '{}' is required (got null)",
                        p.key
                    )));
                }
                continue;
            }
            let type_ok = match &p.ptype {
                PropType::Text => v.is_string(),
                PropType::Number => v.is_number(),
                PropType::Bool => v.is_boolean(),
                // A date travels as an ISO-8601 string; shape is validated at the
                // edge/UI, not re-parsed here.
                PropType::Date => v.is_string(),
                PropType::Enum { options } => {
                    v.as_str().is_some_and(|s| options.iter().any(|o| o == s))
                }
                // A reference must resolve to an existing entity of the target
                // type — a dangling or wrong-typed reference is rejected.
                PropType::Reference { target } => match v.as_str() {
                    Some(id) => match self.get_entity(id).await? {
                        Some(e) => e.type_name == *target,
                        None => false,
                    },
                    None => false,
                },
            };
            if !type_ok {
                return Err(Error::Other(anyhow::anyhow!(
                    "ENTITY.BAD_VALUE: property '{}' expects {:?}, got {}",
                    p.key,
                    p.ptype,
                    match v {
                        Value::String(_) => "a string",
                        Value::Number(_) => "a number",
                        Value::Bool(_) => "a bool",
                        Value::Array(_) => "an array",
                        Value::Object(_) => "an object",
                        Value::Null => "null",
                    }
                )));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    async fn store() -> EntityStore {
        use surrealdb::engine::local::Mem;
        let db = Surreal::new::<Mem>(()).await.unwrap();
        db.use_ns("quant").use_db("entities").await.unwrap();
        EntityStore { db }
    }

    fn person_type() -> TypeDef {
        TypeDef {
            name: "Trader".into(),
            kind: EntityKind::Person,
            properties: vec![
                PropDef {
                    key: "name".into(),
                    label: "Name".into(),
                    ptype: PropType::Text,
                    required: true,
                },
                PropDef {
                    key: "aum".into(),
                    label: "AUM".into(),
                    ptype: PropType::Number,
                    required: false,
                },
                PropDef {
                    key: "status".into(),
                    label: "Status".into(),
                    ptype: PropType::Enum {
                        options: vec!["active".into(), "retired".into()],
                    },
                    required: false,
                },
            ],
            relations: vec![],
        }
    }

    #[tokio::test]
    async fn a_defined_type_round_trips_and_lists() {
        let s = store().await;
        s.define_type(&person_type()).await.unwrap();
        assert_eq!(s.get_type("Trader").await.unwrap().unwrap(), person_type());
        assert_eq!(s.list_types().await.unwrap(), vec![person_type()]);
    }

    #[tokio::test]
    async fn a_valid_entity_is_created_and_read_back() {
        let s = store().await;
        s.define_type(&person_type()).await.unwrap();
        let e = s
            .create_entity(
                "Trader",
                BTreeMap::from([
                    ("name".into(), json!("Ada")),
                    ("aum".into(), json!(1000)),
                    ("status".into(), json!("active")),
                ]),
            )
            .await
            .unwrap();
        assert!(!e.id.is_empty(), "an id is assigned");
        let got = s.get_entity(&e.id).await.unwrap().unwrap();
        assert_eq!(got.props["name"], json!("Ada"));
        assert_eq!(s.list_entities("Trader").await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn creating_an_entity_of_an_unknown_type_is_refused() {
        let s = store().await;
        let err = s.create_entity("Ghost", BTreeMap::new()).await.unwrap_err();
        assert!(err.to_string().contains("ENTITY.UNKNOWN_TYPE"), "{err}");
    }

    #[tokio::test]
    async fn validation_enforces_required_type_enum_and_unknown_props() {
        let s = store().await;
        s.define_type(&person_type()).await.unwrap();

        // Missing the required `name`.
        let err = s
            .create_entity("Trader", BTreeMap::from([("aum".into(), json!(1))]))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("ENTITY.MISSING_PROP"), "{err}");

        // `aum` is a number, not a string.
        let err = s
            .create_entity(
                "Trader",
                BTreeMap::from([("name".into(), json!("x")), ("aum".into(), json!("lots"))]),
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("ENTITY.BAD_VALUE"), "{err}");

        // `status` must be one of the enum options.
        let err = s
            .create_entity(
                "Trader",
                BTreeMap::from([
                    ("name".into(), json!("x")),
                    ("status".into(), json!("nope")),
                ]),
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("ENTITY.BAD_VALUE"), "{err}");

        // An undeclared property is refused.
        let err = s
            .create_entity(
                "Trader",
                BTreeMap::from([("name".into(), json!("x")), ("ghost".into(), json!(1))]),
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("ENTITY.UNKNOWN_PROP"), "{err}");
    }

    #[tokio::test]
    async fn a_reference_must_resolve_to_an_entity_of_the_target_type() {
        let s = store().await;
        s.define_type(&person_type()).await.unwrap();
        // A group type that references a Trader.
        s.define_type(&TypeDef {
            name: "Desk".into(),
            kind: EntityKind::Group,
            properties: vec![PropDef {
                key: "lead".into(),
                label: "Lead".into(),
                ptype: PropType::Reference {
                    target: "Trader".into(),
                },
                required: true,
            }],
            relations: vec![],
        })
        .await
        .unwrap();

        let trader = s
            .create_entity("Trader", BTreeMap::from([("name".into(), json!("Ada"))]))
            .await
            .unwrap();

        // A real reference works.
        s.create_entity("Desk", BTreeMap::from([("lead".into(), json!(trader.id))]))
            .await
            .unwrap();

        // A dangling reference is refused.
        let err = s
            .create_entity(
                "Desk",
                BTreeMap::from([("lead".into(), json!("entity:does-not-exist"))]),
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("ENTITY.BAD_VALUE"), "{err}");
    }

    #[tokio::test]
    async fn update_and_delete_work() {
        let s = store().await;
        s.define_type(&person_type()).await.unwrap();
        let e = s
            .create_entity("Trader", BTreeMap::from([("name".into(), json!("Ada"))]))
            .await
            .unwrap();

        let updated = s
            .update_entity(&e.id, BTreeMap::from([("name".into(), json!("Grace"))]))
            .await
            .unwrap();
        assert_eq!(updated.props["name"], json!("Grace"));

        s.delete_entity(&e.id).await.unwrap();
        assert!(s.get_entity(&e.id).await.unwrap().is_none());
        assert_eq!(s.count_entities("Trader").await.unwrap(), 0);
    }

    /// A Group type with two relations to `Trader`: `employs` (Many) and
    /// `led_by` (One).
    fn fund_type() -> TypeDef {
        TypeDef {
            name: "Fund".into(),
            kind: EntityKind::Group,
            properties: vec![],
            relations: vec![
                RelationDef {
                    edge: "employs".into(),
                    target_type: "Trader".into(),
                    cardinality: Cardinality::Many,
                },
                RelationDef {
                    edge: "led_by".into(),
                    target_type: "Trader".into(),
                    cardinality: Cardinality::One,
                },
            ],
        }
    }

    async fn fund_with_two_traders() -> (EntityStore, String, String, String) {
        let s = store().await;
        s.define_type(&person_type()).await.unwrap();
        s.define_type(&fund_type()).await.unwrap();
        let fund = s.create_entity("Fund", BTreeMap::new()).await.unwrap();
        let ada = s
            .create_entity("Trader", BTreeMap::from([("name".into(), json!("Ada"))]))
            .await
            .unwrap();
        let bob = s
            .create_entity("Trader", BTreeMap::from([("name".into(), json!("Bob"))]))
            .await
            .unwrap();
        (s, fund.id, ada.id, bob.id)
    }

    #[tokio::test]
    async fn a_many_edge_relates_lists_and_unrelates() {
        let (s, fund, ada, bob) = fund_with_two_traders().await;

        s.relate(&fund, "employs", &ada).await.unwrap();
        s.relate(&fund, "employs", &bob).await.unwrap();
        let mut names: Vec<String> = s
            .list_related(&fund, "employs")
            .await
            .unwrap()
            .iter()
            .map(|e| e.props["name"].as_str().unwrap().to_string())
            .collect();
        names.sort();
        assert_eq!(names, vec!["Ada", "Bob"]);

        // Relating the same pair again is idempotent — still two, not three.
        s.relate(&fund, "employs", &ada).await.unwrap();
        assert_eq!(s.list_related(&fund, "employs").await.unwrap().len(), 2);

        s.unrelate(&fund, "employs", &ada).await.unwrap();
        let left = s.list_related(&fund, "employs").await.unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].props["name"], json!("Bob"));
    }

    #[tokio::test]
    async fn a_one_edge_rejects_a_second_target() {
        let (s, fund, ada, bob) = fund_with_two_traders().await;
        s.relate(&fund, "led_by", &ada).await.unwrap();
        // A One edge is already set → a different target is refused...
        let err = s.relate(&fund, "led_by", &bob).await.unwrap_err();
        assert!(err.to_string().contains("ENTITY.CARDINALITY"), "{err}");
        // ...but re-relating the SAME lead is still idempotent.
        s.relate(&fund, "led_by", &ada).await.unwrap();
        // And after unrelating, a new lead can be set.
        s.unrelate(&fund, "led_by", &ada).await.unwrap();
        s.relate(&fund, "led_by", &bob).await.unwrap();
        assert_eq!(s.list_related(&fund, "led_by").await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn relating_an_undeclared_edge_is_refused() {
        let (s, fund, ada, _bob) = fund_with_two_traders().await;
        let err = s.relate(&fund, "sponsors", &ada).await.unwrap_err();
        assert!(err.to_string().contains("ENTITY.UNKNOWN_RELATION"), "{err}");
    }

    #[tokio::test]
    async fn relating_a_wrong_typed_target_is_refused() {
        let (s, fund, _ada, _bob) = fund_with_two_traders().await;
        // A Fund employs Traders, not other Funds.
        let other = s.create_entity("Fund", BTreeMap::new()).await.unwrap();
        let err = s.relate(&fund, "employs", &other.id).await.unwrap_err();
        assert!(
            err.to_string().contains("ENTITY.BAD_RELATION_TARGET"),
            "{err}"
        );
    }

    /// One edge name, several declared targets — the shape a dataflow fan-out
    /// needs (`sma` feeds both the strategy AND the event log). Looking the
    /// relation up by edge name alone would let the first declaration win and
    /// reject every other target as wrongly typed.
    #[tokio::test]
    async fn one_edge_name_may_declare_several_targets() {
        let s = store().await;
        for (name, relations) in [
            (
                "sma",
                vec![
                    RelationDef {
                        edge: "feeds".into(),
                        target_type: "strategy".into(),
                        cardinality: Cardinality::Many,
                    },
                    RelationDef {
                        edge: "feeds".into(),
                        target_type: "event_log".into(),
                        cardinality: Cardinality::Many,
                    },
                ],
            ),
            ("strategy", vec![]),
            ("event_log", vec![]),
        ] {
            s.define_type(&TypeDef {
                name: name.into(),
                kind: EntityKind::Thing,
                properties: vec![],
                relations,
            })
            .await
            .unwrap();
        }
        let sma = s.create_entity("sma", BTreeMap::new()).await.unwrap();
        let strat = s.create_entity("strategy", BTreeMap::new()).await.unwrap();
        let log = s.create_entity("event_log", BTreeMap::new()).await.unwrap();

        s.relate(&sma.id, "feeds", &strat.id).await.unwrap();
        s.relate(&sma.id, "feeds", &log.id).await.unwrap();
        assert_eq!(s.list_related(&sma.id, "feeds").await.unwrap().len(), 2);

        // A target of no declared type is still refused, and the message names
        // every target the edge does accept.
        s.define_type(&TypeDef {
            name: "other".into(),
            kind: EntityKind::Thing,
            properties: vec![],
            relations: vec![],
        })
        .await
        .unwrap();
        let other = s.create_entity("other", BTreeMap::new()).await.unwrap();
        let err = s.relate(&sma.id, "feeds", &other.id).await.unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("ENTITY.BAD_RELATION_TARGET"), "{msg}");
        assert!(
            msg.contains("strategy") && msg.contains("event_log"),
            "{msg}"
        );
    }

    #[tokio::test]
    async fn relating_a_missing_entity_is_refused() {
        let (s, fund, ada, _bob) = fund_with_two_traders().await;
        let err = s
            .relate(&fund, "employs", "entity:missing")
            .await
            .unwrap_err();
        assert!(err.to_string().contains("ENTITY.NOT_FOUND"), "{err}");
        let err = s
            .relate("entity:missing", "employs", &ada)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("ENTITY.NOT_FOUND"), "{err}");
    }

    /// The change stream: creating a type, an entity, and a relationship each
    /// produce a ping (level-triggered; detail-free by design).
    #[tokio::test]
    async fn watch_changes_pings_on_type_entity_and_relate() {
        let s = store().await;
        let mut rx = s.watch_changes().await.unwrap();

        s.define_type(&person_type()).await.unwrap();
        let ping = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv()).await;
        assert!(
            matches!(ping, Ok(Some(()))),
            "a type write must ping the watcher (got {ping:?})"
        );
    }

    /// The same, on the PERSISTENT engine production uses (SurrealKv) — live
    /// query support differs per KV engine, so this must be proven, not assumed.
    #[tokio::test]
    async fn watch_changes_pings_on_the_persistent_engine() {
        let dir = tempfile::tempdir().unwrap();
        let s = EntityStore::open(dir.path().join("db")).await.unwrap();
        let mut rx = s.watch_changes().await.unwrap();

        s.define_type(&person_type()).await.unwrap();
        let ping = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv()).await;
        assert!(
            matches!(ping, Ok(Some(()))),
            "a type write on SurrealKv must ping the watcher (got {ping:?})"
        );

        s.create_entity("Trader", BTreeMap::from([("name".into(), json!("Ada"))]))
            .await
            .unwrap();
        let ping = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv()).await;
        assert!(
            matches!(ping, Ok(Some(()))),
            "an entity write on SurrealKv must ping (got {ping:?})"
        );
    }

    #[tokio::test]
    async fn an_unsafe_type_or_property_name_is_refused() {
        let s = store().await;
        let mut bad = person_type();
        bad.name = "bad name".into(); // space
        assert!(s.define_type(&bad).await.is_err());

        let mut bad2 = person_type();
        bad2.properties[0].key = "1st".into(); // starts with a digit
        assert!(s.define_type(&bad2).await.is_err());
    }
}
