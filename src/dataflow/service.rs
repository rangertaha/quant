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

/// A long-lived plugin: it declares the Types it emits, then runs.
///
/// `spawn` consumes the service and returns the task handle. The task must exit
/// promptly when `shutdown` flips to `true`, and may exit on its own when its
/// work is done (a replay reaching the end of its recording).
pub trait Service: Send {
    /// The Types this service emits (its `outputs`; `inputs` are unused today).
    fn ports(&self) -> Ports;

    /// Start the service's task. Events go into `tx`; watch `shutdown` and exit
    /// when it turns true.
    fn spawn(
        self: Box<Self>,
        tx: mpsc::Sender<Event>,
        shutdown: watch::Receiver<bool>,
    ) -> JoinHandle<()>;
}

/// One running service, by id.
struct Running {
    id: String,
    handle: JoinHandle<()>,
}

/// Owns every running service: start, health, stop.
pub struct Supervisor {
    running: Vec<Running>,
    shutdown: watch::Sender<bool>,
}

impl Supervisor {
    /// Spawn every service, each on its OWN lane, returning the supervisor and
    /// the per-service `(id, receiver)` lanes. One lane per source is what lets
    /// the frontier merge track each source's watermark — a single shared
    /// channel would erase who produced what, and determinism with it.
    pub fn start(
        services: Vec<(String, Box<dyn Service>)>,
    ) -> (Self, Vec<(String, mpsc::Receiver<Event>)>) {
        let (shutdown, _) = watch::channel(false);
        let mut running = Vec::new();
        let mut lanes = Vec::new();
        for (id, svc) in services {
            let (tx, rx) = mpsc::channel(FAN_IN_CAPACITY);
            lanes.push((id.clone(), rx));
            running.push(Running {
                id,
                handle: svc.spawn(tx, shutdown.subscribe()),
            });
        }
        (Supervisor { running, shutdown }, lanes)
    }

    /// `(id, finished)` for every service — the health view.
    pub fn statuses(&self) -> Vec<(&str, bool)> {
        self.running
            .iter()
            .map(|r| (r.id.as_str(), r.handle.is_finished()))
            .collect()
    }

    /// Whether every service task has exited.
    pub fn all_finished(&self) -> bool {
        self.running.iter().all(|r| r.handle.is_finished())
    }

    /// Signal shutdown and wait for every task to exit.
    pub async fn shutdown(self) {
        // Receivers may already be gone (services finished) — that's fine.
        let _ = self.shutdown.send(true);
        for r in self.running {
            let _ = r.handle.await;
        }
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
            tx: mpsc::Sender<Event>,
            _shutdown: watch::Receiver<bool>,
        ) -> JoinHandle<()> {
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
            tx: mpsc::Sender<Event>,
            mut shutdown: watch::Receiver<bool>,
        ) -> JoinHandle<()> {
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
        let (sup, mut lanes) = Supervisor::start(vec![("src".into(), Box::new(Finite(events)))]);
        let rx = &mut lanes[0].1;
        assert_eq!(rx.recv().await.unwrap().ts, 1);
        assert_eq!(rx.recv().await.unwrap().ts, 2);
        // The task exits on its own; recv returns None once the sender is dropped.
        sup.shutdown().await;
    }

    #[tokio::test]
    async fn shutdown_stops_an_endless_service() {
        let (sup, mut lanes) = Supervisor::start(vec![("ticker".into(), Box::new(Endless))]);
        // It is genuinely running.
        assert!(lanes[0].1.recv().await.is_some());
        assert!(!sup.all_finished(), "endless service is alive");
        // Shutdown must terminate it — this would hang forever otherwise.
        sup.shutdown().await;
    }

    #[tokio::test]
    async fn statuses_report_finished_services() {
        let (sup, mut lanes) = Supervisor::start(vec![("src".into(), Box::new(Finite(vec![])))]);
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
