//! The live watcher — a database write reshapes the running DAG.
//!
//! This closes the control loop: `EntityStore::watch_changes` pings on any
//! type/entity/relationship change; the watcher recomputes the **desired**
//! state ([`desired_state`] — nodes AND services), diffs it against what it
//! last applied, builds fresh instances via the [`Registry`], and applies
//! through the runtime's [`Mutator`]. Edit a config record; the running system
//! reshapes. No restart.
//!
//! **Level-triggered**, like every proper reconciler: a ping carries no detail,
//! the store is re-read and diffed each round, so missed or coalesced pings
//! self-heal on the next one. A failed round (store error, bad config, rejected
//! wiring) is logged and skipped — the previous graph keeps running, and the
//! next change retries from scratch.
//!
//! The watcher reconciles **both halves**: the node graph AND the service set,
//! in three phases per round — (1) service removals/replaced originals are
//! DRAINED and stopped, (2) the node ChangeSet applies, (3) service additions
//! and replacement instances spawn. Applied state advances per phase, so a
//! partial failure re-diffs cleanly on the next ping instead of double-applying.

use std::sync::Arc;

use tokio::sync::{mpsc, watch};

use crate::dataflow::reconcile::{desired_state, DesiredState};
use crate::dataflow::registry::Registry;
use crate::dataflow::runtime::{MutateError, Mutator};
use crate::dataflow::spec::{diff_ids, GraphSpec, NodeSpec};
use crate::store::entity::EntityStore;

/// Build one instance per spec from its config record — `None` if ANY build
/// fails (the round is skipped; the previous state keeps running and the next
/// level-triggered ping retries from scratch).
fn build_all<'a, T>(
    specs: impl Iterator<Item = &'a NodeSpec>,
    configs: &std::collections::HashMap<String, (String, crate::store::entity::Entity)>,
    build: impl Fn(
        &str,
        &crate::store::entity::Entity,
    ) -> Result<T, crate::dataflow::registry::FactoryError>,
    what: &str,
) -> Option<Vec<(String, T)>> {
    let mut out = Vec::new();
    let mut ok = true;
    for spec in specs {
        match configs.get(&spec.id) {
            Some((type_name, ent)) => match build(type_name, ent) {
                Ok(instance) => out.push((spec.id.clone(), instance)),
                Err(e) => {
                    tracing::warn!(id = %spec.id, "watcher: {what} build failed: {e}");
                    ok = false;
                }
            },
            None => {
                tracing::warn!(id = %spec.id, "watcher: no config for {what}");
                ok = false;
            }
        }
    }
    ok.then_some(out)
}

/// What the watcher believes is currently running — nodes and services.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AppliedState {
    pub nodes: GraphSpec,
    pub services: Vec<NodeSpec>,
}

/// A handle onto a spawned watcher: `applied` tracks the state as last
/// successfully applied, so callers can await **convergence** — partial rounds
/// (a burst of writes reconciled one ping at a time) are invisible to a caller
/// waiting for the full desired state.
pub struct WatcherHandle {
    pub applied: watch::Receiver<AppliedState>,
    task: tokio::task::JoinHandle<()>,
}

impl WatcherHandle {
    /// Wait until the watcher has applied exactly `desired`. Returns `false` if
    /// the watcher exited first.
    pub async fn wait_for_convergence(&mut self, desired: &AppliedState) -> bool {
        loop {
            if *self.applied.borrow() == *desired {
                return true;
            }
            if self.applied.changed().await.is_err() {
                return false; // watcher gone
            }
        }
    }

    /// Stop the watcher task.
    pub fn abort(self) {
        self.task.abort();
    }
}

/// Spawn the watcher: `changes` pings (from [`EntityStore::watch_changes`])
/// drive re-reads of desired state; diffs are applied through `mutator`.
///
/// `current` must be the state the runtime was STARTED with (the initial
/// reconcile) — the watcher diffs forward from there.
pub fn spawn_watcher(
    store: Arc<EntityStore>,
    registry: Arc<Registry>,
    mutator: Mutator,
    mut changes: mpsc::Receiver<()>,
    current: AppliedState,
) -> WatcherHandle {
    let (applied_tx, applied) = watch::channel(current.clone());
    let task = tokio::spawn(async move {
        let mut current = current;
        while changes.recv().await.is_some() {
            // Coalesce a burst of pings into one reconcile round.
            while changes.try_recv().is_ok() {}

            let desired = match desired_state(&store, &registry).await {
                Ok(d) => d,
                Err(e) => {
                    tracing::warn!("watcher: reading desired state failed: {e}");
                    continue;
                }
            };
            let DesiredState {
                nodes,
                services_spec,
                service_configs,
            } = desired;

            let (svc_add, svc_remove, svc_replace) = diff_ids(&current.services, &services_spec);
            let cs = GraphSpec::diff(&current.nodes, &nodes.spec);
            if cs.is_empty()
                && svc_add.is_empty()
                && svc_remove.is_empty()
                && svc_replace.is_empty()
            {
                continue;
            }

            // Build every fresh instance FIRST — fallible, and done before the
            // running system is touched at all.
            let built_nodes = build_all(
                cs.add_nodes.iter().chain(cs.replace_nodes.iter()),
                &nodes.configs,
                |t, e| registry.build_node(t, e),
                "node",
            );
            let built_services = build_all(
                svc_add.iter().chain(svc_replace.iter()),
                &service_configs,
                |t, e| registry.build_service(t, e),
                "service",
            );
            let (Some(built_nodes), Some(built_services)) = (built_nodes, built_services) else {
                continue; // previous state keeps running; next change retries
            };

            // Phase 1 — drain and stop removals + replaced originals.
            let mut to_stop: Vec<String> = svc_remove.clone();
            to_stop.extend(svc_replace.iter().map(|s| s.id.clone()));
            if !to_stop.is_empty() {
                match mutator.apply_services(Vec::new(), to_stop.clone()).await {
                    Ok(()) => {
                        current.services.retain(|s| !to_stop.contains(&s.id));
                        let _ = applied_tx.send(current.clone());
                    }
                    Err(MutateError::RuntimeGone) => return,
                    Err(e) => {
                        tracing::warn!("watcher: service removal failed: {e}");
                        continue;
                    }
                }
            }

            // Phase 2 — the node graph. A rejected node change must NOT skip
            // phase 3: a service replaced (stopped) in phase 1 would stay DOWN
            // indefinitely while an unrelated bad node edge kept failing. The
            // phases are independent; only the failing one is skipped.
            if !cs.is_empty() {
                match mutator.apply(cs, built_nodes).await {
                    Ok(()) => {
                        current.nodes = nodes.spec.clone();
                        let _ = applied_tx.send(current.clone());
                    }
                    Err(MutateError::RuntimeGone) => return,
                    Err(MutateError::Build(e)) => {
                        tracing::warn!("watcher: node mutation rejected, kept: {e}");
                    }
                }
            }

            // Phase 3 — spawn additions + replacement instances.
            if !built_services.is_empty() {
                match mutator.apply_services(built_services, Vec::new()).await {
                    Ok(()) => {
                        current.services = services_spec.clone();
                        let _ = applied_tx.send(current.clone());
                    }
                    Err(MutateError::RuntimeGone) => return,
                    Err(e) => {
                        tracing::warn!("watcher: service add failed: {e}");
                        continue;
                    }
                }
            }
            tracing::info!("watcher: live state updated");
        }
    });
    WatcherHandle { applied, task }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dataflow::event::{Event, Value};
    use crate::dataflow::node::Ports;
    use crate::dataflow::reconcile::{desired_state, reconcile, FEEDS};
    use crate::dataflow::runtime::Runtime;
    use crate::dataflow::service::Service;
    use crate::store::entity::{Cardinality, EntityKind, PropDef, PropType, RelationDef, TypeDef};
    use serde_json::json;
    use std::collections::BTreeMap;

    fn tick(px: i64, ts: i64) -> Event {
        Event::new("tick", ts).field("px", Value::Int(px))
    }

    /// A source gated by the test: first wave, wait, second wave.
    struct Gated {
        first: Vec<Event>,
        second: Vec<Event>,
        gate: Arc<tokio::sync::Notify>,
    }
    impl Service for Gated {
        fn ports(&self) -> Ports {
            Ports::new(&[], &["tick"])
        }
        fn spawn(
            self: Box<Self>,
            io: crate::dataflow::service::ServiceIo,
            _shutdown: watch::Receiver<bool>,
        ) -> tokio::task::JoinHandle<()> {
            let tx = io.emit;
            tokio::spawn(async move {
                for ev in self.first {
                    if tx.send(ev).await.is_err() {
                        return;
                    }
                }
                self.gate.notified().await;
                for ev in self.second {
                    if tx.send(ev).await.is_err() {
                        return;
                    }
                }
            })
        }
    }

    fn prop(key: &str, ptype: PropType) -> PropDef {
        PropDef {
            key: key.into(),
            label: key.into(),
            ptype,
            required: false,
        }
    }

    /// THE control loop, end to end: a runtime is RUNNING when a new sma+sink
    /// pair is written to the database; the live query pings the watcher, the
    /// watcher diffs and mutates, and the next wave of ticks flows through the
    /// pipeline that was added — purely by editing data.
    #[tokio::test]
    async fn a_database_write_reshapes_the_running_dag() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(
            EntityStore::open(dir.path().join("entities.db"))
                .await
                .unwrap(),
        );
        let registry = Arc::new(crate::plugins::dataflow::registry());

        // Schemas: sma (with input/output overrides) + sink. No services in the
        // DB — the test drives ticks through a gated source.
        for def in [
            TypeDef {
                name: "sma".into(),
                kind: EntityKind::Thing,
                properties: vec![
                    prop("window", PropType::Number),
                    prop("output", PropType::Text),
                    prop("enabled", PropType::Bool),
                ],
                relations: vec![RelationDef {
                    edge: FEEDS.into(),
                    target_type: "event_log".into(),
                    cardinality: Cardinality::Many,
                }],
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

        // Initial desired state: one sma → one file sink.
        let log1 = dir.path().join("one.lp");
        let sma1 = store
            .create_entity("sma", BTreeMap::from([("window".to_string(), json!(1))]))
            .await
            .unwrap();
        let sink1 = store
            .create_entity(
                "event_log",
                BTreeMap::from([
                    ("accepts".to_string(), json!("sma")),
                    ("path".to_string(), json!(log1.to_str().unwrap())),
                ]),
            )
            .await
            .unwrap();
        store.relate(&sma1.id, FEEDS, &sink1.id).await.unwrap();

        // Reconcile → runtime → watcher (subscribed BEFORE the later edits).
        let reconciled = reconcile(&store, &registry).await.unwrap();
        let initial = {
            let d = crate::dataflow::reconcile::desired_state(&store, &registry)
                .await
                .unwrap();
            AppliedState {
                nodes: d.nodes.spec,
                services: d.services_spec,
            }
        };

        let gate = Arc::new(tokio::sync::Notify::new());
        let src = Gated {
            first: vec![tick(100, 1), tick(200, 2)],
            second: vec![tick(300, 3)],
            gate: gate.clone(),
        };
        let rt = Runtime::start(vec![("gated".into(), Box::new(src))], reconciled.graph);
        let mutator = rt.mutator();
        let changes = store.watch_changes().await.unwrap();
        let mut watcher = spawn_watcher(store.clone(), registry.clone(), mutator, changes, initial);
        let done = tokio::spawn(rt.run_to_completion());

        // Wave 1: tick@1 flows (tick@2 is held at the frontier until the lane
        // advances or finishes).
        while std::fs::read_to_string(&log1)
            .map(|s| s.lines().count())
            .unwrap_or(0)
            < 1
        {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }

        // THE EDIT: write a second pipeline into the database. Nothing else.
        let log2 = dir.path().join("two.lp");
        let sma2 = store
            .create_entity(
                "sma",
                BTreeMap::from([
                    ("window".to_string(), json!(1)),
                    ("output".to_string(), json!("sma2")),
                ]),
            )
            .await
            .unwrap();
        let sink2 = store
            .create_entity(
                "event_log",
                BTreeMap::from([
                    ("accepts".to_string(), json!("sma2")),
                    ("path".to_string(), json!(log2.to_str().unwrap())),
                ]),
            )
            .await
            .unwrap();
        store.relate(&sma2.id, FEEDS, &sink2.id).await.unwrap();

        // The live query → watcher → mutator loop converges on its own. A burst
        // of writes may reconcile in partial rounds; convergence means the FULL
        // desired spec (both pipelines + the edge) has been applied.
        let desired = {
            let d = crate::dataflow::reconcile::desired_state(&store, &registry)
                .await
                .unwrap();
            AppliedState {
                nodes: d.nodes.spec,
                services: d.services_spec,
            }
        };
        let converged = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            watcher.wait_for_convergence(&desired),
        )
        .await;
        assert_eq!(converged, Ok(true), "watcher converged on the DB edit");

        // Wave 2: BOTH pipelines see it.
        gate.notify_one();
        done.await.unwrap();

        let one = std::fs::read_to_string(&log1).unwrap();
        assert_eq!(
            one.lines().count(),
            3,
            "original pipeline kept running through the mutation"
        );
        let two = std::fs::read_to_string(&log2).unwrap();
        assert_eq!(
            two, "sma2 sma=200i 2\nsma2 sma=300i 3\n",
            "the database-defined pipeline processed the post-edit wave"
        );
        watcher.abort();
    }

    /// Regression: a rejected NODE change must not starve the service phases —
    /// a service replaced (stopped) in phase 1 has to respawn in phase 3 even
    /// when phase 2 keeps failing, or it stays down for as long as the bad
    /// node edge exists.
    #[tokio::test]
    async fn a_replaced_service_respawns_despite_a_failing_node_change() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(
            EntityStore::open(dir.path().join("entities.db"))
                .await
                .unwrap(),
        );
        let registry = Arc::new(crate::plugins::dataflow::registry());

        for def in [
            TypeDef {
                name: "replay_source".into(),
                kind: EntityKind::Thing,
                properties: vec![
                    prop("events", PropType::Text),
                    prop("enabled", PropType::Bool),
                ],
                relations: vec![],
            },
            TypeDef {
                name: "sma".into(),
                kind: EntityKind::Thing,
                properties: vec![
                    prop("window", PropType::Number),
                    prop("output", PropType::Text),
                    prop("enabled", PropType::Bool),
                ],
                relations: vec![RelationDef {
                    edge: FEEDS.into(),
                    target_type: "event_log".into(),
                    cardinality: Cardinality::Many,
                }],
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
        let log_path = dir.path().join("events.lp");
        // Initial: replay service (recording A) + sma→sink pipeline.
        let first: Vec<Event> = vec![tick(100_000, 1), tick(200_000, 2)];
        let replay = store
            .create_entity(
                "replay_source",
                BTreeMap::from([(
                    "events".to_string(),
                    json!(serde_json::to_string(&first).unwrap()),
                )]),
            )
            .await
            .unwrap();
        let sma = store
            .create_entity("sma", BTreeMap::from([("window".to_string(), json!(1))]))
            .await
            .unwrap();
        let sink = store
            .create_entity(
                "event_log",
                BTreeMap::from([
                    ("accepts".to_string(), json!("sma")),
                    ("path".to_string(), json!(log_path.to_str().unwrap())),
                ]),
            )
            .await
            .unwrap();
        store.relate(&sma.id, FEEDS, &sink.id).await.unwrap();

        let reconciled = reconcile(&store, &registry).await.unwrap();
        let initial = {
            let d = desired_state(&store, &registry).await.unwrap();
            AppliedState {
                nodes: d.nodes.spec,
                services: d.services_spec,
            }
        };
        // A gated in-code driver keeps the stream open across the DB edits.
        let gate = Arc::new(tokio::sync::Notify::new());
        let mut services = reconciled.services;
        services.push((
            "gated".into(),
            Box::new(Gated {
                first: vec![tick(100_000, 1), tick(200_000, 2)],
                second: vec![tick(300_000, 4)],
                gate: gate.clone(),
            }) as Box<dyn crate::dataflow::service::Service>,
        ));
        let rt = Runtime::start(services, reconciled.graph);
        let mutator = rt.mutator();
        let changes = store.watch_changes().await.unwrap();
        let mut watcher = spawn_watcher(store.clone(), registry.clone(), mutator, changes, initial);
        let done = tokio::spawn(rt.run_to_completion());

        while std::fs::read_to_string(&log_path)
            .map(|s| s.lines().count())
            .unwrap_or(0)
            < 1
        {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }

        // ONE round: (a) REPLACE the replay recording, and (b) add a node whose
        // wiring cannot type-check (sma2 outputs "x", sink accepts "sma").
        let second: Vec<Event> = vec![tick(900_000, 3)];
        store
            .update_entity(
                &replay.id,
                BTreeMap::from([(
                    "events".to_string(),
                    json!(serde_json::to_string(&second).unwrap()),
                )]),
            )
            .await
            .unwrap();
        let sma2 = store
            .create_entity(
                "sma",
                BTreeMap::from([
                    ("window".to_string(), json!(1)),
                    ("output".to_string(), json!("x")),
                ]),
            )
            .await
            .unwrap();
        store.relate(&sma2.id, FEEDS, &sink.id).await.unwrap();

        // The NODE half will keep failing (type mismatch), so full convergence
        // never happens — but the SERVICE half must converge: phase 3 ran and
        // the replacement is up. Wait on exactly that.
        let desired_services = desired_state(&store, &registry)
            .await
            .unwrap()
            .services_spec;
        let served = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                if watcher.applied.borrow().services == desired_services {
                    return;
                }
                if watcher.applied.changed().await.is_err() {
                    panic!("watcher exited before the service phase converged");
                }
            }
        })
        .await;
        assert!(served.is_ok(), "service phase never converged");

        // Release the driver; the replacement's tick@3 flows once the gated
        // lane passes it, and drains fully at stream end.
        gate.notify_one();
        done.await.unwrap();
        let content = std::fs::read_to_string(&log_path).unwrap_or_default();
        assert!(
            content.contains("sma sma=900000i 3"),
            "the replaced service's recording flowed despite the failing node \
             change; log:\n{content}"
        );
        watcher.abort();
    }

    /// DB-driven SERVICE reconcile: a `replay_source` record written mid-run
    /// becomes a RUNNING source — joined at the released watermark, its events
    /// flowing through the graph — purely by editing data. No restart.
    #[tokio::test]
    async fn a_service_written_to_the_database_starts_running() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(
            EntityStore::open(dir.path().join("entities.db"))
                .await
                .unwrap(),
        );
        let registry = Arc::new(crate::plugins::dataflow::registry());

        // Schemas: the sma→sink pipeline (nodes) + the replay_source service.
        for def in [
            TypeDef {
                name: "replay_source".into(),
                kind: EntityKind::Thing,
                properties: vec![
                    prop("events", PropType::Text),
                    prop("enabled", PropType::Bool),
                ],
                relations: vec![],
            },
            TypeDef {
                name: "sma".into(),
                kind: EntityKind::Thing,
                properties: vec![
                    prop("window", PropType::Number),
                    prop("enabled", PropType::Bool),
                ],
                relations: vec![RelationDef {
                    edge: FEEDS.into(),
                    target_type: "event_log".into(),
                    cardinality: Cardinality::Many,
                }],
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
        let log_path = dir.path().join("events.lp");
        let sma = store
            .create_entity("sma", BTreeMap::from([("window".to_string(), json!(1))]))
            .await
            .unwrap();
        let sink = store
            .create_entity(
                "event_log",
                BTreeMap::from([
                    ("accepts".to_string(), json!("sma")),
                    ("path".to_string(), json!(log_path.to_str().unwrap())),
                ]),
            )
            .await
            .unwrap();
        store.relate(&sma.id, FEEDS, &sink.id).await.unwrap();

        // Runtime: the graph from the DB, plus an in-code Gated source that
        // keeps the stream open while we edit.
        let reconciled = reconcile(&store, &registry).await.unwrap();
        let initial = {
            let d = desired_state(&store, &registry).await.unwrap();
            AppliedState {
                nodes: d.nodes.spec,
                services: d.services_spec,
            }
        };
        let gate = Arc::new(tokio::sync::Notify::new());
        let src = Gated {
            first: vec![tick(100, 1), tick(200, 2)],
            second: vec![tick(300, 3)],
            gate: gate.clone(),
        };
        let rt = Runtime::start(vec![("gated".into(), Box::new(src))], reconciled.graph);
        let mutator = rt.mutator();
        let changes = store.watch_changes().await.unwrap();
        let mut watcher = spawn_watcher(store.clone(), registry.clone(), mutator, changes, initial);
        let done = tokio::spawn(rt.run_to_completion());

        while std::fs::read_to_string(&log_path)
            .map(|s| s.lines().count())
            .unwrap_or(0)
            < 1
        {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }

        // THE EDIT: a new SOURCE, as data. Its recording rides in the record.
        let late_ticks: Vec<Event> = vec![tick(900_000, 10), tick(950_000, 11)];
        store
            .create_entity(
                "replay_source",
                BTreeMap::from([(
                    "events".to_string(),
                    json!(serde_json::to_string(&late_ticks).unwrap()),
                )]),
            )
            .await
            .unwrap();

        let desired = {
            let d = desired_state(&store, &registry).await.unwrap();
            AppliedState {
                nodes: d.nodes.spec,
                services: d.services_spec,
            }
        };
        let converged = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            watcher.wait_for_convergence(&desired),
        )
        .await;
        assert_eq!(converged, Ok(true), "the service reconcile converged");

        gate.notify_one();
        done.await.unwrap();

        let lines = std::fs::read_to_string(&log_path).unwrap();
        assert!(
            lines.contains("sma sma=900000i 10") && lines.contains("sma sma=950000i 11"),
            "the database-defined SOURCE ran and its events flowed:\n{lines}"
        );
        watcher.abort();
    }
}
