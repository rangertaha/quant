//! Reconcile: the database is desired state; this builds the running slice.
//!
//! "The system loads whatever is in the database, if it's enabled." Plugin
//! schemas are [`TypeDef`](crate::store::entity::TypeDef) records in the entity
//! DB; each **enabled** config record ([`Entity`]) of a registered schema
//! becomes one plugin instance; the DAG's edges come from the records'
//! **relationships** (`RELATE` edges declared on the schema). The result is a
//! wired, type-checked [`Graph`] plus the services to drive it — ready for a
//! [`Runtime`](crate::dataflow::runtime::Runtime).
//!
//! Conventions (stage B):
//! - An `enabled` property of `false` disables a record; absent means enabled.
//! - The dependency edge is named `feeds`: `relate(a, "feeds", b)` wires a → b.
//! - Edges from *service* records are informational only — services are not
//!   graph nodes; their Events enter at whatever entry nodes accept the Types.
//!
//! This is the load-at-startup half of the control plane; the live half — a
//! database write mutating the RUNNING graph — is [`crate::dataflow::watcher`],
//! which diffs [`desired_nodes`] against what runs on every change ping.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{Hash, Hasher};

use crate::dataflow::graph::{BuildError, Graph, GraphBuilder};
use crate::dataflow::node::Node;
use crate::dataflow::registry::{FactoryError, Registry};
use crate::dataflow::service::Service;
use crate::dataflow::spec::{config_hash, GraphSpec, NodeSpec};
use crate::store::entity::{Entity, EntityStore};

/// The dependency edge name every plugin schema uses for wiring.
pub const FEEDS: &str = "feeds";

/// The one node type whose config `path` names a SOURCE file it compiles (a
/// `.rhai` script), so an on-disk edit must be detected as a change even when
/// the DB record is untouched. Must match the factory name in
/// [`crate::dataflow::registry`] (pinned by a test). Other `path`-bearing types
/// (e.g. `event_log`, whose `path` is a write target) are NOT reloaded.
const SCRIPT_NODE_TYPE: &str = "rhai_node";

/// Change-detection fingerprint for a node: its config props, PLUS — for a
/// script node — the current bytes of the `.rhai` file it compiles. Without the
/// file fold, editing the script on disk (the whole point of a scripted plugin)
/// would leave `config_hash` unchanged, so [`GraphSpec::diff`] would emit no
/// replace and the live graph would keep the stale compiled AST forever. An
/// unreadable path leaves the base hash (the build surfaces the load error; a
/// later fix that makes it readable changes the fingerprint → replace).
fn node_fingerprint(type_name: &str, props: &BTreeMap<String, serde_json::Value>) -> u64 {
    let base = config_hash(props);
    if type_name != SCRIPT_NODE_TYPE {
        return base;
    }
    let Some(path) = props.get("path").and_then(|v| v.as_str()) else {
        return base;
    };
    match std::fs::read(path) {
        Ok(bytes) => {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            base.hash(&mut h);
            bytes.hash(&mut h);
            h.finish()
        }
        Err(_) => base,
    }
}

/// Why the desired state would not reconcile into a runnable slice.
#[derive(Debug, thiserror::Error)]
pub enum ReconcileError {
    #[error("RECONCILE.STORE: {0}")]
    Store(String),
    #[error(transparent)]
    Factory(#[from] FactoryError),
    #[error(transparent)]
    Graph(#[from] BuildError),
    #[error(
        "RECONCILE.AMBIGUOUS_SCHEMA: '{0}' is registered as BOTH a node and a \
         service — the reconciler cannot know which to build"
    )]
    AmbiguousSchema(String),
}

/// The reconciled desired state: services to spawn and the wired graph.
pub struct Reconciled {
    pub services: Vec<(String, Box<dyn Service>)>,
    pub graph: Graph,
}

/// The node half of desired state, as data: the [`GraphSpec`] to diff against
/// what runs, plus each node's config record so add/replace instances can be
/// built. This is what the live watcher recomputes on every change ping.
pub struct DesiredNodes {
    pub spec: GraphSpec,
    /// id → (schema/type name, config record).
    pub configs: HashMap<String, (String, Entity)>,
}

/// Everything gathered from the store in one pass.
struct Gathered {
    /// (id, type_name, config record) per enabled service.
    services: Vec<(String, String, Entity)>,
    nodes: DesiredNodes,
}

/// Whether a config record is enabled (`enabled != false`; absent = enabled).
fn enabled(ent: &Entity) -> bool {
    ent.props
        .get("enabled")
        .and_then(|v| v.as_bool())
        .unwrap_or(true)
}

async fn gather(store: &EntityStore, registry: &Registry) -> Result<Gathered, ReconcileError> {
    let store_err = |e: crate::core::Error| ReconcileError::Store(e.to_string());

    let types = store.list_types().await.map_err(store_err)?;

    let mut services = Vec::new();
    let mut node_specs: Vec<NodeSpec> = Vec::new();
    let mut configs: HashMap<String, (String, Entity)> = HashMap::new();
    let mut node_ids: HashSet<String> = HashSet::new();
    // (from, to) — resolved after every node is known, so ordering of the type
    // list cannot drop an edge.
    let mut edges: Vec<(String, String)> = Vec::new();

    for def in &types {
        let is_node = registry.has_node(&def.name);
        let is_service = registry.has_service(&def.name);
        if !is_node && !is_service {
            continue; // not a plugin schema (profiles etc.) — none of ours
        }
        // A name in BOTH maps would silently lose its node half (the service
        // branch would win every entity) — refuse loudly instead.
        if is_node && is_service {
            return Err(ReconcileError::AmbiguousSchema(def.name.clone()));
        }
        for ent in store.list_entities(&def.name).await.map_err(store_err)? {
            if !enabled(&ent) {
                tracing::debug!(id = %ent.id, "reconcile: disabled, skipped");
                continue;
            }
            if is_service {
                services.push((ent.id.clone(), def.name.clone(), ent));
                // A service's outgoing `feeds` edges are informational: its
                // Events enter the graph by Type at the entry nodes.
                continue;
            }
            node_ids.insert(ent.id.clone());
            node_specs.push(NodeSpec {
                id: ent.id.clone(),
                type_name: def.name.clone(),
                config_hash: node_fingerprint(&def.name, &ent.props),
            });
            for rel in def.relations.iter().filter(|r| r.edge == FEEDS) {
                for target in store
                    .list_related(&ent.id, &rel.edge)
                    .await
                    .map_err(store_err)?
                {
                    edges.push((ent.id.clone(), target.id));
                }
            }
            configs.insert(ent.id.clone(), (def.name.clone(), ent));
        }
    }

    // An edge to a non-node (a service, a profile) is not wiring. Sort for a
    // deterministic spec (diffing depends on set semantics, not order, but a
    // stable spec makes logs and tests sane).
    let mut edges: Vec<(String, String)> = edges
        .into_iter()
        .filter(|(_, to)| node_ids.contains(to))
        .collect();
    edges.sort();
    edges.dedup();
    node_specs.sort_by(|a, b| a.id.cmp(&b.id));

    Ok(Gathered {
        services,
        nodes: DesiredNodes {
            spec: GraphSpec {
                nodes: node_specs,
                edges,
            },
            configs,
        },
    })
}

/// The node half of desired state — what the live watcher diffs against.
pub async fn desired_nodes(
    store: &EntityStore,
    registry: &Registry,
) -> Result<DesiredNodes, ReconcileError> {
    Ok(gather(store, registry).await?.nodes)
}

/// The FULL desired state: nodes and services, each as a diffable spec plus the
/// config records needed to build instances.
pub struct DesiredState {
    pub nodes: DesiredNodes,
    /// The service half, diffable with [`crate::dataflow::spec::diff_ids`].
    pub services_spec: Vec<NodeSpec>,
    /// id → (schema/type name, config record) per enabled service.
    pub service_configs: HashMap<String, (String, Entity)>,
}

/// Everything the watcher needs to reconcile both halves.
pub async fn desired_state(
    store: &EntityStore,
    registry: &Registry,
) -> Result<DesiredState, ReconcileError> {
    let gathered = gather(store, registry).await?;
    let mut services_spec: Vec<NodeSpec> = gathered
        .services
        .iter()
        .map(|(id, type_name, ent)| NodeSpec {
            id: id.clone(),
            type_name: type_name.clone(),
            config_hash: config_hash(&ent.props),
        })
        .collect();
    services_spec.sort_by(|a, b| a.id.cmp(&b.id));
    let service_configs = gathered
        .services
        .into_iter()
        .map(|(id, type_name, ent)| (id, (type_name, ent)))
        .collect();
    Ok(DesiredState {
        nodes: gathered.nodes,
        services_spec,
        service_configs,
    })
}

/// Build every enabled plugin instance and the graph between them.
pub async fn reconcile(
    store: &EntityStore,
    registry: &Registry,
) -> Result<Reconciled, ReconcileError> {
    let gathered = gather(store, registry).await?;

    let mut services: Vec<(String, Box<dyn Service>)> = Vec::new();
    for (id, type_name, ent) in &gathered.services {
        services.push((id.clone(), registry.build_service(type_name, ent)?));
    }

    let mut builder = GraphBuilder::new();
    for spec in &gathered.nodes.spec.nodes {
        let (type_name, ent) = &gathered.nodes.configs[&spec.id];
        let node: Box<dyn Node> = registry.build_node(type_name, ent)?;
        builder = builder.node(spec.id.clone(), node);
    }
    for (from, to) in &gathered.nodes.spec.edges {
        builder = builder.edge(from.clone(), to.clone());
    }

    Ok(Reconciled {
        services,
        graph: builder.build()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dataflow::event::{Event, Value};
    use crate::dataflow::runtime::Runtime;
    use crate::store::entity::{Cardinality, EntityKind, PropDef, PropType, RelationDef, TypeDef};
    use serde_json::json;
    use std::collections::BTreeMap;

    fn prop(key: &str, ptype: PropType) -> PropDef {
        PropDef {
            key: key.into(),
            label: key.into(),
            ptype,
            required: false,
        }
    }

    #[test]
    fn node_fingerprint_folds_the_script_file_for_rhai_nodes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("strat.rhai");
        std::fs::write(&path, b"fn on(ev) { }").unwrap();
        let mut props = BTreeMap::new();
        props.insert("path".to_string(), json!(path.to_str().unwrap()));
        props.insert("inputs".to_string(), json!("tick"));
        props.insert("outputs".to_string(), json!("sma"));

        let h1 = node_fingerprint(SCRIPT_NODE_TYPE, &props);
        // Editing the .rhai on disk — WITHOUT touching props — changes the
        // fingerprint, so the live watcher replaces the stale compiled AST.
        std::fs::write(&path, b"fn on(ev) { emit(ev) }").unwrap();
        let h2 = node_fingerprint(SCRIPT_NODE_TYPE, &props);
        assert_ne!(h1, h2, "a script-file edit is detected as a change");
        assert_eq!(
            h2,
            node_fingerprint(SCRIPT_NODE_TYPE, &props),
            "stable when unchanged"
        );

        // A non-script node with the same props ignores the file (its `path` is
        // a WRITE target, not a source) — hashed by props alone.
        assert_eq!(
            node_fingerprint("event_log", &props),
            config_hash(&props),
            "non-script nodes hash by props only"
        );
    }

    #[test]
    fn script_node_type_name_matches_the_registry() {
        // Pins the fingerprint special-case to the actual factory name: if the
        // `rhai_node` factory is renamed, this fails so the const is updated.
        assert!(
            crate::plugins::dataflow::registry().has_node(SCRIPT_NODE_TYPE),
            "registry registers the script-node factory under SCRIPT_NODE_TYPE"
        );
    }

    fn feeds(target: &str) -> RelationDef {
        RelationDef {
            edge: FEEDS.into(),
            target_type: target.into(),
            cardinality: Cardinality::Many,
        }
    }

    /// Seed the entity DB with the whole no-money slice as DATA: three plugin
    /// schemas, three enabled configs, and the wiring relationships.
    async fn seed(store: &EntityStore, sink_accepts: &str, log_path: &str) -> (String, String) {
        // Schemas — what each plugin "publishes".
        for def in [
            TypeDef {
                name: "replay_source".into(),
                kind: EntityKind::Thing,
                properties: vec![
                    prop("events", PropType::Text),
                    prop("enabled", PropType::Bool),
                ],
                relations: vec![feeds("sma")],
            },
            TypeDef {
                name: "sma".into(),
                kind: EntityKind::Thing,
                properties: vec![
                    prop("window", PropType::Number),
                    prop("enabled", PropType::Bool),
                ],
                relations: vec![feeds("event_log")],
            },
            TypeDef {
                name: "event_log".into(),
                kind: EntityKind::Thing,
                properties: vec![
                    prop("accepts", PropType::Text),
                    prop("path", PropType::Text),
                    prop("enabled", PropType::Bool),
                ],
                relations: vec![],
            },
        ] {
            store.define_type(&def).await.unwrap();
        }

        // Configs — a recording, a window-2 SMA, a file sink.
        let ticks: Vec<Event> = (1..=3)
            .map(|i| Event::new("tick", i).field("px", Value::Int(i * 100)))
            .collect();
        let replay = store
            .create_entity(
                "replay_source",
                BTreeMap::from([(
                    "events".to_string(),
                    json!(serde_json::to_string(&ticks).unwrap()),
                )]),
            )
            .await
            .unwrap();
        let sma = store
            .create_entity("sma", BTreeMap::from([("window".to_string(), json!(2))]))
            .await
            .unwrap();
        let sink = store
            .create_entity(
                "event_log",
                BTreeMap::from([
                    ("accepts".to_string(), json!(sink_accepts)),
                    ("path".to_string(), json!(log_path)),
                ]),
            )
            .await
            .unwrap();

        // The wiring, as relationships.
        store.relate(&replay.id, FEEDS, &sma.id).await.unwrap();
        store.relate(&sma.id, FEEDS, &sink.id).await.unwrap();
        (sma.id, sink.id)
    }

    /// The stage-B proof: the whole slice — plugins, configs, wiring — lives in
    /// the database, and reconcile + run produces the expected EventLog file.
    #[tokio::test]
    async fn the_slice_reconciles_from_the_database_and_runs() {
        let dir = tempfile::tempdir().unwrap();
        let store = EntityStore::open(dir.path().join("entities.db"))
            .await
            .unwrap();
        let log_path = dir.path().join("events.lp");
        seed(&store, "sma", log_path.to_str().unwrap()).await;

        let reconciled = reconcile(&store, &crate::plugins::dataflow::registry())
            .await
            .unwrap();
        assert_eq!(reconciled.services.len(), 1, "one replay service");
        assert_eq!(reconciled.graph.len(), 2, "sma + sink nodes");

        let log = Runtime::start(reconciled.services, reconciled.graph)
            .run_to_completion()
            .await;
        let flow = log
            .iter()
            .filter(|e| e.measurement != "node_metrics")
            .count();
        assert_eq!(flow, 5, "3 ticks in + 2 smas emitted");

        // The EventLog file holds the two warm SMA values, as line protocol.
        let file = std::fs::read_to_string(&log_path).unwrap();
        assert_eq!(file, "sma sma=150i 2\nsma sma=250i 3\n");
    }

    /// "…if it's enabled": a disabled config must not become an instance.
    #[tokio::test]
    async fn a_disabled_config_is_not_loaded() {
        let dir = tempfile::tempdir().unwrap();
        let store = EntityStore::open(dir.path().join("entities.db"))
            .await
            .unwrap();
        let log_path = dir.path().join("events.lp");
        let (sma_id, _) = seed(&store, "sma", log_path.to_str().unwrap()).await;

        // Disable the SMA; the graph should reconcile to just the sink.
        store
            .update_entity(
                &sma_id,
                BTreeMap::from([
                    ("window".to_string(), json!(2)),
                    ("enabled".to_string(), json!(false)),
                ]),
            )
            .await
            .unwrap();

        let reconciled = reconcile(&store, &crate::plugins::dataflow::registry())
            .await
            .unwrap();
        assert_eq!(reconciled.graph.len(), 1, "only the sink remains");
    }

    /// Regression: a schema registered as BOTH node and service silently lost
    /// its node half (the service branch won every entity). Now a hard error.
    #[tokio::test]
    async fn a_dual_registered_schema_is_refused() {
        use crate::dataflow::builtin::ReplaySource;
        use crate::plugins::dataflow::indicator::Sma;
        let dir = tempfile::tempdir().unwrap();
        let store = EntityStore::open(dir.path().join("entities.db"))
            .await
            .unwrap();
        store
            .define_type(&TypeDef {
                name: "both".into(),
                kind: EntityKind::Thing,
                properties: vec![prop("enabled", PropType::Bool)],
                relations: vec![],
            })
            .await
            .unwrap();
        store
            .create_entity("both", std::collections::BTreeMap::new())
            .await
            .unwrap();

        let mut registry = crate::dataflow::registry::Registry::new();
        registry.register_node("both", |_| Ok(Box::new(Sma::new("tick", "sma", "px", 1))));
        registry.register_service("both", |_| Ok(Box::new(ReplaySource::new(vec![]))));

        let err = desired_nodes(&store, &registry)
            .await
            .err()
            .expect("ambiguous schema must be refused");
        assert!(
            matches!(err, ReconcileError::AmbiguousSchema(_)),
            "got {err:?}"
        );
    }

    /// The type-check holds for database-defined wiring too: a sink that only
    /// accepts "tick" cannot be fed by an SMA that emits "sma".
    #[tokio::test]
    async fn a_mismatched_database_wiring_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let store = EntityStore::open(dir.path().join("entities.db"))
            .await
            .unwrap();
        let log_path = dir.path().join("events.lp");
        seed(&store, "tick", log_path.to_str().unwrap()).await;

        let err = reconcile(&store, &crate::plugins::dataflow::registry())
            .await
            .err()
            .expect("mismatched wiring must fail");
        assert!(
            matches!(err, ReconcileError::Graph(BuildError::TypeMismatch { .. })),
            "got {err:?}"
        );
    }
}
