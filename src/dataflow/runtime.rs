//! The runtime: services fan in through the frontier, the graph runs, the
//! EventLog accumulates.
//!
//! [`Runtime::start`] spawns every service under a [`Supervisor`], each on its
//! own lane; the [`FrontierMerge`] releases one timestamp tier at a time, and
//! each tier drives the [`Graph`]. The returned log is every Event that flowed:
//! the tier's inputs, then what the nodes emitted — the run's EventLog.
//!
//! **Determinism contract:** the EventLog is reproducible for ANY set of
//! sources, each emitting timestamp-non-decreasing Events — the frontier holds
//! every tier until no lane can still produce it, and ties break by lane order,
//! so scheduler timing cannot change what a round contains (see
//! [`FrontierMerge`]). The cost: an event releases only once every lane has
//! moved strictly past its timestamp, so a stream's final tier waits for the
//! lane to advance or finish — replay/finite sources drain naturally; live
//! feeds will add bounded-lateness heartbeats when they land.

use std::time::Duration;

use tokio::sync::{mpsc, oneshot, watch};

use crate::dataflow::event::Event;
use crate::dataflow::frontier::FrontierMerge;
use crate::dataflow::graph::{BuildError, Graph};
use crate::dataflow::mutate::{apply_changeset, validate_only};
use crate::dataflow::node::Node;
use crate::dataflow::service::{IoBridge, Service, Supervisor};
use crate::dataflow::spec::ChangeSet;

/// One requested live mutation: the diff, the freshly built instances for every
/// add/replace, and where to send the verdict.
struct MutationRequest {
    cs: ChangeSet,
    built: Vec<(String, Box<dyn Node>)>,
    ack: oneshot::Sender<Result<(), BuildError>>,
}

/// A control request: mutate the graph, or the service set.
enum Request {
    Graph(MutationRequest),
    Services {
        /// Freshly built services to spawn (adds + replacement instances).
        add: Vec<(String, Box<dyn Service>)>,
        /// Ids to DRAIN and stop first (removals + replaced originals).
        remove: Vec<String>,
        ack: oneshot::Sender<()>,
    },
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
    tx: mpsc::Sender<Request>,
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
            .send(Request::Graph(MutationRequest { cs, built, ack }))
            .await
            .map_err(|_| MutateError::RuntimeGone)?;
        match done.await {
            Ok(result) => result.map_err(MutateError::Build),
            Err(_) => Err(MutateError::RuntimeGone),
        }
    }

    /// Mutate the SERVICE set live: `remove` ids are DRAINED and stopped first
    /// (drain-before-swap — an input-consuming service processes what it holds
    /// before its task ends), then `add` instances spawn — a source joins the
    /// frontier at the released watermark, an IO service joins the bridge.
    pub async fn apply_services(
        &self,
        add: Vec<(String, Box<dyn Service>)>,
        remove: Vec<String>,
    ) -> Result<(), MutateError> {
        let (ack, done) = oneshot::channel();
        self.tx
            .send(Request::Services { add, remove, ack })
            .await
            .map_err(|_| MutateError::RuntimeGone)?;
        done.await.map_err(|_| MutateError::RuntimeGone)
    }
}

/// A re-entry cascade longer than this within one tier is a wiring bug (an
/// echo loop), not a workload — the pending events are dropped with a warning.
const REENTRY_CASCADE_CAP: u32 = 16;

/// How many buffered frontier tiers a shutdown will flush before giving up. A
/// bound, not a budget: shutdown must finish, and an unbounded flush over a deep
/// backlog would turn "stop" into "wait indefinitely". Truncation is logged, so
/// it is never a silent loss.
const FLUSH_TIER_CAP: u32 = 100_000;

/// A running slice: services + graph, driven until the sources finish.
pub struct Runtime {
    supervisor: Supervisor,
    merge: FrontierMerge,
    graph: Option<Graph>,
    ctrl_tx: mpsc::Sender<Request>,
    ctrl_rx: mpsc::Receiver<Request>,
    /// Measurements that RE-ENTER the stream: emitted Events of these Types are
    /// fed back as external inputs on the next round. This is how the loop
    /// closes without a graph cycle — a broker emits `fill`, the fill re-enters,
    /// and the risk gate (whose Ports accept `fill`) receives it. A re-entry
    /// consumer should be reached by Ports, NOT also by an edge from the
    /// emitter, or it would receive the event twice.
    reentry: Vec<String>,
    pending: Vec<Event>,
    cascade: u32,
    /// IO services (brokers): their emissions come back frontier-exempt, and
    /// they receive every flowing Event their Ports accept.
    bridge: IoBridge,
    /// Emissions from IO services awaiting a round — logged as inputs, since
    /// they never passed through a lane or the graph.
    pending_external: Vec<Event>,
}

impl Runtime {
    /// Spawn `services` and stand the graph up. Nothing flows until
    /// [`run_to_completion`](Self::run_to_completion) drives it. `fill` re-enters
    /// by default — see [`with_reentry`](Self::with_reentry).
    pub fn start(services: Vec<(String, Box<dyn Service>)>, graph: Graph) -> Self {
        let (supervisor, lanes, bridge) = Supervisor::start(services);
        let (ctrl_tx, ctrl_rx) = mpsc::channel(16);
        Runtime {
            supervisor,
            merge: FrontierMerge::new(lanes),
            graph: Some(graph),
            ctrl_tx,
            ctrl_rx,
            reentry: vec!["fill".to_string()],
            pending: Vec::new(),
            cascade: 0,
            bridge,
            pending_external: Vec::new(),
        }
    }

    /// Forward every flowing Event to the IO services whose Ports accept it.
    /// `try_send`: a service that cannot keep up loses events with a warning —
    /// backpressure must not stall the market-data loop. (The gated broker
    /// signs locally and keeps up; a real sender must size its buffer.)
    fn forward_to_services(&mut self, events: &[Event]) {
        for ev in events {
            for (id, ports, tx) in &self.bridge.inputs {
                if ports.accepts(&ev.measurement) {
                    if let Err(e) = tx.try_send(ev.clone()) {
                        tracing::warn!(
                            service = %id,
                            "RUNTIME.SERVICE_BACKPRESSURE: dropped: {e}"
                        );
                    }
                }
            }
        }
    }

    /// One round through the graph: log fresh inputs (re-entry rounds were
    /// logged at emission), run, queue re-entering emissions, log what came
    /// out. `forward` sends fresh inputs and emissions to IO services — false
    /// post-shutdown, when every service has exited. Re-entry rounds are never
    /// re-forwarded: they were forwarded when the graph emitted them, and a
    /// second delivery would double-count every fill.
    fn run_round(
        &mut self,
        round: Vec<Event>,
        already_logged: bool,
        forward: bool,
        log: &mut Vec<Event>,
    ) {
        if !already_logged {
            log.extend(round.iter().cloned());
            if forward {
                self.forward_to_services(&round);
            }
        }
        let emitted = self.graph.as_mut().expect("graph present").run(round);
        for ev in &emitted {
            if self.reentry.contains(&ev.measurement) {
                self.pending.push(ev.clone());
            }
        }
        if forward {
            self.forward_to_services(&emitted);
        }
        log.extend(emitted);
    }

    /// Replace the set of re-entering measurements.
    pub fn with_reentry(mut self, types: &[&str]) -> Self {
        self.reentry = types.iter().map(|s| s.to_string()).collect();
        self
    }

    /// Opt in to the frontier's bounded-lateness heartbeat — for LIVE feeds
    /// only (a stalled venue must not stall the stream); replay stays strict.
    pub fn with_lateness(mut self, bound: std::time::Duration) -> Self {
        self.merge.set_lateness(bound);
        self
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

    /// Process pending mutation requests — called only at round boundaries, so
    /// no Event is mid-flight across a swap. Graph changes validate against a
    /// Ports dry-run FIRST; service removals DRAIN before anything is spawned.
    async fn apply_pending_mutations(&mut self) {
        while let Ok(req) = self.ctrl_rx.try_recv() {
            match req {
                Request::Graph(req) => {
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
                    // A dropped ack receiver means the caller stopped waiting.
                    let _ = req.ack.send(result);
                }
                Request::Services { add, remove, ack } => {
                    // DRAIN first: each removed service processes what it holds
                    // (biased select) before its task ends; then retire its
                    // lane/bridge entry. Only then do replacements spawn.
                    for id in &remove {
                        if self.supervisor.stop_one(id).await {
                            self.merge.remove_lane(id);
                            self.bridge.inputs.retain(|(iid, _, _)| iid != id);
                        } else {
                            tracing::warn!(id, "RUNTIME.UNKNOWN_SERVICE: remove skipped");
                        }
                    }
                    // Capture anything the drained services emitted on the way
                    // out, so it is processed as a round, not lost.
                    while let Ok(ev) = self.bridge.emissions.try_recv() {
                        self.pending_external.push(ev);
                    }
                    for (id, svc) in add {
                        // A duplicate id would orphan the original (stop_one
                        // stops the FIRST match; remove_lane retires ALL) —
                        // refuse it rather than corrupt the running set.
                        if self.supervisor.has(&id) {
                            tracing::warn!(id, "RUNTIME.DUPLICATE_SERVICE: add skipped");
                            continue;
                        }
                        let emissions_tx = self.bridge.emissions_tx.clone();
                        match self.supervisor.spawn_one(id.clone(), svc, emissions_tx) {
                            crate::dataflow::service::Spawned::Source(rx) => {
                                self.merge.add_lane(id, rx);
                            }
                            crate::dataflow::service::Spawned::Io(ports, in_tx) => {
                                self.bridge.inputs.push((id, ports, in_tx));
                            }
                        }
                    }
                    let _ = ack.send(());
                }
            }
        }
    }

    /// Drive the graph until every service has finished and the channel is
    /// drained, then shut down and return the EventLog — external inputs plus
    /// everything the nodes emitted, in flow order.
    ///
    /// For FINITE sources (replay, tests): a source that never ends — a live
    /// feed, or a stalled one — never satisfies the exit condition, so a
    /// long-running deployment wants [`run_until_shutdown`](Self::run_until_shutdown)
    /// instead.
    pub async fn run_to_completion(self) -> Vec<Event> {
        self.run_until(None).await
    }

    /// Drive the graph until every service finishes **or** `stop` goes true,
    /// whichever comes first — then shut down through the same drain path.
    ///
    /// This is the deployment entry point. Stopping is not an abort: the loop
    /// breaks at a ROUND BOUNDARY and falls into the ordinary exit path, so
    /// services still get the signal and drain, in-flight emissions are still
    /// processed, and the node metrics are still emitted. Aborting the task
    /// instead would skip all of that.
    ///
    /// A dropped `stop` sender counts as a stop: the owner is gone, and the
    /// alternative is a runtime nothing can ever reach.
    pub async fn run_until_shutdown(self, stop: watch::Receiver<bool>) -> Vec<Event> {
        self.run_until(Some(stop)).await
    }

    /// The one round loop. `stop` is `None` for [`run_to_completion`], which is
    /// how the two entry points stay a single implementation rather than two
    /// that drift. (`None` rather than a never-firing channel: a `watch` whose
    /// sender has been dropped resolves `changed()` IMMEDIATELY, so a
    /// never-firing signal is a live footgun.)
    async fn run_until(mut self, mut stop: Option<watch::Receiver<bool>>) -> Vec<Event> {
        let mut log = Vec::new();
        loop {
            // A stop that arrives while the graph is busy takes effect at the
            // next round boundary — checked here rather than only in the idle
            // branch, or a saturated graph would never notice.
            if stop.as_ref().is_some_and(|rx| *rx.borrow()) {
                break;
            }
            // Mutations apply between rounds — never mid-flight.
            self.apply_pending_mutations().await;
            // Emissions from IO services (frontier-exempt) queue for a round.
            while let Ok(ev) = self.bridge.emissions.try_recv() {
                self.pending_external.push(ev);
            }

            // Round priority: re-entries (fills) first — feedback lands before
            // new data; then service emissions; then the next frontier tier.
            // Re-entries were already logged when the graph emitted them;
            // service emissions and tier inputs are fresh, so they get logged.
            let (round, already_logged) = if !self.pending.is_empty() {
                if self.cascade >= REENTRY_CASCADE_CAP {
                    tracing::warn!(
                        dropped = self.pending.len(),
                        "RUNTIME.REENTRY_STORM: echo loop — pending re-entries dropped"
                    );
                    self.pending.clear();
                    continue;
                }
                self.cascade += 1;
                (std::mem::take(&mut self.pending), true)
            } else if !self.pending_external.is_empty() {
                (std::mem::take(&mut self.pending_external), false)
            } else {
                // One timestamp tier per round — canonical rounds, canonical log.
                let tier = self.merge.next_tier();
                if tier.is_empty() {
                    if self.merge.drained() {
                        break;
                    }
                    // Idle: wait for work, but stay reachable. A bare sleep here
                    // is what made a stalled lane unstoppable — the loop would
                    // tick forever with nothing able to interrupt it.
                    let stopped = async {
                        match stop.as_mut() {
                            Some(rx) => {
                                let _ = rx.changed().await;
                            }
                            None => std::future::pending::<()>().await,
                        }
                    };
                    tokio::select! {
                        _ = stopped => break,
                        _ = tokio::time::sleep(Duration::from_millis(1)) => {}
                    }
                    continue;
                }
                self.cascade = 0;
                (tier, false)
            };

            self.run_round(round, already_logged, true, &mut log);
        }
        // Shutdown: IO services drain their remaining inputs (biased select)
        // and exit. The emissions channel is pumped CONCURRENTLY while the
        // tasks join — a broker blocked on a full emissions channel would
        // otherwise deadlock the join forever.
        {
            let mut shutdown = std::pin::pin!(self.supervisor.shutdown());
            loop {
                tokio::select! {
                    _ = &mut shutdown => break,
                    maybe = self.bridge.emissions.recv() => {
                        if let Some(ev) = maybe {
                            self.pending_external.push(ev);
                        }
                    }
                }
            }
        }
        while let Ok(ev) = self.bridge.emissions.try_recv() {
            self.pending_external.push(ev);
        }
        // Every service has exited — no new emissions can arrive. PROCESS the
        // final emissions (and any re-entry cascades) through the graph, so a
        // fill emitted on the way out still updates positions instead of being
        // a log-only straggler. No forwarding: the services are gone.
        self.bridge.inputs.clear();

        // Flush whatever the frontier still holds. A tier is withheld until no
        // lane can still produce it, so a run that stops EARLY — a shutdown
        // signal rather than exhausted sources — leaves accepted Events buffered
        // behind that watermark. Dropping them would make a graceful stop lose
        // data the runtime had already taken ownership of, which is exactly the
        // difference between stopping and aborting. Every lane is closed by now,
        // so this terminates.
        let mut flush_guard = 0u32;
        while !self.merge.drained() && flush_guard < FLUSH_TIER_CAP {
            flush_guard += 1;
            let tier = self.merge.next_tier();
            if tier.is_empty() {
                // Not drained, yet nothing releasable with every lane closed:
                // report it rather than spin, since it would mean the frontier
                // and the lanes disagree about who is finished.
                tracing::warn!("RUNTIME.FLUSH_STALLED: frontier withholding with all lanes closed");
                break;
            }
            self.run_round(tier, false, false, &mut log);
        }
        if flush_guard >= FLUSH_TIER_CAP {
            tracing::warn!(
                cap = FLUSH_TIER_CAP,
                "RUNTIME.FLUSH_TRUNCATED: too many buffered tiers at shutdown"
            );
        }

        let mut guard = 0u32;
        while (!self.pending_external.is_empty() || !self.pending.is_empty())
            && guard < 2 * REENTRY_CASCADE_CAP
        {
            guard += 1;
            let (round, already_logged) = if !self.pending.is_empty() {
                (std::mem::take(&mut self.pending), true)
            } else {
                (std::mem::take(&mut self.pending_external), false)
            };
            self.run_round(round, already_logged, false, &mut log);
        }

        // The collar's final word: per-node counters as `node_metrics` Events,
        // stamped at the last timestamp that flowed. Deterministic counts, so
        // the EventLog equality guarantee holds across replays.
        let last_ts = log.last().map(|e| e.ts).unwrap_or(0);
        log.extend(
            self.graph
                .as_ref()
                .expect("graph present")
                .metrics_events(last_ts),
        );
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
        let flow: Vec<&Event> = log
            .iter()
            .filter(|e| e.measurement != "node_metrics")
            .collect();
        assert_eq!(flow.len(), 5);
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
            io: crate::dataflow::service::ServiceIo,
            _shutdown: tokio::sync::watch::Receiver<bool>,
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

        // Wave 1: tick@1 releases once tick@2 raises the lane watermark; tick@2
        // itself is held at the frontier until the lane advances or finishes.
        wait_until(&lines1, 1).await;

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

        // Wave 2: tick@3 releases the held tick@2 (through the MUTATED graph —
        // it had not been processed yet), and tick@3 drains at lane finish.
        gate.notify_one();
        let log = done.await.unwrap();

        assert_eq!(lines1.lock().unwrap().len(), 3, "old pipeline kept running");
        assert_eq!(
            lines2.lock().unwrap().as_slice(),
            ["sma2 sma=200i 2", "sma2 sma=300i 3"],
            "the live-added pipeline processed everything not yet released"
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
            first: vec![tick(100, 1), tick(150, 2)],
            second: vec![tick(200, 3)],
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

        // The untouched pipeline still processes everything (state intact).
        gate.notify_one();
        done.await.unwrap();
        assert_eq!(lines.lock().unwrap().len(), 3, "old graph survived intact");
    }

    /// STAGE C, end to end with zero money: replayed ticks → threshold
    /// strategy → risk gate → EventLog. The band decides, the gate sizes
    /// delta-from-position, and only `approved_order` Events reach the sink —
    /// the graph's types make a strategy→sink-of-orders edge impossible.
    #[tokio::test]
    async fn the_decision_slice_runs_ticks_to_approved_orders() {
        use crate::dataflow::builtin::{RiskGate, ThresholdStrategy, FRAC_ONE};

        // px walk: cheap (0.30) → in-band → expensive (0.70) → cheap again.
        let ticks = vec![
            tick(300_000, 1),
            tick(500_000, 2),
            tick(700_000, 3),
            tick(250_000, 4),
        ];
        let sink = EventLogSink::new(&["approved_order"], None);
        let lines = sink.lines();
        let graph = GraphBuilder::new()
            .node(
                "strategy",
                ThresholdStrategy::new("tick", "px", 400_000, 600_000),
            )
            .node("risk", RiskGate::new(1_000_000_000, FRAC_ONE, 0, false))
            .node("log", sink)
            .edge("strategy", "risk")
            .edge("risk", "log")
            .build()
            .unwrap();

        let rt = Runtime::start(
            vec![(
                "replay".into(),
                Box::new(ReplaySource::new(ticks)) as Box<dyn Service>,
            )],
            graph,
        );
        let log = rt.run_to_completion().await;

        // tick@1 (0.30, cheap): full entry — 1000/0.30 ≈ 3333.333 qty.
        // tick@2 (0.50, band): no decision. tick@3 (0.70): exit everything.
        // tick@4 (0.25): full entry again — 1000/0.25 = 4000 qty.
        assert_eq!(
            lines.lock().unwrap().as_slice(),
            [
                "approved_order px=300000i,qty=3333333333i 1",
                "approved_order px=700000i,qty=-3333333333i 3",
                "approved_order px=250000i,qty=4000000000i 4",
            ],
            "band in → sized entry, band out → mirror exit, re-entry re-sized"
        );
        // The EventLog carries the full lineage: ticks, targets, orders.
        assert_eq!(log.iter().filter(|e| e.measurement == "tick").count(), 4);
        assert_eq!(log.iter().filter(|e| e.measurement == "target").count(), 3);
        assert_eq!(
            log.iter()
                .filter(|e| e.measurement == "approved_order")
                .count(),
            3
        );
    }

    /// A per-input counter IO service: consumes `accepts`, emits one `out_m`
    /// per event received — the probe for delivery-count regressions.
    struct CountingIo {
        accepts: &'static str,
        out_m: &'static str,
    }
    impl Service for CountingIo {
        fn ports(&self) -> crate::dataflow::node::Ports {
            crate::dataflow::node::Ports::new(&[self.accepts], &[self.out_m])
        }
        fn spawn(
            self: Box<Self>,
            io: crate::dataflow::service::ServiceIo,
            mut shutdown: tokio::sync::watch::Receiver<bool>,
        ) -> tokio::task::JoinHandle<()> {
            let crate::dataflow::service::ServiceIo { emit, mut input } = io;
            tokio::spawn(async move {
                loop {
                    tokio::select! {
                        biased;
                        maybe = input.recv() => {
                            let Some(ev) = maybe else { break };
                            let out = Event::new(self.out_m, ev.ts);
                            if emit.send(out).await.is_err() { break; }
                        }
                        _ = shutdown.changed() => {
                            while let Ok(ev) = input.try_recv() {
                                let out = Event::new(self.out_m, ev.ts);
                                if emit.send(out).await.is_err() { return; }
                            }
                            break;
                        }
                    }
                }
            })
        }
    }

    /// Regression: a re-entering fill was forwarded to IO services TWICE —
    /// once when emitted, once again when its re-entry round ran. A
    /// fill-consuming service must see each fill exactly once.
    #[tokio::test]
    async fn a_reentry_event_reaches_an_io_service_exactly_once() {
        use crate::dataflow::builtin::PaperBroker;
        // A recorded approved_order replayed into a PaperBroker node → one fill
        // (which re-enters), watched by a fill-counting IO service.
        let order = Event::new("approved_order", 1)
            .field("qty", Value::Int(1_000_000))
            .field("px", Value::Int(500_000));
        let graph = GraphBuilder::new()
            .node("broker", PaperBroker)
            .build()
            .unwrap();
        let rt = Runtime::start(
            vec![
                (
                    "replay".into(),
                    Box::new(ReplaySource::new(vec![order])) as Box<dyn Service>,
                ),
                (
                    "counter".into(),
                    Box::new(CountingIo {
                        accepts: "fill",
                        out_m: "seen",
                    }) as Box<dyn Service>,
                ),
            ],
            graph,
        );
        let log = rt.run_to_completion().await;
        let seen = log.iter().filter(|e| e.measurement == "seen").count();
        assert_eq!(seen, 1, "one fill → exactly one delivery to the service");
    }

    /// Regression: an IO service's final emissions were logged but never RUN
    /// through the graph — a last fill could miss the position book. They are
    /// now processed post-shutdown, every run.
    #[tokio::test]
    async fn final_io_emissions_are_processed_through_the_graph() {
        // tick → (EchoFill IO service) → fill → FillCounter NODE → counted.
        struct FillCounter;
        impl crate::dataflow::node::Node for FillCounter {
            fn ports(&self) -> crate::dataflow::node::Ports {
                crate::dataflow::node::Ports::new(&["fill"], &["counted"])
            }
            fn handle(&mut self, ev: &Event, out: &mut Vec<Event>) {
                out.push(Event::new("counted", ev.ts));
            }
        }
        let graph = GraphBuilder::new()
            .node("count", FillCounter)
            .build()
            .unwrap();
        let rt = Runtime::start(
            vec![
                (
                    "replay".into(),
                    Box::new(ReplaySource::new(vec![tick(100, 1)])) as Box<dyn Service>,
                ),
                (
                    "echo".into(),
                    Box::new(CountingIo {
                        accepts: "tick",
                        out_m: "fill",
                    }) as Box<dyn Service>,
                ),
            ],
            graph,
        );
        let log = rt.run_to_completion().await;
        assert_eq!(
            log.iter().filter(|e| e.measurement == "counted").count(),
            1,
            "the service's fill was PROCESSED (graph ran it), not just logged"
        );
    }

    /// Regression: adding a service under an id that is already running would
    /// orphan the original — it is refused instead.
    #[tokio::test]
    async fn a_duplicate_service_add_is_refused() {
        let gate = std::sync::Arc::new(tokio::sync::Notify::new());
        let src = Gated {
            first: vec![tick(100, 1), tick(150, 2)],
            second: vec![tick(200, 3)],
            gate: gate.clone(),
        };
        let graph = GraphBuilder::new().build().unwrap();
        let rt = Runtime::start(vec![("dup".into(), Box::new(src))], graph);
        let mutator = rt.mutator();
        let done = tokio::spawn(rt.run_to_completion());

        // Same id, different recording — must be skipped, not spawned.
        mutator
            .apply_services(
                vec![(
                    "dup".into(),
                    Box::new(ReplaySource::new(vec![tick(999_000, 10)])) as Box<dyn Service>,
                )],
                vec![],
            )
            .await
            .unwrap();
        gate.notify_one();
        let log = done.await.unwrap();
        assert!(
            !log.iter().any(|e| e.get_int("px") == Some(999_000)),
            "the duplicate's events never flowed"
        );
        assert_eq!(log.iter().filter(|e| e.measurement == "tick").count(), 3);
    }

    /// LIVE SERVICE RECONCILE, add: a new source spawned mid-run joins the
    /// frontier at the released watermark — its events flow without restarting
    /// anything, and without stalling the stream while it was absent.
    #[tokio::test]
    async fn a_source_service_added_live_starts_flowing() {
        let gate = std::sync::Arc::new(tokio::sync::Notify::new());
        let src = Gated {
            first: vec![tick(100, 1), tick(200, 2)],
            second: vec![tick(300, 3)],
            gate: gate.clone(),
        };
        let sink = EventLogSink::new(&["tick"], None);
        let lines = sink.lines();
        let graph = GraphBuilder::new().node("log", sink).build().unwrap();

        let rt = Runtime::start(vec![("gated".into(), Box::new(src))], graph);
        let mutator = rt.mutator();
        let done = tokio::spawn(rt.run_to_completion());
        wait_until(&lines, 1).await; // t1 flowed

        // Add a second source LIVE.
        mutator
            .apply_services(
                vec![(
                    "late".into(),
                    Box::new(ReplaySource::new(vec![tick(900, 10), tick(950, 11)]))
                        as Box<dyn Service>,
                )],
                vec![],
            )
            .await
            .unwrap();

        gate.notify_one();
        let log = done.await.unwrap();
        let ticks: Vec<i64> = log
            .iter()
            .filter(|e| e.measurement == "tick")
            .filter_map(|e| e.get_int("px"))
            .collect();
        assert!(
            ticks.contains(&900) && ticks.contains(&950),
            "the live-added source's events flowed: {ticks:?}"
        );
        assert_eq!(ticks.len(), 5, "3 gated + 2 late-added");
    }

    /// LIVE SERVICE RECONCILE, remove: an IO service is drained and stopped
    /// mid-run — later events no longer reach it.
    #[tokio::test]
    async fn an_io_service_removed_live_stops_receiving() {
        /// Emits one `probe` per tick it receives.
        struct Probe;
        impl Service for Probe {
            fn ports(&self) -> crate::dataflow::node::Ports {
                crate::dataflow::node::Ports::new(&["tick"], &["probe"])
            }
            fn spawn(
                self: Box<Self>,
                io: crate::dataflow::service::ServiceIo,
                mut shutdown: tokio::sync::watch::Receiver<bool>,
            ) -> tokio::task::JoinHandle<()> {
                let crate::dataflow::service::ServiceIo { emit, mut input } = io;
                tokio::spawn(async move {
                    loop {
                        tokio::select! {
                            biased;
                            maybe = input.recv() => {
                                let Some(ev) = maybe else { break };
                                let probe = Event::new("probe", ev.ts);
                                if emit.send(probe).await.is_err() { break; }
                            }
                            _ = shutdown.changed() => break,
                        }
                    }
                })
            }
        }

        let gate = std::sync::Arc::new(tokio::sync::Notify::new());
        let src = Gated {
            first: vec![tick(100, 1), tick(200, 2)],
            second: vec![tick(300, 3), tick(400, 4)],
            gate: gate.clone(),
        };
        let sink = EventLogSink::new(&["probe"], None);
        let lines = sink.lines();
        let graph = GraphBuilder::new().node("log", sink).build().unwrap();

        let rt = Runtime::start(
            vec![
                ("gated".into(), Box::new(src)),
                ("probe".into(), Box::new(Probe)),
            ],
            graph,
        );
        let mutator = rt.mutator();
        let done = tokio::spawn(rt.run_to_completion());
        wait_until(&lines, 1).await; // the probe service demonstrably works

        // Remove it LIVE — drained, stopped, retired from the bridge.
        mutator
            .apply_services(vec![], vec!["probe".into()])
            .await
            .unwrap();
        let seen = lines.lock().unwrap().len();

        gate.notify_one();
        let log = done.await.unwrap();
        let probes = log.iter().filter(|e| e.measurement == "probe").count();
        assert_eq!(
            probes, seen,
            "no probes after removal — later ticks never reached it"
        );
        assert!(probes >= 1, "it worked before removal");
    }

    /// The money boundary, end to end with zero money: ticks → strategy →
    /// risk → approved orders FORWARDED to the gated venue broker service →
    /// each is signed via the REAL EIP-712 path — and deliberately not sent —
    /// coming back as `order_status: signed_not_sent`. Nothing can send from
    /// here; arming is the operator's act, outside this engine.
    #[tokio::test]
    async fn approved_orders_reach_the_gated_broker_and_come_back_signed() {
        use crate::dataflow::builtin::{RiskGate, ThresholdStrategy, FRAC_ONE};
        use crate::dataflow::venue::{test_signing_broker, GatedVenueBroker};

        fn pm_tick(px: i64, ts: i64) -> Event {
            Event::new("tick", ts)
                .tag("symbol", "PM-71321045")
                .field("px", Value::Int(px))
        }
        // Cheap → expensive: one entry, one exit.
        let ticks = vec![pm_tick(300_000, 1), pm_tick(700_000, 2)];

        let graph = GraphBuilder::new()
            .node(
                "strategy",
                ThresholdStrategy::new("tick", "px", 400_000, 600_000),
            )
            .node("risk", RiskGate::new(1_000_000_000, FRAC_ONE, 0, false))
            .edge("strategy", "risk")
            .build()
            .unwrap();

        let rt = Runtime::start(
            vec![
                (
                    "replay".into(),
                    Box::new(ReplaySource::new(ticks)) as Box<dyn Service>,
                ),
                (
                    "broker".into(),
                    Box::new(GatedVenueBroker::new(test_signing_broker())) as Box<dyn Service>,
                ),
            ],
            graph,
        );
        let log = rt.run_to_completion().await;

        let statuses: Vec<&Event> = log
            .iter()
            .filter(|e| e.measurement == "order_status")
            .collect();
        assert_eq!(statuses.len(), 2, "one status per approved order");
        for s in statuses {
            assert_eq!(
                s.fields["status"],
                Value::Str("signed_not_sent".into()),
                "signed via the real EIP-712 path, never sent: {s:?}"
            );
            assert_eq!(s.tags["symbol"], "PM-71321045");
        }
    }

    /// The collar: every node's in/out counts ride the EventLog as
    /// `node_metrics` Events — instrumentation is the kernel's job, so every
    /// node (compiled or script) gets it without asking. Counts only, so the
    /// determinism guarantee holds.
    #[tokio::test]
    async fn the_collar_reports_per_node_counts() {
        let replay = ReplaySource::new(vec![tick(100, 1), tick(200, 2), tick(300, 3)]);
        let sink = EventLogSink::new(&["sma"], None);
        let graph = GraphBuilder::new()
            .node("sma", Sma::new("tick", "sma", "px", 2))
            .node("log", sink)
            .edge("sma", "log")
            .build()
            .unwrap();
        let rt = Runtime::start(vec![("replay".into(), Box::new(replay))], graph);
        let log = rt.run_to_completion().await;

        let metric = |node: &str| {
            let ev = log
                .iter()
                .find(|e| e.measurement == "node_metrics" && e.tags["node"] == node)
                .expect("metrics event present");
            (ev.get_int("in").unwrap(), ev.get_int("out").unwrap())
        };
        // sma handled 3 ticks, emitted 2 warm values; the sink consumed both.
        assert_eq!(metric("sma"), (3, 2));
        assert_eq!(metric("log"), (2, 0));
        // Stamped at the last flowing timestamp.
        assert!(
            log.iter()
                .filter(|e| e.measurement == "node_metrics")
                .all(|e| e.ts == 3),
            "metrics stamped at the last ts"
        );
    }

    /// STAGE D, the loop closed with zero money: ticks → strategy → risk →
    /// paper broker → fills RE-ENTER → the gate's position comes from real
    /// fills, not assumptions. The broker has no outgoing edges — its fills
    /// reach the gate purely by re-entry + Ports.
    #[tokio::test]
    async fn fills_re_enter_and_drive_the_gates_position() {
        use crate::dataflow::builtin::{PaperBroker, RiskGate, ThresholdStrategy, FRAC_ONE};

        let ticks = vec![
            tick(300_000, 1), // cheap: enter
            tick(700_000, 2), // expensive: exit
            tick(250_000, 3), // cheap again: re-enter
        ];
        let sink = EventLogSink::new(&["approved_order"], None);
        let lines = sink.lines();
        let graph = GraphBuilder::new()
            .node(
                "strategy",
                ThresholdStrategy::new("tick", "px", 400_000, 600_000),
            )
            .node("risk", RiskGate::new(1_000_000_000, FRAC_ONE, 0, false))
            .node("broker", PaperBroker)
            .node("log", sink)
            .edge("strategy", "risk")
            .edge("risk", "broker")
            .edge("risk", "log")
            .build()
            .unwrap();

        let rt = Runtime::start(
            vec![(
                "replay".into(),
                Box::new(ReplaySource::new(ticks)) as Box<dyn Service>,
            )],
            graph,
        );
        let log = rt.run_to_completion().await;

        // Positions came from FILLS: exit mirrors the filled entry exactly,
        // and the re-entry is sized from a genuinely flat book.
        assert_eq!(
            lines.lock().unwrap().as_slice(),
            [
                "approved_order px=300000i,qty=3333333333i 1",
                "approved_order px=700000i,qty=-3333333333i 2",
                "approved_order px=250000i,qty=4000000000i 3",
            ]
        );
        // Every order produced exactly one fill, all in the EventLog.
        assert_eq!(log.iter().filter(|e| e.measurement == "fill").count(), 3);
        let fill_qtys: Vec<i64> = log
            .iter()
            .filter(|e| e.measurement == "fill")
            .filter_map(|e| e.get_int("qty"))
            .collect();
        assert_eq!(
            fill_qtys,
            vec![3_333_333_333, -3_333_333_333, 4_000_000_000]
        );
    }

    /// A mis-wired echo loop (fill → fill) is contained by the cascade cap —
    /// the runtime terminates instead of spinning forever.
    #[tokio::test]
    async fn a_reentry_echo_storm_is_contained() {
        struct Echo;
        impl crate::dataflow::node::Node for Echo {
            fn ports(&self) -> crate::dataflow::node::Ports {
                crate::dataflow::node::Ports::new(&["fill"], &["fill"])
            }
            fn handle(&mut self, ev: &Event, out: &mut Vec<Event>) {
                out.push(ev.clone());
            }
        }
        let graph = GraphBuilder::new().node("echo", Echo).build().unwrap();
        let seed = Event::new("fill", 1).field("qty", Value::Int(1));
        let rt = Runtime::start(
            vec![(
                "replay".into(),
                Box::new(ReplaySource::new(vec![seed])) as Box<dyn Service>,
            )],
            graph,
        );
        // The proof is termination; the cap bounds the echoes.
        let log = rt.run_to_completion().await;
        let fills = log.iter().filter(|e| e.measurement == "fill").count();
        assert!(
            fills <= 2 + REENTRY_CASCADE_CAP as usize,
            "echoes bounded by the cascade cap (got {fills})"
        );
    }

    /// THE frontier-merge payoff: TWO concurrent sources with interleaved and
    /// tying timestamps produce a bit-identical EventLog on every run — the
    /// scheduler cannot influence order, because a tier releases only when no
    /// lane can still produce it, and ties break by lane order.
    #[tokio::test]
    async fn two_sources_merge_deterministically() {
        fn src_tick(src: &str, px: i64, ts: i64) -> Event {
            Event::new("tick", ts)
                .tag("src", src)
                .field("px", Value::Int(px))
        }
        let a = vec![
            src_tick("a", 1, 1),
            src_tick("a", 3, 3),
            src_tick("a", 5, 5),
        ];
        let b = vec![
            src_tick("b", 2, 2),
            src_tick("b", 3, 3),
            src_tick("b", 4, 4),
        ];

        let mut logs = Vec::new();
        for _ in 0..3 {
            let sink = EventLogSink::new(&["tick"], None);
            let lines = sink.lines();
            let graph = GraphBuilder::new().node("log", sink).build().unwrap();
            let rt = Runtime::start(
                vec![
                    (
                        "a".into(),
                        Box::new(ReplaySource::new(a.clone())) as Box<dyn Service>,
                    ),
                    (
                        "b".into(),
                        Box::new(ReplaySource::new(b.clone())) as Box<dyn Service>,
                    ),
                ],
                graph,
            );
            let log = rt.run_to_completion().await;
            // Global timestamp order, ties broken lane-a-first — always.
            assert_eq!(
                lines.lock().unwrap().as_slice(),
                [
                    "tick,src=a px=1i 1",
                    "tick,src=b px=2i 2",
                    "tick,src=a px=3i 3",
                    "tick,src=b px=3i 3",
                    "tick,src=b px=4i 4",
                    "tick,src=a px=5i 5",
                ]
            );
            logs.push(log);
        }
        assert_eq!(logs[0], logs[1], "run 1 == run 2");
        assert_eq!(logs[1], logs[2], "run 2 == run 3");
    }

    /// Determinism for the single-source replay case still holds under the
    /// frontier (it is now just the one-lane special case).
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
