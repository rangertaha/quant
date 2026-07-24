//! The live watcher — a database write reshapes the running DAG.
//!
//! This closes the control loop: `EntityStore::watch_changes` pings on any
//! type/entity/relationship change; the watcher recomputes the **desired**
//! node spec ([`desired_nodes`]), diffs it against what it last applied,
//! builds fresh instances for every add/replace via the [`Registry`], and hands
//! the [`ChangeSet`] to the runtime's [`Mutator`] — which validates and swaps at
//! a batch boundary. Edit a config record; the running graph reshapes. No
//! restart.
//!
//! **Level-triggered**, like every proper reconciler: a ping carries no detail,
//! the store is re-read and diffed each round, so missed or coalesced pings
//! self-heal on the next one. A failed round (store error, bad config, rejected
//! wiring) is logged and skipped — the previous graph keeps running, and the
//! next change retries from scratch.
//!
//! Scope (deliberate): the watcher mutates **nodes**. Service-set changes (a
//! new feed source appearing in the DB) still require a restart — live service
//! reconcile needs supervisor add/remove and the drain discipline, which arrive
//! with the money-path stages.

use std::sync::Arc;

use tokio::sync::{mpsc, watch};

use crate::dataflow::node::Node;
use crate::dataflow::reconcile::{desired_nodes, DesiredNodes};
use crate::dataflow::registry::Registry;
use crate::dataflow::runtime::{MutateError, Mutator};
use crate::dataflow::spec::GraphSpec;
use crate::store::entity::EntityStore;

/// A handle onto a spawned watcher: `applied` tracks the spec of the graph as
/// last successfully applied, so callers can await **convergence** — partial
/// rounds (a burst of writes reconciled one ping at a time) are invisible to a
/// caller waiting for the full desired spec.
pub struct WatcherHandle {
    pub applied: watch::Receiver<GraphSpec>,
    task: tokio::task::JoinHandle<()>,
}

impl WatcherHandle {
    /// Wait until the watcher has applied exactly `desired`. Returns `false` if
    /// the watcher exited first.
    pub async fn wait_for_convergence(&mut self, desired: &GraphSpec) -> bool {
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
/// `current` must be the spec of the graph the runtime was STARTED with (the
/// initial reconcile) — the watcher diffs forward from there.
pub fn spawn_watcher(
    store: Arc<EntityStore>,
    registry: Arc<Registry>,
    mutator: Mutator,
    mut changes: mpsc::Receiver<()>,
    current: GraphSpec,
) -> WatcherHandle {
    let (applied_tx, applied) = watch::channel(current.clone());
    let task = tokio::spawn(async move {
        let mut current = current;
        while changes.recv().await.is_some() {
            // Coalesce a burst of pings into one reconcile round.
            while changes.try_recv().is_ok() {}

            let DesiredNodes { spec, configs } = match desired_nodes(&store, &registry).await {
                Ok(d) => d,
                Err(e) => {
                    tracing::warn!("watcher: reading desired state failed: {e}");
                    continue;
                }
            };
            let cs = GraphSpec::diff(&current, &spec);
            if cs.is_empty() {
                continue;
            }

            // Build fresh instances for every add/replace — fallible, and done
            // BEFORE the live graph is touched.
            let mut built: Vec<(String, Box<dyn Node>)> = Vec::new();
            let mut buildable = true;
            for ns in cs.add_nodes.iter().chain(cs.replace_nodes.iter()) {
                match configs.get(&ns.id) {
                    Some((type_name, ent)) => match registry.build_node(type_name, ent) {
                        Ok(node) => built.push((ns.id.clone(), node)),
                        Err(e) => {
                            tracing::warn!(id = %ns.id, "watcher: build failed: {e}");
                            buildable = false;
                            break;
                        }
                    },
                    None => {
                        tracing::warn!(id = %ns.id, "watcher: no config for node");
                        buildable = false;
                        break;
                    }
                }
            }
            if !buildable {
                continue; // previous graph keeps running; next change retries
            }

            match mutator.apply(cs, built).await {
                Ok(()) => {
                    current = spec;
                    let _ = applied_tx.send(current.clone());
                    tracing::info!("watcher: live DAG updated");
                }
                Err(MutateError::RuntimeGone) => {
                    tracing::info!("watcher: runtime gone — stopping");
                    return;
                }
                Err(MutateError::Build(e)) => {
                    tracing::warn!("watcher: mutation rejected, old graph kept: {e}");
                }
            }
        }
    });
    WatcherHandle { applied, task }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dataflow::event::{Event, Value};
    use crate::dataflow::node::Ports;
    use crate::dataflow::reconcile::{reconcile, FEEDS};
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
        let registry = Arc::new(Registry::with_builtins());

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
        let initial_spec = desired_nodes(&store, &registry).await.unwrap().spec;

        let gate = Arc::new(tokio::sync::Notify::new());
        let src = Gated {
            first: vec![tick(100, 1), tick(200, 2)],
            second: vec![tick(300, 3)],
            gate: gate.clone(),
        };
        let rt = Runtime::start(vec![("gated".into(), Box::new(src))], reconciled.graph);
        let mutator = rt.mutator();
        let changes = store.watch_changes().await.unwrap();
        let mut watcher = spawn_watcher(
            store.clone(),
            registry.clone(),
            mutator,
            changes,
            initial_spec,
        );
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
        let desired = desired_nodes(&store, &registry).await.unwrap().spec;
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
}
