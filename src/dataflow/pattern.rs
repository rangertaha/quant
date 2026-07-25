//! **The source-and-sink pattern**, built from kernel primitives only.
//!
//! ```text
//!                    ┌───────────────┐
//!                    │   BOUNDARY    │  one adapter, two faces
//!                    └───────────────┘
//!                      in │      ▲ out
//!                         ▼      │
//!                   ┌───┐   ┌───┐
//!                   │ I │──▶│ S │        I = derive, S = decide
//!                   └───┘   └───┘
//!                    ▲ │     ▲ │
//!                    │ ▼     │ ▼
//!                     ┌───────┐
//!                     │   C   │          both directions:
//!                     └───────┘          control down, status up
//! ```
//!
//! ## Why the boundary is two nodes and not one
//!
//! Drawn as a single component the shape is a **cycle** — boundary → derive →
//! decide → boundary — and [`GraphBuilder`](crate::dataflow::graph::GraphBuilder)
//! rejects cycles: it topologically sorts and refuses anything that will not
//! sort. That is exactly why `fill` re-entry exists in the runtime, feeding
//! results back as *external inputs* rather than along an edge. Re-entry is not
//! a feature; it is a workaround for expressing a loop in a DAG.
//!
//! Split the boundary into its **ingress** and **egress** faces and the loop
//! disappears: `in → I → S → out` is a genuine DAG, the sort succeeds, and a
//! result arriving from the outside world enters at the ingress face like any
//! other input. The two faces are one adapter — the same connection, read and
//! written — which is why they belong to one component conceptually and two
//! nodes structurally.
//!
//! ## Why control reaches every node without edges
//!
//! [`Graph::run`](crate::dataflow::graph::Graph::run) seeds every external Event
//! into **every node whose Ports accept its Type**. So a control Event reaches
//! all of `I`, `S` and the boundary by declaring the Type, with no wiring at
//! all — and adding a node later does not mean remembering to wire control to
//! it. Control flows by *interest*, data flows by *edges*.
//!
//! Everything here is domain-free: it is the shape, not an application of it.

use crate::dataflow::event::{Event, Value};
use crate::dataflow::node::{Node, Ports};

/// The Type an ingress face emits and a derive node consumes.
pub const OBSERVATION: &str = "observation";
/// What a derive node produces.
pub const DERIVED: &str = "derived";
/// What a decide node produces — the thing the egress face acts on.
pub const INTENT: &str = "intent";
/// What the outside world reports back, entering at the ingress face.
pub const RESULT: &str = "result";
/// Control, travelling DOWN: reaches every node that declares an interest.
pub const CONTROL: &str = "control";
/// Status, travelling UP: what a node reports back to the controller.
///
/// The arrows between the controller and every other node point BOTH ways.
/// Commands go down; what happened goes back up. A controller that can only
/// speak is not a control plane — it cannot know whether anything obeyed, which
/// is exactly what the halt deadline has to check.
pub const STATUS: &str = "status";

/// A node that stops acting when it has seen a `control` Event carrying
/// `halt = true`, and reports what it did either way.
///
/// This is the pattern's point about control: a node does not need an edge from
/// the controller, and it does not need to be told twice. It declares `control`
/// among its inputs and the kernel delivers.
pub struct Gated {
    input: String,
    output: String,
    halted: bool,
    /// Events passed through before the halt, for assertions.
    seen: u64,
}

impl Gated {
    pub fn new(input: &str, output: &str) -> Gated {
        Gated {
            input: input.into(),
            output: output.into(),
            halted: false,
            seen: 0,
        }
    }

    pub fn halted(&self) -> bool {
        self.halted
    }

    pub fn seen(&self) -> u64 {
        self.seen
    }
}

impl Node for Gated {
    fn ports(&self) -> Ports {
        // `control` is an INPUT like any other, and `status` an OUTPUT. That is
        // the whole mechanism in both directions.
        Ports::new(&[&self.input, CONTROL], &[&self.output, STATUS])
    }

    fn handle(&mut self, ev: &Event, out: &mut Vec<Event>) {
        if ev.measurement == CONTROL {
            // A control Event that does not say to halt is not a halt. Reading
            // "any control message means stop" is how a heartbeat or a resume
            // shuts a system down.
            if ev.get_int("halt") == Some(1) {
                self.halted = true;
                // Report back. The controller cannot otherwise tell the
                // difference between "everyone halted" and "nobody heard me",
                // and that difference is what a halt deadline exists to
                // measure.
                out.push(
                    Event::new(STATUS, ev.ts)
                        .tag("state", "halted")
                        .field("seen", Value::Int(self.seen as i64)),
                );
            }
            return;
        }
        if self.halted {
            return;
        }
        self.seen += 1;
        let mut next = Event::new(&self.output, ev.ts);
        next.tags = ev.tags.clone();
        if let Some(v) = ev.get_f64("value") {
            next = next.field("value", Value::Float(v));
        }
        out.push(next);
    }
}

/// The controller: hears every node's status, and is the only minter of
/// control.
///
/// It has no edges to anything. Control reaches nodes because they declare an
/// interest in it; status reaches the controller because IT declares an
/// interest, and the runtime re-enters `status` the way it already re-enters a
/// result. Neither direction is wired, so adding a node later cannot mean
/// forgetting to connect it to control.
pub struct Controller {
    heard: Vec<String>,
}

impl Default for Controller {
    fn default() -> Self {
        Controller::new()
    }
}

impl Controller {
    pub fn new() -> Controller {
        Controller { heard: Vec::new() }
    }

    /// The states reported back so far — what a halt deadline would check.
    pub fn heard(&self) -> &[String] {
        &self.heard
    }
}

impl Node for Controller {
    fn ports(&self) -> Ports {
        Ports::new(&[STATUS], &[CONTROL])
    }

    fn handle(&mut self, ev: &Event, _out: &mut Vec<Event>) {
        if let Some(state) = ev.tags.get("state") {
            self.heard.push(state.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dataflow::graph::GraphBuilder;

    fn observation(ts: i64, v: f64) -> Event {
        Event::new(OBSERVATION, ts).field("value", Value::Float(v))
    }

    fn control(ts: i64, halt: bool) -> Event {
        Event::new(CONTROL, ts).field("halt", Value::Int(i64::from(halt)))
    }

    /// The pattern builds and runs: ingress → derive → decide → egress.
    ///
    /// The load-bearing claim is that this SORTS. Drawn with one boundary
    /// component it is a cycle and the builder refuses it; split into two faces
    /// it is a DAG.
    #[test]
    fn the_split_boundary_makes_the_loop_a_dag() {
        let mut g = GraphBuilder::new()
            .node("derive", Gated::new(OBSERVATION, DERIVED))
            .node("decide", Gated::new(DERIVED, INTENT))
            .node("egress", Gated::new(INTENT, RESULT))
            .edge("derive", "decide")
            .edge("decide", "egress")
            .build()
            .expect("in → I → S → out is acyclic and must build");

        let log = g.run(vec![observation(1, 10.0), observation(2, 20.0)]);
        let of = |m: &str| log.iter().filter(|e| e.measurement == m).count();
        assert_eq!(of(DERIVED), 2, "derive ran");
        assert_eq!(of(INTENT), 2, "decide ran");
        assert_eq!(of(RESULT), 2, "the egress face acted");
    }

    /// Closing the loop with an EDGE is refused — which is the thing the split
    /// exists to avoid, and the reason runtime re-entry was invented.
    #[test]
    fn closing_the_loop_with_an_edge_is_refused() {
        let built = GraphBuilder::new()
            .node("boundary", Gated::new(RESULT, OBSERVATION))
            .node("derive", Gated::new(OBSERVATION, DERIVED))
            .node("decide", Gated::new(DERIVED, RESULT))
            .edge("boundary", "derive")
            .edge("derive", "decide")
            .edge("decide", "boundary")
            .build();
        assert!(
            built.is_err(),
            "a single boundary component makes this a cycle; the builder must refuse it"
        );
    }

    /// Control reaches every node WITHOUT an edge, because delivery is by
    /// declared interest. Adding a node later cannot mean forgetting to wire
    /// control to it.
    #[test]
    fn one_control_event_halts_every_node_with_no_wiring() {
        let mut g = GraphBuilder::new()
            .node("derive", Gated::new(OBSERVATION, DERIVED))
            .node("decide", Gated::new(DERIVED, INTENT))
            .node("egress", Gated::new(INTENT, RESULT))
            .edge("derive", "decide")
            .edge("decide", "egress")
            .build()
            .expect("builds");

        g.run(vec![observation(1, 10.0)]);
        // Note: NO edge from any controller to any of these nodes.
        g.run(vec![control(2, true)]);
        let after = g.run(vec![observation(3, 30.0)]);

        assert!(
            !after.iter().any(|e| e.measurement == RESULT),
            "nothing reached the egress face after the halt: {after:?}"
        );
        assert!(
            !after.iter().any(|e| e.measurement == DERIVED),
            "the halt reached the FIRST node too, not just the last"
        );
    }

    /// The other direction: a halted node REPORTS, so the controller can tell
    /// "everyone stopped" from "nobody heard me". That distinction is the whole
    /// job of a halt deadline.
    #[test]
    fn every_halted_node_reports_back_up() {
        let mut g = GraphBuilder::new()
            .node("derive", Gated::new(OBSERVATION, DERIVED))
            .node("decide", Gated::new(DERIVED, INTENT))
            .node("egress", Gated::new(INTENT, RESULT))
            .edge("derive", "decide")
            .edge("decide", "egress")
            .build()
            .expect("builds");

        g.run(vec![observation(1, 10.0)]);
        let out = g.run(vec![control(2, true)]);

        let reports: Vec<&Event> = out.iter().filter(|e| e.measurement == STATUS).collect();
        assert_eq!(reports.len(), 3, "all three reported: {out:?}");
        for r in reports {
            assert_eq!(r.tags.get("state").map(String::as_str), Some("halted"));
        }
    }

    /// A control Event that does not say to halt is not a halt. Treating any
    /// control message as a stop is how a heartbeat shuts a system down.
    #[test]
    fn a_control_event_that_is_not_a_halt_changes_nothing() {
        let mut g = GraphBuilder::new()
            .node("derive", Gated::new(OBSERVATION, DERIVED))
            .build()
            .expect("builds");
        g.run(vec![control(1, false)]);
        let after = g.run(vec![observation(2, 5.0)]);
        assert_eq!(
            after.iter().filter(|e| e.measurement == DERIVED).count(),
            1,
            "still running after a non-halt control Event"
        );
    }
}
