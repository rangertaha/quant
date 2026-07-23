//! The runtime: services fan in, the graph runs, the EventLog accumulates.
//!
//! [`Runtime::start`] spawns every service under a [`Supervisor`]; their Events
//! fan into one channel. The drive loop drains the channel in batches, sorts
//! each batch by timestamp, and pushes it through the [`Graph`]. The returned
//! log is every Event that flowed: external inputs first, then what the nodes
//! emitted — the run's EventLog.
//!
//! **Determinism contract (stage B, deliberately narrow):** the EventLog is
//! reproducible for a **single source emitting timestamp-ordered Events** (a
//! replay of a recorded log — the case the tests pin). With two-plus concurrent
//! services, or a non-ts-sorted recording, batch boundaries and equal-timestamp
//! interleaving are scheduler-dependent: the per-batch sort cannot restore a
//! global order it never saw. That is exactly the *frontier merge*
//! (bounded-lateness watermark) the plan schedules with multi-feed concurrency —
//! not something a batch sort can stand in for. Until then, multi-service runs
//! are best-effort ordered.

use std::time::Duration;

use tokio::sync::{mpsc, oneshot};

use crate::dataflow::event::Event;
use crate::dataflow::graph::{BuildError, Graph};
use crate::dataflow::mutate::{apply_changeset, validate_only};
use crate::dataflow::node::Node;
use crate::dataflow::service::{Service, Supervisor};
use crate::dataflow::spec::ChangeSet;

/// One requested live mutation: the diff, the freshly built instances for every
/// add/replace, and where to send the verdict.
struct MutationRequest {
    cs: ChangeSet,
    built: Vec<(String, Box<dyn Node>)>,
    ack: oneshot::Sender<Result<(), BuildError>>,
}

/// Why a live mutation did not land.
#[derive(Debug, thiserror::Error)]
pub enum MutateError {
    /// The new wiring failed validation — the old graph is untouched.
    #[error(transparent)]
    Build(#[from] BuildError),
    /// The runtime has shut down; there is no live graph to mutate.
    #[error("MUTATE.RUNTIME_GONE: the runtime is no longer running")]
    RuntimeGone,
}

/// A handle for mutating the live DAG while it runs. Cheap to clone.
#[derive(Clone)]
pub struct Mutator {
    tx: mpsc::Sender<MutationRequest>,
}

impl Mutator {
    /// Apply a [`ChangeSet`] to the running graph, providing a fresh instance
    /// per added/replaced node. Resolves once the runtime has validated and —
    /// only if valid — swapped the graph at a batch boundary. On a build error
    /// the old graph is untouched and still running; [`MutateError::RuntimeGone`]
    /// means there is nothing left to mutate (a watcher should stop).
    pub async fn apply(
        &self,
        cs: ChangeSet,
        built: Vec<(String, Box<dyn Node>)>,
    ) -> Result<(), MutateError> {
        let (ack, done) = oneshot::channel();
        self.tx
            .send(MutationRequest { cs, built, ack })
            .await
            .map_err(|_| MutateError::RuntimeGone)?;
        match done.await {
            Ok(result) => result.map_err(MutateError::Build),
            Err(_) => Err(MutateError::RuntimeGone),
        }
    }
}

/// A running slice: services + graph, driven until the sources finish.
pub struct Runtime {
    supervisor: Supervisor,
    rx: mpsc::Receiver<Event>,
    graph: Option<Graph>,
    ctrl_tx: mpsc::Sender<MutationRequest>,
    ctrl_rx: mpsc::Receiver<MutationRequest>,
}

impl Runtime {
    /// Spawn `services` and stand the graph up. Nothing flows until
    /// [`run_to_completion`](Self::run_to_completion) drives it.
    pub fn start(services: Vec<(String, Box<dyn Service>)>, graph: Graph) -> Self {
        let (supervisor, rx) = Supervisor::start(services);
        let (ctrl_tx, ctrl_rx) = mpsc::channel(16);
        Runtime {
            supervisor,
            rx,
            graph: Some(graph),
            ctrl_tx,
            ctrl_rx,
        }
    }

    /// A handle for mutating the live DAG while it runs.
    pub fn mutator(&self) -> Mutator {
        Mutator {
            tx: self.ctrl_tx.clone(),
        }
    }

    /// `(id, finished)` for every service.
    pub fn statuses(&self) -> Vec<(&str, bool)> {
        self.supervisor.statuses()
    }

    /// Process pending mutation requests — called only at batch boundaries, so
    /// no Event is mid-flight across a swap. Validation runs against a Ports
    /// dry-run FIRST; only a validated ChangeSet dismantles the live graph, so
    /// surviving node state is never lost to a doomed attempt.
    fn apply_pending_mutations(&mut self) {
        while let Ok(req) = self.ctrl_rx.try_recv() {
            let graph = self.graph.as_ref().expect("graph present");
            let built_ports: Vec<_> = req
                .built
                .iter()
                .map(|(id, n)| (id.clone(), n.ports()))
                .collect();
            let verdict = validate_only(
                &graph.ids_and_ports(),
                &req.cs,
                &built_ports,
                &graph.edges_by_id(),
            );
            let result = match verdict {
                Err(e) => Err(e),
                Ok(()) => {
                    let old = self.graph.take().expect("graph present");
                    let (new_graph, res) = apply_changeset(old, &req.cs, req.built);
                    self.graph = Some(new_graph);
                    res
                }
            };
            // A dropped ack receiver just means the caller stopped waiting.
            let _ = req.ack.send(result);
        }
    }

    /// Drive the graph until every service has finished and the channel is
    /// drained, then shut down and return the EventLog — external inputs plus
    /// everything the nodes emitted, in flow order.
    ///
    /// Meant for finite sources (replay, tests). Long-running deployments will
    /// get a `run_until_shutdown` sibling when live feeds arrive.
    pub async fn run_to_completion(mut self) -> Vec<Event> {
        let mut log = Vec::new();
        loop {
            // Mutations apply between batches — never mid-flight.
            self.apply_pending_mutations();

            let mut batch = Vec::new();
            while let Ok(ev) = self.rx.try_recv() {
                batch.push(ev);
            }
            if batch.is_empty() {
                if self.supervisor.all_finished() {
                    // Final drain: a service may have pushed between the drain
                    // above and its exit.
                    while let Ok(ev) = self.rx.try_recv() {
                        batch.push(ev);
                    }
                    if batch.is_empty() {
                        break;
                    }
                } else {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                    continue;
                }
            }
            // Deterministic ordering inside the batch: by timestamp, stable —
            // equal timestamps keep arrival order.
            batch.sort_by_key(|e| e.ts);
            log.extend(batch.iter().cloned());
            log.extend(self.graph.as_mut().expect("graph present").run(batch));
        }
        self.supervisor.shutdown().await;
        log
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dataflow::builtin::{EventLogSink, ReplaySource, Sma};
    use crate::dataflow::event::Value;
    use crate::dataflow::graph::GraphBuilder;

    fn tick(px: i64, ts: i64) -> Event {
        Event::new("tick", ts).field("px", Value::Int(px))
    }

    /// The stage-B slice, wired in code: replay → sma → event-log sink.
    #[tokio::test]
    async fn the_no_money_slice_runs_end_to_end() {
        let replay = ReplaySource::new(vec![tick(100, 1), tick(200, 2), tick(300, 3)]);
        let sink = EventLogSink::new(&["sma"], None);
        let lines = sink.lines();

        let graph = GraphBuilder::new()
            .node("sma", Sma::new("tick", "sma", "px", 2))
            .node("log", sink)
            .edge("sma", "log")
            .build()
            .unwrap();

        let rt = Runtime::start(vec![("replay".into(), Box::new(replay))], graph);
        let log = rt.run_to_completion().await;

        // The sink saw exactly the two warm SMA values, as line protocol.
        assert_eq!(
            lines.lock().unwrap().as_slice(),
            ["sma sma=150i 2", "sma sma=250i 3"]
        );
        // The EventLog holds inputs + emitted: 3 ticks + 2 smas.
        assert_eq!(log.len(), 5);
        assert_eq!(log.iter().filter(|e| e.measurement == "tick").count(), 3);
        assert_eq!(log.iter().filter(|e| e.measurement == "sma").count(), 2);
    }

    /// A source that emits a first wave, waits for the test's signal, then
    /// emits a second — so a mutation can be applied strictly BETWEEN waves.
    struct Gated {
        first: Vec<Event>,
        second: Vec<Event>,
        gate: std::sync::Arc<tokio::sync::Notify>,
    }
    impl crate::dataflow::service::Service for Gated {
        fn ports(&self) -> crate::dataflow::node::Ports {
            crate::dataflow::node::Ports::new(&[], &["tick"])
        }
        fn spawn(
            self: Box<Self>,
            tx: tokio::sync::mpsc::Sender<Event>,
            _shutdown: tokio::sync::watch::Receiver<bool>,
        ) -> tokio::task::JoinHandle<()> {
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

    async fn wait_until(lines: &crate::dataflow::builtin::SharedLog, n: usize) {
        while lines.lock().unwrap().len() < n {
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
    }

    /// LIVE MUTATION: while the runtime is running, a ChangeSet adds a second
    /// pipeline (sma2 → sink2) — validated, applied at a batch boundary, no
    /// restart — and the next wave of ticks flows through BOTH pipelines.
    #[tokio::test]
    async fn a_changeset_mutates_the_dag_while_it_runs() {
        use crate::dataflow::spec::{ChangeSet, NodeSpec};

        let gate = std::sync::Arc::new(tokio::sync::Notify::new());
        let src = Gated {
            first: vec![tick(100, 1), tick(200, 2)],
            second: vec![tick(300, 3)],
            gate: gate.clone(),
        };

        let sink1 = EventLogSink::new(&["sma"], None);
        let lines1 = sink1.lines();
        let graph = GraphBuilder::new()
            .node("sma1", Sma::new("tick", "sma", "px", 1))
            .node("sink1", sink1)
            .edge("sma1", "sink1")
            .build()
            .unwrap();

        let rt = Runtime::start(vec![("gated".into(), Box::new(src))], graph);
        let mutator = rt.mutator();
        let done = tokio::spawn(rt.run_to_completion());

        // Wave 1 flows through the original pipeline.
        wait_until(&lines1, 2).await;

        // Mutate live: add sma2 (fed by external ticks) and its own sink.
        let sink2 = EventLogSink::new(&["sma2"], None);
        let lines2 = sink2.lines();
        let cs = ChangeSet {
            add_nodes: vec![
                NodeSpec {
                    id: "sma2".into(),
                    type_name: "sma".into(),
                    config_hash: 0,
                },
                NodeSpec {
                    id: "sink2".into(),
                    type_name: "event_log".into(),
                    config_hash: 0,
                },
            ],
            add_edges: vec![("sma2".into(), "sink2".into())],
            ..Default::default()
        };
        let built: Vec<(String, Box<dyn crate::dataflow::node::Node>)> = vec![
            ("sma2".into(), Box::new(Sma::new("tick", "sma2", "px", 1))),
            ("sink2".into(), Box::new(sink2)),
        ];
        mutator.apply(cs, built).await.unwrap();

        // Wave 2: both pipelines see it.
        gate.notify_one();
        let log = done.await.unwrap();

        assert_eq!(lines1.lock().unwrap().len(), 3, "old pipeline kept running");
        assert_eq!(
            lines2.lock().unwrap().as_slice(),
            ["sma2 sma=300i 3"],
            "the live-added pipeline processed the post-mutation wave"
        );
        assert_eq!(log.iter().filter(|e| e.measurement == "tick").count(), 3);
    }

    /// An INVALID mutation is refused with the old graph untouched — the
    /// running slice never pays for a doomed change.
    #[tokio::test]
    async fn an_invalid_mutation_is_refused_and_the_dag_keeps_running() {
        use crate::dataflow::spec::{ChangeSet, NodeSpec};

        let gate = std::sync::Arc::new(tokio::sync::Notify::new());
        let src = Gated {
            first: vec![tick(100, 1)],
            second: vec![tick(200, 2)],
            gate: gate.clone(),
        };
        let sink = EventLogSink::new(&["sma"], None);
        let lines = sink.lines();
        let graph = GraphBuilder::new()
            .node("sma1", Sma::new("tick", "sma", "px", 1))
            .node("sink1", sink)
            .edge("sma1", "sink1")
            .build()
            .unwrap();

        let rt = Runtime::start(vec![("gated".into(), Box::new(src))], graph);
        let mutator = rt.mutator();
        let done = tokio::spawn(rt.run_to_completion());
        wait_until(&lines, 1).await;

        // sma1 emits "sma"; the new node consumes "other" — a type mismatch.
        let cs = ChangeSet {
            add_nodes: vec![NodeSpec {
                id: "bad".into(),
                type_name: "sma".into(),
                config_hash: 0,
            }],
            add_edges: vec![("sma1".into(), "bad".into())],
            ..Default::default()
        };
        let built: Vec<(String, Box<dyn crate::dataflow::node::Node>)> =
            vec![("bad".into(), Box::new(Sma::new("other", "x", "px", 1)))];
        let err = mutator.apply(cs, built).await.unwrap_err();
        assert!(
            matches!(
                err,
                MutateError::Build(crate::dataflow::graph::BuildError::TypeMismatch { .. })
            ),
            "{err:?}"
        );

        // The untouched pipeline still processes wave 2 (state intact).
        gate.notify_one();
        done.await.unwrap();
        assert_eq!(lines.lock().unwrap().len(), 2, "old graph survived intact");
    }

    /// Determinism, within the stage-B contract: ONE source, ts-ordered
    /// recording → the same EventLog twice. (Multi-source determinism needs the
    /// frontier merge — see the module docs.)
    #[tokio::test]
    async fn a_replayed_run_is_deterministic() {
        let events = vec![tick(100, 1), tick(200, 2), tick(300, 3), tick(400, 4)];
        let mut logs = Vec::new();
        for _ in 0..2 {
            let sink = EventLogSink::new(&["sma"], None);
            let graph = GraphBuilder::new()
                .node("sma", Sma::new("tick", "sma", "px", 3))
                .node("log", sink)
                .edge("sma", "log")
                .build()
                .unwrap();
            let rt = Runtime::start(
                vec![(
                    "replay".into(),
                    Box::new(ReplaySource::new(events.clone())) as Box<dyn Service>,
                )],
                graph,
            );
            logs.push(rt.run_to_completion().await);
        }
        assert_eq!(logs[0], logs[1], "same recording → bit-identical EventLog");
    }
}
