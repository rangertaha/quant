//! Runtime integration tests for the TRADING graph.
//!
//! These exercise the kernel through its public API using the trading plugins as
//! fixtures — the decision slice, fills re-entering the risk gate, the gated
//! broker. They live here rather than in [`crate::dataflow::runtime`] because a
//! money-path test belongs with the money path: the kernel must be provable
//! without them, and it is (see the kernel's own runtime tests, which use only
//! `signal_source` / `map` / `signal_sink` / `replay_source`).

#![cfg(test)]
use crate::dataflow::builtin::{EventLogSink, ReplaySource};
use crate::dataflow::event::{Event, Value};
use crate::dataflow::graph::GraphBuilder;
use crate::dataflow::runtime::{MutateError, Runtime};
use crate::dataflow::service::Service;
use crate::dataflow::spec::{ChangeSet, NodeSpec};
use crate::plugins::dataflow::broker::PaperBroker;
use crate::plugins::dataflow::indicator::Sma;
use crate::plugins::dataflow::risk::RiskGate;
use crate::plugins::dataflow::strategy::{ThresholdStrategy, FRAC_ONE};
use crate::plugins::dataflow::venue::{test_signing_broker, GatedVenueBroker};

/// A source that emits a first wave, waits for the test's signal, then emits a
/// second — so a mutation can be applied strictly BETWEEN waves.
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
fn tick(px: i64, ts: i64) -> Event {
    Event::new("tick", ts).field("px", Value::Int(px))
}

/// Wait until the shared log has at least `n` lines — the sink writes off the
/// calling thread, so a test must not assume the line is there the instant the
/// round returns.
async fn wait_until(lines: &crate::dataflow::builtin::SharedLog, n: usize) {
    for _ in 0..200 {
        if lines.lock().unwrap().len() >= n {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    panic!("timed out waiting for {n} log line(s)");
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
/// LIVE MUTATION: while the runtime is running, a ChangeSet adds a second
/// pipeline (sma2 → sink2) — validated, applied at a batch boundary, no
/// restart — and the next wave of ticks flows through BOTH pipelines.
#[tokio::test]
async fn a_changeset_mutates_the_dag_while_it_runs() {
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
/// Regression: a re-entering fill was forwarded to IO services TWICE —
/// once when emitted, once again when its re-entry round ran. A
/// fill-consuming service must see each fill exactly once.
#[tokio::test]
async fn a_reentry_event_reaches_an_io_service_exactly_once() {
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
#[tokio::test]
async fn approved_orders_reach_the_gated_broker_and_come_back_signed() {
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
