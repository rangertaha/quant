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

use tokio::sync::mpsc;

use crate::dataflow::event::Event;
use crate::dataflow::graph::Graph;
use crate::dataflow::service::{Service, Supervisor};

/// A running slice: services + graph, driven until the sources finish.
pub struct Runtime {
    supervisor: Supervisor,
    rx: mpsc::Receiver<Event>,
    graph: Graph,
}

impl Runtime {
    /// Spawn `services` and stand the graph up. Nothing flows until
    /// [`run_to_completion`](Self::run_to_completion) drives it.
    pub fn start(services: Vec<(String, Box<dyn Service>)>, graph: Graph) -> Self {
        let (supervisor, rx) = Supervisor::start(services);
        Runtime {
            supervisor,
            rx,
            graph,
        }
    }

    /// `(id, finished)` for every service.
    pub fn statuses(&self) -> Vec<(&str, bool)> {
        self.supervisor.statuses()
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
            log.extend(self.graph.run(batch));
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
