//! The *service* plugin archetype — long-lived nodes with a lifecycle.
//!
//! A [`Service`] is a source (or sink) that owns a background task: a feed
//! connection, a news crawler, a replay of a recorded log. Unlike a function
//! [`Node`](crate::dataflow::node::Node) it is not invoked per Event — it *runs*,
//! pushing the Events it produces into its own **lane**, until it finishes or
//! is told to stop. The [`Supervisor`] owns every running service: it starts
//! them, reports their health, and shuts them down.
//!
//! Services live OUTSIDE the [`Graph`](crate::dataflow::graph::Graph): their
//! lanes are merged deterministically by the
//! [`FrontierMerge`](crate::dataflow::frontier::FrontierMerge), and each
//! released Event enters the graph at every node whose Ports accept its Type.
//! That keeps the graph purely functional and the lifecycle concerns in one
//! place — here.

use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use crate::dataflow::event::Event;
use crate::dataflow::node::Ports;

/// Capacity of each service's lane channel.
const FAN_IN_CAPACITY: usize = 4096;

/// A service's connection to the stream: it emits Events into `emit`, and — if
/// its Ports declare inputs — receives matching Events on `input`. A pure
/// source simply drops `input`.
pub struct ServiceIo {
    pub emit: mpsc::Sender<Event>,
    pub input: mpsc::Receiver<Event>,
}

/// A long-lived plugin: it declares the Types it emits/consumes, then runs.
///
/// `spawn` consumes the service and returns the task handle. The task must exit
/// promptly when `shutdown` flips to `true`, and may exit on its own when its
/// work is done (a replay reaching the end of its recording). A service that
/// consumes inputs should drain them before honouring shutdown (`biased`
/// select), so nothing in flight is dropped.
pub trait Service: Send {
    /// The Types this service emits (`outputs`) and consumes (`inputs`).
    fn ports(&self) -> Ports;

    /// Start the service's task.
    fn spawn(self: Box<Self>, io: ServiceIo, shutdown: watch::Receiver<bool>) -> JoinHandle<()>;

    /// What the kernel should do if this service's task DIES — see
    /// [`Node::recovery`](crate::dataflow::node::Node::recovery) for why the
    /// default is to detach rather than restart. A service usually holds more
    /// state than a node, not less: a connection, a subscription, a stream
    /// position. Restarting one silently re-subscribes and may re-deliver or
    /// skip, so it is opt-in here too.
    fn recovery(&self) -> crate::dataflow::supervision::Recovery {
        crate::dataflow::supervision::Recovery::default()
    }
}

/// One running service, by id — with its OWN stop signal, so one service can be
/// drained and replaced without touching the rest.
struct Running {
    id: String,
    /// `None` once the task has been reaped — a `JoinHandle` yields its outcome
    /// exactly once, so it is taken rather than polled repeatedly.
    handle: Option<JoinHandle<()>>,
    stop: watch::Sender<bool>,
    /// Declared at spawn, because the service value is consumed by `spawn` and
    /// the policy still has to be available when its task dies much later.
    recovery: crate::dataflow::supervision::Recovery,
    health: crate::dataflow::supervision::Health,
    /// Whether the task has ended, however it ended.
    finished: bool,
}

/// The runtime's side of input-consuming services: their emissions (one shared
/// channel — these are frontier-EXEMPT; an idle broker must not stall market
/// data) and each service's input sender with the Ports that filter it.
/// `emissions_tx` is retained so services added LIVE share the same channel.
pub struct IoBridge {
    pub emissions: mpsc::Receiver<Event>,
    pub emissions_tx: mpsc::Sender<Event>,
    pub inputs: Vec<(String, Ports, mpsc::Sender<Event>)>,
}

/// What spawning one service produced: a frontier lane (pure source) or an
/// input registration (IO service).
pub enum Spawned {
    Source(mpsc::Receiver<Event>),
    Io(Ports, mpsc::Sender<Event>),
}

/// Owns every running service: start, health, stop — one at a time or all.
pub struct Supervisor {
    running: Vec<Running>,
}

impl Supervisor {
    /// Spawn every service. A pure **source** (no declared inputs) gets its own
    /// frontier lane — per-source lanes are what let the merge track each
    /// watermark. An **input-consuming service** (a broker) instead emits into
    /// the shared, frontier-exempt bridge channel and receives the Events its
    /// Ports accept via the bridge input senders.
    pub fn start(
        services: Vec<(String, Box<dyn Service>)>,
    ) -> (Self, Vec<(String, mpsc::Receiver<Event>)>, IoBridge) {
        let (emissions_tx, emissions) = mpsc::channel(FAN_IN_CAPACITY);
        let mut sup = Supervisor {
            running: Vec::new(),
        };
        let mut lanes = Vec::new();
        let mut inputs = Vec::new();
        for (id, svc) in services {
            match sup.spawn_one(id.clone(), svc, emissions_tx.clone()) {
                Spawned::Source(rx) => lanes.push((id, rx)),
                Spawned::Io(ports, in_tx) => inputs.push((id, ports, in_tx)),
            }
        }
        (
            sup,
            lanes,
            IoBridge {
                emissions,
                emissions_tx,
                inputs,
            },
        )
    }

    /// Spawn ONE service (live reconcile uses this mid-run). The caller wires
    /// the returned lane/input into the merge/bridge.
    pub fn spawn_one(
        &mut self,
        id: String,
        svc: Box<dyn Service>,
        emissions_tx: mpsc::Sender<Event>,
    ) -> Spawned {
        let ports = svc.ports();
        let recovery = svc.recovery();
        let (stop, stop_rx) = watch::channel(false);
        let (in_tx, in_rx) = mpsc::channel(FAN_IN_CAPACITY);
        let (spawned, emit) = if ports.inputs.is_empty() {
            let (tx, rx) = mpsc::channel(FAN_IN_CAPACITY);
            (Spawned::Source(rx), tx)
        } else {
            (Spawned::Io(ports, in_tx), emissions_tx)
        };
        self.running.push(Running {
            id,
            handle: Some(svc.spawn(ServiceIo { emit, input: in_rx }, stop_rx)),
            stop,
            recovery,
            health: crate::dataflow::supervision::Health::Ok,
            finished: false,
        });
        spawned
    }

    /// Whether a service with this id is currently running.
    pub fn has(&self, id: &str) -> bool {
        self.running.iter().any(|r| r.id == id)
    }

    /// Stop ONE service and wait for it to exit — the DRAIN half of
    /// drain-before-swap: an input-consuming service processes what it already
    /// holds (biased select) before the task ends. Returns false if unknown.
    pub async fn stop_one(&mut self, id: &str) -> bool {
        let Some(pos) = self.running.iter().position(|r| r.id == id) else {
            return false;
        };
        let mut r = self.running.remove(pos);
        let _ = r.stop.send(true);
        if let Some(h) = r.handle.take() {
            let _ = h.await;
        }
        true
    }

    /// Collect the outcome of every task that has ENDED since the last call,
    /// and return the services whose health changed.
    ///
    /// This is the detection half of service supervision, and it exists because
    /// `is_finished()` cannot tell "finished its work" from "panicked". Both
    /// leave a closed lane behind, so before this a source that died took its
    /// lane down and the frontier simply saw a stream that ended — a crash and
    /// a clean end of data were literally the same observation.
    ///
    /// Cheap: it only awaits handles that already report `is_finished()`, so
    /// the await resolves immediately and the round loop never blocks on it.
    pub async fn reap(&mut self) -> Vec<(String, crate::dataflow::supervision::Health)> {
        let mut changed = Vec::new();
        for r in &mut self.running {
            if r.finished {
                continue;
            }
            let Some(handle) = r.handle.as_mut() else {
                continue;
            };
            if !handle.is_finished() {
                continue;
            }
            r.finished = true;
            let outcome = r.handle.take().expect("checked above").await;
            match outcome {
                Ok(()) => {
                    // A clean end is not a failure: a finite source finishing
                    // its recording is the normal case, not an incident.
                    tracing::debug!(service = %r.id, "service finished");
                }
                Err(e) if e.is_cancelled() => {
                    tracing::debug!(service = %r.id, "service task cancelled");
                }
                Err(_panic) => {
                    r.health = r.health.after_failure(r.recovery);
                    tracing::error!(
                        service = %r.id,
                        failures = r.health.failures(),
                        state = r.health.as_str(),
                        "SERVICE.PANIC: service task panicked — its lane is closed; \
                         the graph continues on the remaining lanes"
                    );
                    crate::observability::node_panic(&r.id);
                    changed.push((r.id.clone(), r.health.clone()));
                }
            }
        }
        changed
    }

    /// Health per service, for the report.
    pub fn health(&self) -> Vec<(&str, &crate::dataflow::supervision::Health)> {
        self.running
            .iter()
            .map(|r| (r.id.as_str(), &r.health))
            .collect()
    }

    /// `(id, finished)` for every service. Says only whether the task ENDED —
    /// see [`health`](Self::health) for whether it ended well.
    pub fn statuses(&self) -> Vec<(&str, bool)> {
        self.running
            .iter()
            .map(|r| {
                let ended = r.finished || r.handle.as_ref().is_some_and(|h| h.is_finished());
                (r.id.as_str(), ended)
            })
            .collect()
    }

    /// Whether every service task has exited.
    pub fn all_finished(&self) -> bool {
        self.running
            .iter()
            .all(|r| r.finished || r.handle.as_ref().is_some_and(|h| h.is_finished()))
    }

    /// Signal shutdown to every service and wait for all tasks to exit.
    pub async fn shutdown(&mut self) {
        for r in &self.running {
            let _ = r.stop.send(true);
        }
        for mut r in self.running.drain(..) {
            if let Some(h) = r.handle.take() {
                let _ = h.await;
            }
        }
    }
}

#[cfg(test)]
mod supervision_tests {
    use super::*;
    use crate::dataflow::event::Event;
    use crate::dataflow::supervision::{Health, RemovedFor};

    /// A service whose task panics after emitting `before` events.
    struct Crashing {
        before: usize,
    }

    impl Service for Crashing {
        fn ports(&self) -> Ports {
            Ports::new(&[], &["tick"])
        }
        fn spawn(self: Box<Self>, io: ServiceIo, _stop: watch::Receiver<bool>) -> JoinHandle<()> {
            let tx = io.emit;
            tokio::spawn(async move {
                for i in 0..self.before {
                    if tx.send(Event::new("tick", i as i64)).await.is_err() {
                        return;
                    }
                }
                panic!("service boom");
            })
        }
    }

    /// A service that just ends when its work is done.
    struct Finite;

    impl Service for Finite {
        fn ports(&self) -> Ports {
            Ports::new(&[], &["tick"])
        }
        fn spawn(self: Box<Self>, io: ServiceIo, _stop: watch::Receiver<bool>) -> JoinHandle<()> {
            let tx = io.emit;
            tokio::spawn(async move {
                let _ = tx.send(Event::new("tick", 1)).await;
            })
        }
    }

    async fn settle() {
        for _ in 0..200 {
            tokio::task::yield_now().await;
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
    }

    /// THE hole this closes: before reaping, a panicked service and a service
    /// that finished its work were the same observation — both just left a
    /// closed lane. Now the crash is detected, counted and reported.
    #[tokio::test]
    async fn a_panicked_service_is_detected_and_detached() {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        let (mut sup, mut lanes, _bridge) = Supervisor::start(vec![(
            "crash".into(),
            Box::new(Crashing { before: 2 }) as Box<dyn Service>,
        )]);
        // Drain the lane so the task can reach its panic.
        let (_id, rx) = lanes.remove(0);
        let mut rx = rx;
        let mut seen = 0;
        while rx.recv().await.is_some() {
            seen += 1;
        }
        assert_eq!(seen, 2, "what it produced before dying still arrived");
        settle().await;
        std::panic::set_hook(prev);

        let changed = sup.reap().await;
        assert_eq!(changed.len(), 1, "the crash was detected");
        assert_eq!(changed[0].0, "crash");
        // It declared no policy, so it is treated as stateful and detached.
        assert_eq!(
            changed[0].1,
            Health::Removed {
                failures: 1,
                reason: RemovedFor::Stateful
            }
        );
        // Reaping is idempotent — a handle yields its outcome once, and a
        // second pass must not double-count the same death.
        assert!(sup.reap().await.is_empty(), "reaped exactly once");
    }

    /// A service ending its work is NOT a failure. Conflating the two would
    /// make every finite source look like an incident.
    #[tokio::test]
    async fn a_service_that_finishes_cleanly_is_not_a_failure() {
        let (mut sup, mut lanes, _bridge) = Supervisor::start(vec![(
            "finite".into(),
            Box::new(Finite) as Box<dyn Service>,
        )]);
        let (_id, mut rx) = lanes.remove(0);
        while rx.recv().await.is_some() {}
        settle().await;

        assert!(
            sup.reap().await.is_empty(),
            "a clean end is not an incident"
        );
        assert_eq!(sup.health(), vec![("finite", &Health::Ok)]);
        assert!(sup.all_finished());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dataflow::event::Event;

    /// Emits its recorded events, then exits on its own.
    struct Finite(Vec<Event>);
    impl Service for Finite {
        fn ports(&self) -> Ports {
            Ports::new(&[], &["tick"])
        }
        fn spawn(
            self: Box<Self>,
            io: ServiceIo,
            _shutdown: watch::Receiver<bool>,
        ) -> JoinHandle<()> {
            let tx = io.emit;
            tokio::spawn(async move {
                for ev in self.0 {
                    if tx.send(ev).await.is_err() {
                        break;
                    }
                }
            })
        }
    }

    /// Never finishes on its own — only a shutdown stops it.
    struct Endless;
    impl Service for Endless {
        fn ports(&self) -> Ports {
            Ports::new(&[], &["tick"])
        }
        fn spawn(
            self: Box<Self>,
            io: ServiceIo,
            mut shutdown: watch::Receiver<bool>,
        ) -> JoinHandle<()> {
            let tx = io.emit;
            tokio::spawn(async move {
                let mut n = 0i64;
                loop {
                    tokio::select! {
                        _ = shutdown.changed() => break,
                        r = tx.send(Event::new("tick", n)) => {
                            if r.is_err() { break; }
                            n += 1;
                        }
                    }
                }
            })
        }
    }

    #[tokio::test]
    async fn a_finite_service_emits_and_finishes() {
        let events = vec![Event::new("tick", 1), Event::new("tick", 2)];
        let (mut sup, mut lanes, _io) =
            Supervisor::start(vec![("src".into(), Box::new(Finite(events)))]);
        let rx = &mut lanes[0].1;
        assert_eq!(rx.recv().await.unwrap().ts, 1);
        assert_eq!(rx.recv().await.unwrap().ts, 2);
        // The task exits on its own; recv returns None once the sender is dropped.
        sup.shutdown().await;
    }

    #[tokio::test]
    async fn shutdown_stops_an_endless_service() {
        let (mut sup, mut lanes, _io) =
            Supervisor::start(vec![("ticker".into(), Box::new(Endless))]);
        // It is genuinely running.
        assert!(lanes[0].1.recv().await.is_some());
        assert!(!sup.all_finished(), "endless service is alive");
        // Shutdown must terminate it — this would hang forever otherwise.
        sup.shutdown().await;
    }

    #[tokio::test]
    async fn statuses_report_finished_services() {
        let (mut sup, mut lanes, _io) =
            Supervisor::start(vec![("src".into(), Box::new(Finite(vec![])))]);
        // An empty recording emits nothing; wait for the task to exit.
        assert!(
            lanes[0].1.recv().await.is_none(),
            "no events from an empty source"
        );
        while !sup.all_finished() {
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
        assert_eq!(sup.statuses(), vec![("src", true)]);
        sup.shutdown().await;
    }
}
