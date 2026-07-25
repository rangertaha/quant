//! The generic **source** and **sink** — the smallest complete DAG.
//!
//! Everything else in the kernel is about what happens *between* a source and a
//! sink. These two are the ends, and they are deliberately domain-free: a
//! source produces Events carrying a number, a sink consumes Events and counts
//! them. No instrument, no price, no venue — a graph built from these proves
//! the kernel, not a trading system.
//!
//! - [`SignalSource`] (service) — drives a [`crate::synth`] series onto the bus
//!   as Events of a configured Type, with deterministic timestamps and the same
//!   fault injection (error / clean end / stall / latency) the market-data
//!   generator uses. It is the *only* node in a `source → sink` graph that can
//!   misbehave, which is what makes it a useful test fixture.
//! - [`SignalSink`] (node, no outputs) — accepts declared Types, counts them,
//!   and records enough about the stream (order, gaps, span) that a test can
//!   assert the graph delivered what the source produced.
//!
//! **Why the sink keeps counters instead of emitting.** A sink's whole job is
//! to be the end of the line, so its output cannot be observed by reading the
//! Event log. Its [`SinkStats`] are shared through an `Arc`, handed out at
//! build time, so whoever wired the graph can read what arrived without the
//! sink having to reach outside the kernel — a node still only ever touches its
//! own state.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};

use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::dataflow::event::{Event, Value};
use crate::dataflow::node::{Node, Ports};
use crate::dataflow::service::{Service, ServiceIo};
use crate::synth::{Generator, Spec, Step};

/// The field a source writes its value into, and a sink reads for gap
/// detection. One name, so a generic node between them needs no configuration
/// to find the payload.
pub const VALUE_FIELD: &str = "value";

/// The monotonically increasing emission number, carried on every Event so a
/// consumer can detect a lost or reordered Event without trusting timestamps.
pub const SEQ_FIELD: &str = "seq";

/// The default Type a source emits and a sink accepts.
pub const DEFAULT_TYPE: &str = "signal";

/// One nanosecond-per-millisecond, the default spacing between generated
/// Events. Timestamps are SYNTHETIC (`start_ts + i * ts_step`) rather than wall
/// clock: the frontier merges on timestamp, so a wall-clock source would make
/// the interleaving of a multi-source graph depend on scheduling, and a test
/// that asserts on order would be flaky by construction.
pub const DEFAULT_TS_STEP_NS: i64 = 1_000_000;

// -- source -------------------------------------------------------------------

/// A service that drives a [`synth`](crate::synth) series onto the bus.
pub struct SignalSource {
    /// The Type (measurement) emitted.
    output: String,
    /// Tagged on every Event, so a fan-in graph can tell its sources apart.
    id: String,
    spec: Spec,
    start_ts: i64,
    ts_step: i64,
}

impl SignalSource {
    pub fn new(id: &str, output: &str, spec: Spec) -> SignalSource {
        SignalSource {
            output: output.to_string(),
            id: id.to_string(),
            spec,
            start_ts: 0,
            ts_step: DEFAULT_TS_STEP_NS,
        }
    }

    /// Override the synthetic timestamp base and spacing. A `ts_step` below 1 is
    /// clamped to 1: two Events at the same timestamp would make the frontier's
    /// ordering arbitrary, which is exactly the non-determinism synthetic
    /// timestamps exist to avoid.
    pub fn with_timestamps(mut self, start_ts: i64, ts_step: i64) -> SignalSource {
        self.start_ts = start_ts;
        self.ts_step = ts_step.max(1);
        self
    }

    /// The Event for emission `i`.
    fn event(&self, i: u64, value: f64) -> Event {
        // Saturating: a caller can configure a huge start_ts and a long run, and
        // a wrapped timestamp would silently reorder the stream.
        let ts = self
            .start_ts
            .saturating_add((i as i64).saturating_mul(self.ts_step));
        Event::new(&self.output, ts)
            .tag("source", &self.id)
            .field(VALUE_FIELD, Value::Float(value))
            .field(SEQ_FIELD, Value::Int(i as i64))
    }
}

impl Service for SignalSource {
    fn ports(&self) -> Ports {
        Ports {
            inputs: Vec::new(),
            outputs: vec![self.output.clone()],
        }
    }

    fn spawn(
        self: Box<Self>,
        io: ServiceIo,
        mut shutdown: watch::Receiver<bool>,
    ) -> JoinHandle<()> {
        let tx = io.emit;
        tokio::spawn(async move {
            let mut gen = Generator::new(self.spec.clone());
            let pacing = gen.pacing();
            // `by_ref`: the loop consumes the series but the generator is
            // still needed afterwards for its emission count.
            for step in gen.by_ref() {
                match step {
                    Step::Done => {
                        tracing::debug!(source = %self.id, emitted = gen.emitted(), "signal source finished");
                        return;
                    }
                    Step::Fail(why) => {
                        // A source that fails ends its lane. The graph keeps
                        // running on whatever other lanes remain — that is the
                        // behaviour a fault-injection test is there to pin.
                        tracing::error!(source = %self.id, "SIGNAL_SOURCE.FAILED: {why}");
                        return;
                    }
                    Step::Stall => {
                        // Alive, silent, forever — the half-open case. Hold the
                        // sender so the lane stays OPEN rather than closing,
                        // and still honour shutdown so Ctrl-C is not wedged.
                        tracing::warn!(source = %self.id, "SIGNAL_SOURCE.STALLED: producing nothing, staying alive");
                        let _held = tx;
                        let _ = shutdown.changed().await;
                        return;
                    }
                    Step::Emit { i, value } => {
                        if !pacing.is_zero() {
                            tokio::select! {
                                _ = shutdown.changed() => return,
                                _ = tokio::time::sleep(pacing) => {}
                            }
                        }
                        let ev = self.event(i, value);
                        tokio::select! {
                            _ = shutdown.changed() => return,
                            r = tx.send(ev) => if r.is_err() { return },
                        }
                    }
                }
            }
        })
    }
}

// -- transform ----------------------------------------------------------------

/// The generic one-in-one-out transform: read a numeric field, apply an affine
/// function, emit it under a new Type.
///
/// Deliberately the dullest possible node. Its job is to be the *middle* of a
/// graph so a topology can be built and asserted without borrowing a node from
/// some application — which is what made every kernel test reach for a moving
/// average and drag a domain into the kernel with it.
///
/// Tags and timestamp pass through unchanged, so a downstream sink can still
/// attribute an Event to its source and detect gaps: a transform must not
/// destroy the provenance the kernel relies on.
pub struct Map {
    input: String,
    output: String,
    field: String,
    scale: f64,
    offset: f64,
}

impl Map {
    pub fn new(input: &str, output: &str, field: &str, scale: f64, offset: f64) -> Map {
        Map {
            input: input.into(),
            output: output.into(),
            field: field.into(),
            scale,
            offset,
        }
    }

    /// The identity transform — a pure relay, for testing topology alone.
    pub fn relay(input: &str, output: &str) -> Map {
        Map::new(input, output, VALUE_FIELD, 1.0, 0.0)
    }
}

impl Node for Map {
    fn ports(&self) -> Ports {
        Ports::new(&[&self.input], &[&self.output])
    }

    /// A pure function of one Event: rebuilding it loses nothing, so it is safe
    /// to restart. (The sink deliberately does NOT opt in — its counters ARE
    /// its state, and resetting them would silently falsify what it reports.)
    fn recovery(&self) -> crate::dataflow::supervision::Recovery {
        crate::dataflow::supervision::Recovery::STATELESS
    }

    fn handle(&mut self, ev: &Event, out: &mut Vec<Event>) {
        // A malformed Event contributes nothing rather than a NaN that would
        // poison everything downstream of it.
        let Some(v) = ev.get_f64(&self.field) else {
            return;
        };
        let mapped = v * self.scale + self.offset;
        if !mapped.is_finite() {
            tracing::warn!(node = %self.output, "MAP.NON_FINITE: dropped");
            return;
        }
        let mut next = Event::new(&self.output, ev.ts).field(VALUE_FIELD, Value::Float(mapped));
        next.tags = ev.tags.clone();
        // Carry the sequence so gap/duplicate detection survives a hop.
        if let Some(seq) = ev.get_int(SEQ_FIELD) {
            next = next.field(SEQ_FIELD, Value::Int(seq));
        }
        out.push(next);
    }
}

// -- sink ---------------------------------------------------------------------

/// What a [`SignalSink`] observed. Enough to assert that a graph delivered what
/// its sources produced, and in what order.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SinkStats {
    /// Total Events accepted.
    pub received: u64,
    /// Per input Type, so a fan-in sink can be checked source by source.
    pub by_type: BTreeMap<String, u64>,
    /// Timestamp span of what arrived.
    pub first_ts: Option<i64>,
    pub last_ts: Option<i64>,
    /// Events that arrived with a timestamp at or before their predecessor.
    /// The frontier orders the stream, so a non-zero count here is a kernel
    /// defect, not a workload property — which is why it is counted rather
    /// than tolerated silently.
    pub out_of_order: u64,
    /// Breaks in a source's `seq` run, counted per `source` tag. A duplicate
    /// delivery shows up here too (the seq goes backwards), which is what makes
    /// a diamond-shaped graph testable.
    pub gaps: u64,
    /// Duplicate `(source, seq)` pairs — the fan-in/diamond failure mode.
    pub duplicates: u64,
    /// The most recent Events, newest last, capped at the configured `keep`.
    pub last: VecDeque<Event>,
}

/// A shared handle to a sink's counters, readable while the graph runs.
pub type Stats = Arc<Mutex<SinkStats>>;

/// A node with no outputs that counts what reaches it.
pub struct SignalSink {
    accepts: Vec<String>,
    keep: usize,
    stats: Stats,
    /// Per `source` tag: the highest seq seen, for gap and duplicate detection.
    seen: BTreeMap<String, i64>,
    /// Every `(source, seq)` already accepted — the duplicate check. Bounded by
    /// `keep` is not enough (a duplicate can arrive much later), so this is
    /// bounded by the run instead; a sink is a test fixture, not a long-lived
    /// production component.
    seen_pairs: std::collections::HashSet<(String, i64)>,
}

impl SignalSink {
    pub fn new(accepts: &[&str], keep: usize) -> SignalSink {
        SignalSink {
            accepts: accepts.iter().map(|s| s.to_string()).collect(),
            keep,
            stats: Stats::default(),
            seen: BTreeMap::new(),
            seen_pairs: std::collections::HashSet::new(),
        }
    }

    /// A handle to this sink's counters. Cloneable, and readable while the
    /// graph runs — this is how a sink is observed from outside the kernel.
    pub fn stats(&self) -> Stats {
        Arc::clone(&self.stats)
    }
}

impl Node for SignalSink {
    fn ports(&self) -> Ports {
        Ports {
            inputs: self.accepts.clone(),
            outputs: Vec::new(),
        }
    }

    fn handle(&mut self, ev: &Event, _out: &mut Vec<Event>) {
        let source = ev
            .tags
            .get("source")
            .cloned()
            .unwrap_or_else(|| "-".to_string());
        let seq = ev.get_int(SEQ_FIELD);

        let mut s = match self.stats.lock() {
            Ok(s) => s,
            // A poisoned counter must not take the graph down with it: the
            // stats are an observation, not the workload.
            Err(poisoned) => poisoned.into_inner(),
        };
        s.received += 1;
        *s.by_type.entry(ev.measurement.clone()).or_insert(0) += 1;
        if s.first_ts.is_none() {
            s.first_ts = Some(ev.ts);
        }
        if s.last_ts.is_some_and(|prev| ev.ts <= prev) {
            s.out_of_order += 1;
        }
        s.last_ts = Some(ev.ts);

        if let Some(seq) = seq {
            if !self.seen_pairs.insert((source.clone(), seq)) {
                s.duplicates += 1;
            } else if let Some(prev) = self.seen.get(&source) {
                if seq > prev + 1 {
                    s.gaps += 1;
                }
            }
            let hi = self.seen.entry(source).or_insert(seq);
            *hi = (*hi).max(seq);
        }

        if self.keep > 0 {
            s.last.push_back(ev.clone());
            while s.last.len() > self.keep {
                s.last.pop_front();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dataflow::graph::GraphBuilder;
    use crate::dataflow::runtime::Runtime;
    use crate::synth::Wave;

    /// The Events the graph carried, ignoring the kernel's own `node_metrics`
    /// telemetry — observability must never change what a test observes.
    fn signals(log: &[Event]) -> Vec<&Event> {
        log.iter()
            .filter(|e| e.measurement == DEFAULT_TYPE)
            .collect()
    }

    fn source(id: &str, count: u64) -> SignalSource {
        SignalSource::new(id, DEFAULT_TYPE, Spec::finite(Wave::Ramp, count))
    }

    /// Rung 1: a source alone. It emits its whole series onto the bus, in order,
    /// with the Type and tags it declared — before any consumer exists.
    #[tokio::test]
    async fn a_source_alone_emits_its_series_in_order() {
        let src = source("gen", 5);
        assert_eq!(src.ports().outputs, vec![DEFAULT_TYPE]);
        assert!(src.ports().inputs.is_empty(), "a source consumes nothing");

        // An empty graph: the source's Events flow and are logged, reaching no
        // node. A source is useful on its own — that is what makes rung 2's
        // addition an isolated change.
        let rt = Runtime::start(
            vec![("gen".into(), Box::new(src))],
            GraphBuilder::new().build().unwrap(),
        );
        let log = rt.run_to_completion().await;

        let log = signals(&log);
        assert_eq!(log.len(), 5, "every generated Event reached the bus");
        for (i, ev) in log.iter().enumerate() {
            assert_eq!(ev.measurement, DEFAULT_TYPE);
            assert_eq!(ev.tags.get("source").map(String::as_str), Some("gen"));
            assert_eq!(ev.get_int(SEQ_FIELD), Some(i as i64));
            assert_eq!(ev.ts, i as i64 * DEFAULT_TS_STEP_NS, "synthetic, spaced");
        }
    }

    /// Rung 2: add ONE node — the sink — and wire it. Everything rung 1 asserted
    /// must still hold, and now the sink has seen the whole series.
    #[tokio::test]
    async fn adding_a_sink_receives_the_whole_series() {
        let sink = SignalSink::new(&[DEFAULT_TYPE], 2);
        let stats = sink.stats();

        let rt = Runtime::start(
            vec![("gen".into(), Box::new(source("gen", 5)))],
            GraphBuilder::new().node("sink", sink).build().unwrap(),
        );
        let log = rt.run_to_completion().await;

        assert_eq!(
            signals(&log).len(),
            5,
            "a sink emits nothing, so the signal stream is unchanged"
        );

        let s = stats.lock().unwrap();
        assert_eq!(s.received, 5);
        assert_eq!(s.by_type.get(DEFAULT_TYPE), Some(&5));
        assert_eq!(s.first_ts, Some(0));
        assert_eq!(s.last_ts, Some(4 * DEFAULT_TS_STEP_NS));
        assert_eq!(s.out_of_order, 0, "the frontier delivered in order");
        assert_eq!(s.gaps, 0, "nothing lost");
        assert_eq!(s.duplicates, 0, "nothing delivered twice");
        assert_eq!(s.last.len(), 2, "keep=2 retains only the newest two");
        assert_eq!(s.last.back().unwrap().get_int(SEQ_FIELD), Some(4));
    }

    /// A sink accepts only its declared Types — the wiring contract, enforced by
    /// the same Ports the builder type-checks against.
    #[test]
    fn a_sink_declares_what_it_accepts_and_emits_nothing() {
        let sink = SignalSink::new(&["a", "b"], 0);
        let ports = sink.ports();
        assert!(ports.accepts("a") && ports.accepts("b"));
        assert!(!ports.accepts("c"));
        assert!(ports.outputs.is_empty(), "a sink is the end of the line");
    }

    /// The counters exist to make failures visible: a duplicate delivery and a
    /// lost Event must each be *counted*, not silently absorbed.
    #[test]
    fn the_sink_counts_duplicates_gaps_and_disorder() {
        let mut sink = SignalSink::new(&[DEFAULT_TYPE], 0);
        let stats = sink.stats();
        let ev = |seq: i64, ts: i64| {
            Event::new(DEFAULT_TYPE, ts)
                .tag("source", "gen")
                .field(SEQ_FIELD, Value::Int(seq))
        };
        let mut out = Vec::new();
        sink.handle(&ev(0, 0), &mut out);
        sink.handle(&ev(1, 10), &mut out);
        sink.handle(&ev(1, 20), &mut out); // the same Event delivered twice
        sink.handle(&ev(4, 30), &mut out); // 2 and 3 never arrived
        sink.handle(&ev(5, 30), &mut out); // no timestamp progress

        let s = stats.lock().unwrap();
        assert_eq!(s.received, 5, "everything that arrived is counted");
        assert_eq!(s.duplicates, 1);
        assert_eq!(s.gaps, 1);
        assert_eq!(s.out_of_order, 1);
        assert!(out.is_empty(), "a sink never emits");
    }

    /// A STALLED source is alive, silent, and holds its lane open forever — the
    /// half-open case. Before `run_until_shutdown` there was no way to end such
    /// a run at all, so this test could not be written. Now the stop signal ends
    /// it through the ordinary drain path, and everything produced before the
    /// stall is still delivered rather than dropped with the buffered tier.
    #[tokio::test]
    async fn a_stalled_source_is_ended_by_the_stop_signal_without_losing_events() {
        let spec = Spec {
            faults: crate::synth::Faults {
                stall_after: Some(3),
                ..Default::default()
            },
            ..Spec::finite(Wave::Ramp, 100)
        };
        let sink = SignalSink::new(&[DEFAULT_TYPE], 0);
        let stats = sink.stats();
        let rt = Runtime::start(
            vec![(
                "gen".into(),
                Box::new(SignalSource::new("gen", DEFAULT_TYPE, spec)),
            )],
            GraphBuilder::new().node("sink", sink).build().unwrap(),
        );

        let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
        let run = tokio::spawn(rt.run_until_shutdown(stop_rx));

        // Let it settle into the stall: the source has produced everything it
        // ever will, and the loop is idling on a lane that will never close.
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(!run.is_finished(), "a stalled lane never ends on its own");

        stop_tx.send(true).unwrap();
        let log = tokio::time::timeout(std::time::Duration::from_secs(5), run)
            .await
            .expect("the stop signal ends the run")
            .expect("the run task did not panic");

        assert_eq!(
            signals(&log).len(),
            3,
            "all three pre-stall Events flowed — a graceful stop is not an abort"
        );
        let s = stats.lock().unwrap();
        assert_eq!(s.received, 3, "including the one held behind the watermark");
        assert_eq!(s.gaps, 0);
        assert_eq!(s.duplicates, 0);
    }

    /// An injected fault ends the source's lane rather than wedging it, and what
    /// was produced before the fault still reaches the sink.
    #[tokio::test]
    async fn a_source_that_fails_delivers_what_it_produced_first() {
        let spec = Spec {
            faults: crate::synth::Faults {
                error_after: Some(3),
                ..Default::default()
            },
            ..Spec::finite(Wave::Ramp, 100)
        };
        let sink = SignalSink::new(&[DEFAULT_TYPE], 0);
        let stats = sink.stats();
        let rt = Runtime::start(
            vec![(
                "gen".into(),
                Box::new(SignalSource::new("gen", DEFAULT_TYPE, spec)),
            )],
            GraphBuilder::new().node("sink", sink).build().unwrap(),
        );
        rt.run_to_completion().await;

        assert_eq!(
            stats.lock().unwrap().received,
            3,
            "the three before the fault"
        );
    }
}
