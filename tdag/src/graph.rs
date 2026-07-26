//! The kernel: wire a set of [`Node`]s into a typed DAG, then stream Events
//! through it.
//!
//! [`GraphBuilder::build`] is the whole safety story in one place. It:
//!   1. **type-checks every edge** — an edge `from → to` is legal only if a Type
//!      `from` emits is a Type `to` accepts, so an illegal wire (a strategy
//!      straight to a broker) is rejected here, before anything runs;
//!   2. **rejects cycles** — the graph must be acyclic;
//!   3. **topologically sorts** — giving the deterministic execution order.
//!
//! [`Graph::run`] then pushes a batch of external Events in and returns the
//! **EventLog**: every Event that flowed, in order. That log is the system's
//! source of truth — replaying it reproduces the run exactly.

use std::collections::VecDeque;

use crate::event::Event;
use crate::node::{Node, Ports};

/// Why a graph would not wire up.
#[derive(Debug, thiserror::Error, PartialEq)]
pub enum BuildError {
    #[error("GRAPH.DUPLICATE_NODE: '{0}' is defined twice")]
    DuplicateNode(String),
    #[error("GRAPH.UNKNOWN_NODE: edge references '{0}', which is not a node")]
    UnknownNode(String),
    /// The load-bearing check: `from` emits nothing `to` accepts. This is what
    /// keeps a `Target` from ever reaching a node that consumes `ApprovedOrder`.
    #[error(
        "GRAPH.TYPE_MISMATCH: edge '{from}' → '{to}' — '{from}' emits {from_outputs:?} \
         but '{to}' accepts {to_inputs:?}; no Type in common"
    )]
    TypeMismatch {
        from: String,
        to: String,
        from_outputs: Vec<String>,
        to_inputs: Vec<String>,
    },
    #[error("GRAPH.CYCLE: the wiring is not acyclic ({0} node(s) could not be ordered)")]
    Cycle(usize),
}

struct Spec {
    id: String,
    node: Box<dyn Node>,
    ports: Ports,
}

/// Declaratively assemble nodes and the edges between them, then [`build`] a
/// validated [`Graph`]. In the full system these specs are reconciled from the
/// entity DB; here they are added in code.
///
/// [`build`]: GraphBuilder::build
#[derive(Default)]
pub struct GraphBuilder {
    specs: Vec<Spec>,
    edges: Vec<(String, String)>,
}

impl GraphBuilder {
    pub fn new() -> Self {
        GraphBuilder::default()
    }

    /// Add a node under a unique `id`.
    pub fn node(mut self, id: impl Into<String>, node: impl Node + 'static) -> Self {
        let ports = node.ports();
        self.specs.push(Spec {
            id: id.into(),
            node: Box::new(node),
            ports,
        });
        self
    }

    /// Declare that `to` depends on `from` (an edge `from → to`).
    pub fn edge(mut self, from: impl Into<String>, to: impl Into<String>) -> Self {
        self.edges.push((from.into(), to.into()));
        self
    }

    /// Validate (types + acyclicity) and produce a runnable [`Graph`].
    pub fn build(self) -> Result<Graph, BuildError> {
        let n = self.specs.len();

        // id -> index, rejecting duplicates.
        let mut index = std::collections::HashMap::new();
        for (i, s) in self.specs.iter().enumerate() {
            if index.insert(s.id.clone(), i).is_some() {
                return Err(BuildError::DuplicateNode(s.id.clone()));
            }
        }

        // Resolve + dedupe edges; type-check each.
        let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
        let mut in_deg = vec![0usize; n];
        let mut seen = std::collections::HashSet::new();
        for (from, to) in &self.edges {
            let fi = *index
                .get(from)
                .ok_or_else(|| BuildError::UnknownNode(from.clone()))?;
            let ti = *index
                .get(to)
                .ok_or_else(|| BuildError::UnknownNode(to.clone()))?;
            if !seen.insert((fi, ti)) {
                continue; // a duplicate edge is a no-op, not a second dependency
            }
            // THE type check: some Type `from` emits must be a Type `to` accepts.
            let fp = &self.specs[fi].ports;
            let tp = &self.specs[ti].ports;
            if !fp.outputs.iter().any(|m| tp.accepts(m)) {
                return Err(BuildError::TypeMismatch {
                    from: from.clone(),
                    to: to.clone(),
                    from_outputs: fp.outputs.clone(),
                    to_inputs: tp.inputs.clone(),
                });
            }
            adj[fi].push(ti);
            in_deg[ti] += 1;
        }

        // Kahn's algorithm — topological order, or a cycle.
        let mut queue: VecDeque<usize> = (0..n).filter(|&i| in_deg[i] == 0).collect();
        let mut order = Vec::with_capacity(n);
        let mut deg = in_deg.clone();
        while let Some(u) = queue.pop_front() {
            order.push(u);
            for &v in &adj[u] {
                deg[v] -= 1;
                if deg[v] == 0 {
                    queue.push_back(v);
                }
            }
        }
        if order.len() != n {
            return Err(BuildError::Cycle(n - order.len()));
        }

        let ports: Vec<Ports> = self.specs.iter().map(|s| s.ports.clone()).collect();
        let ids: Vec<String> = self.specs.iter().map(|s| s.id.clone()).collect();
        let nodes: Vec<Box<dyn Node>> = self.specs.into_iter().map(|s| s.node).collect();
        let stats = vec![NodeStats::default(); nodes.len()];
        Ok(Graph {
            health: vec![crate::supervision::Health::Ok; nodes.len()],
            ids,
            nodes,
            ports,
            stats,
            adj,
            order,
        })
    }
}

/// Per-node collar counters — deterministic (event counts, no clocks), so they
/// can ride in the EventLog without breaking replay equality.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct NodeStats {
    /// Events this node handled.
    pub events_in: u64,
    /// Events this node emitted.
    pub events_out: u64,
    /// Events this node PANICKED on. Quarantined by `run`: the event is
    /// skipped and the graph continues, so a compiled node's bug degrades one
    /// pipeline instead of stopping every pipeline. Non-zero means the node's
    /// internal state may be inconsistent — treat it as needing a restart.
    pub panics: u64,
}

/// A validated, runnable dataflow graph.
pub struct Graph {
    /// Supervision state per node, parallel to `nodes`. A node that fails is
    /// detached here rather than being called again forever — the kernel keeps
    /// running either way.
    health: Vec<crate::supervision::Health>,
    /// Node ids, parallel to `nodes` — the identity live mutation keys on.
    ids: Vec<String>,
    nodes: Vec<Box<dyn Node>>,
    ports: Vec<Ports>,
    /// The metrics collar: one counter set per node, updated by `run`.
    stats: Vec<NodeStats>,
    /// Out-neighbours by node index.
    adj: Vec<Vec<usize>>,
    /// Topological execution order.
    order: Vec<usize>,
}

impl std::fmt::Debug for Graph {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // `dyn Node` is not Debug; summarise the structure instead.
        f.debug_struct("Graph")
            .field("nodes", &self.nodes.len())
            .field("order", &self.order)
            .finish()
    }
}

impl Graph {
    /// Push a batch of external Events in and return the **EventLog** — every
    /// Event emitted by any node, in execution order.
    ///
    /// Each input is delivered to **every node whose Ports accept its
    /// measurement** — not just in-degree-0 entries. A node may consume a
    /// service's Type *and* have upstream edges (an SMA fed live ticks plus a
    /// script's synthetic ticks); keying delivery on in-degree would silently
    /// starve it of the external feed. Outputs then flow downstream along the
    /// edges. Deterministic: topological order + FIFO queues, no clock, no
    /// concurrency.
    ///
    /// Inputs **stream**: each one travels from the first node to the last, and
    /// everything it causes settles, before the next one is seeded. See
    /// [`stream`](Self::stream) for why that ordering is the one that matters —
    /// and note it changes nothing for a round holding a single Event, which is
    /// what the frontier normally releases.
    pub fn run(&mut self, inputs: Vec<Event>) -> Vec<Event> {
        let mut log = Vec::new();
        for ev in inputs {
            self.stream(ev, &mut log);
        }
        log
    }

    /// Push ONE Event and everything it causes all the way through the graph,
    /// before the next Event starts.
    ///
    /// The alternative — drain every Event through node 1, then every Event
    /// through node 2 — is a batched sweep, and it reorders effects ACROSS
    /// Events: at a node where two branches meet, it arrives as `p1, p2, q1,
    /// q2`, both of one branch's outputs before either of the other's. Anything
    /// pairing the branches up then pairs Event 1's main path with Event 2's
    /// skip path, silently. Streaming keeps one Event's effects together, which
    /// is the ordering a reader assumes.
    ///
    /// For a round holding ONE Event — the common case, since the frontier
    /// releases one timestamp tier at a time — the two are identical.
    fn stream(&mut self, input: Event, log: &mut Vec<Event>) {
        let n = self.nodes.len();
        let mut queues: Vec<VecDeque<Event>> = vec![VecDeque::new(); n];

        // Seed: an external Event enters at every node that accepts its Type.
        for ((queue, ports), health) in queues.iter_mut().zip(&self.ports).zip(&self.health) {
            if health.attached() && ports.accepts(&input.measurement) {
                queue.push_back(input.clone());
            }
        }

        let order = self.order.clone();
        for i in order {
            // A detached node takes no further part: nothing is delivered to it
            // and it is never called again. Without this, a node that panics on
            // every Event would be invoked forever, once per Event, for the
            // life of the process.
            if !self.health[i].attached() {
                queues[i].clear();
                continue;
            }
            // Drain everything queued for this node (populated by upstream nodes,
            // which come earlier in topological order).
            let batch: Vec<Event> = queues[i].drain(..).collect();
            for ev in &batch {
                let mut out = Vec::new();
                // QUARANTINE: a compiled node's `handle` returns no Result and
                // is not sandboxed, so a panic would otherwise unwind out of
                // `run` and take the whole round (and the runtime task) with it
                // — one bad node stopping every other pipeline. Catch it, drop
                // just this event, and keep the DAG running, mirroring what a
                // scripted node already does with a script error.
                //
                // Deterministic: the same input panics the same way, so a
                // replay skips the same event. State inside the panicking node
                // may be inconsistent afterwards, which is why the panic is
                // counted and logged loudly rather than silently swallowed.
                let handled = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    self.nodes[i].handle(ev, &mut out);
                }));
                if handled.is_err() {
                    crate::telemetry::node_panic(&self.ids[i]);
                    self.stats[i].panics += 1;
                    // Detect -> act on the declared policy -> report. The
                    // policy decides between "detach now" (the default, for a
                    // node whose state matters) and "degrade until the failure
                    // budget runs out".
                    let policy = self.nodes[i].recovery();
                    self.health[i] = self.health[i].after_failure(policy);
                    match &self.health[i] {
                        crate::supervision::Health::Removed { reason, failures } => {
                            tracing::error!(
                                node = %self.ids[i],
                                event_type = %ev.measurement,
                                failures = failures,
                                reason = reason.as_str(),
                                "NODE.REMOVED: node panicked and was detached — it \
                                 receives no further Events; the graph continues"
                            );
                        }
                        health => {
                            tracing::error!(
                                node = %self.ids[i],
                                event_type = %ev.measurement,
                                failures = health.failures(),
                                "NODE.PANIC: node panicked handling an event — event \
                                 skipped, graph continues (node state may be \
                                 inconsistent; awaiting restart)"
                            );
                        }
                    }
                    if !self.health[i].attached() {
                        // Drop whatever else was queued for it: those Events
                        // would be delivered to a node the kernel has given up
                        // on.
                        queues[i].clear();
                        break;
                    }
                    continue;
                }
                // The collar: every node is instrumented by the kernel, not by
                // itself — counts only, so the EventLog stays deterministic.
                self.stats[i].events_in += 1;
                self.stats[i].events_out += out.len() as u64;
                // Mirror the collar to the metrics exporter so per-node
                // throughput is visible live (which node stopped passing
                // events), not only in a post-hoc stats read. Counting only —
                // no clocks — so replay determinism is untouched.
                crate::telemetry::node_events(&self.ids[i], &ev.measurement, out.len() as u64);
                for oev in out {
                    // Route to every downstream node that accepts this Type.
                    for &j in &self.adj[i] {
                        if self.ports[j].accepts(&oev.measurement) {
                            queues[j].push_back(oev.clone());
                        }
                    }
                    log.push(oev);
                }
            }
        }
    }

    /// The collar's counters, per node id — deterministic event counts.
    ///
    /// Counters reset when a live mutation rebuilds the graph (a mutated graph
    /// is a new graph); cumulative telemetry across mutations belongs to the
    /// downstream metrics store, not the kernel.
    pub fn stats(&self) -> Vec<(String, NodeStats)> {
        self.ids.iter().cloned().zip(self.stats.clone()).collect()
    }

    /// Render the collar as `node_metrics` Events at `ts` — one per node,
    /// tagged with the node id. Deterministic, so they may ride in the
    /// EventLog; an exporter (InfluxDB/Prometheus) can consume them like any
    /// other Event.
    pub fn metrics_events(&self, ts: i64) -> Vec<Event> {
        use crate::event::Value;
        self.stats()
            .into_iter()
            .map(|(id, s)| {
                Event::new("node_metrics", ts)
                    .tag("node", id)
                    .field("in", Value::Int(s.events_in as i64))
                    .field("out", Value::Int(s.events_out as i64))
            })
            .collect()
    }

    /// Supervision state per node, by id — the report half of the supervision
    /// contract.
    pub fn health(&self) -> Vec<(&str, &crate::supervision::Health)> {
        self.ids
            .iter()
            .map(String::as_str)
            .zip(self.health.iter())
            .collect()
    }

    /// The health of one node, if it is in this graph.
    pub fn health_of(&self, id: &str) -> Option<&crate::supervision::Health> {
        self.ids
            .iter()
            .position(|n| n == id)
            .map(|i| &self.health[i])
    }

    /// Health as Events, so supervision is visible IN BAND — a sink sees a node
    /// being detached the same way it sees anything else, rather than the fact
    /// living only in a log file nobody is tailing. Counts only, no clocks, so
    /// the EventLog stays replay-deterministic.
    pub fn health_events(&self, ts: i64) -> Vec<Event> {
        self.health()
            .into_iter()
            // Only nodes with something to report: a graph of healthy nodes
            // should not pay a per-node Event every run.
            .filter(|(_, h)| !matches!(h, crate::supervision::Health::Ok))
            .map(|(id, h)| crate::supervision::health_event(id, h, "node", ts))
            .collect()
    }

    /// The number of nodes in the graph.
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// Whether the graph has no nodes.
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// The ids of every node, in insertion order.
    pub fn node_ids(&self) -> &[String] {
        &self.ids
    }

    /// `(id, Ports)` for every node — what mutation validation dry-runs against.
    pub fn ids_and_ports(&self) -> Vec<(String, Ports)> {
        self.ids.iter().cloned().zip(self.ports.clone()).collect()
    }

    /// The wiring as `(from, to)` id pairs — the edge half of this graph's spec.
    pub fn edges_by_id(&self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for (i, outs) in self.adj.iter().enumerate() {
            for &j in outs {
                out.push((self.ids[i].clone(), self.ids[j].clone()));
            }
        }
        out
    }

    /// Dismantle the graph into its named nodes — **states intact**. Live
    /// mutation rebuilds a new graph from surviving nodes (keeping their
    /// warmed-up state: an SMA's window survives a rewire) plus freshly built
    /// ones.
    pub fn into_nodes(self) -> Vec<(String, Box<dyn Node>)> {
        self.ids.into_iter().zip(self.nodes).collect()
    }

    /// Supervision state keyed by node ID, for carrying across a rebuild.
    ///
    /// Node state lives in vectors parallel to `nodes`, so it is addressed by
    /// INDEX — and a rebuild renumbers. Anything that dismantles a graph and
    /// reassembles it must therefore move state by id, or a survivor silently
    /// inherits whatever now occupies its old slot, and a node the kernel
    /// DETACHED comes back reading `Ok`.
    ///
    /// The kernel is static today; this exists so that when topology changes
    /// arrive, the mechanism that carries state forward already exists and is
    /// tested, rather than being invented under time pressure next to the money
    /// path.
    pub fn health_by_id(&self) -> Vec<(String, crate::supervision::Health)> {
        self.ids
            .iter()
            .cloned()
            .zip(self.health.iter().cloned())
            .collect()
    }

    /// Restore supervision state onto a freshly built graph, by id.
    ///
    /// Ids absent from `prior` keep the default (`Ok`) — a genuinely new node
    /// starts healthy. Ids in `prior` that this graph does not contain are
    /// ignored: they were removed, and removal is terminal.
    pub fn restore_health(&mut self, prior: &[(String, crate::supervision::Health)]) {
        for (id, health) in prior {
            if let Some(i) = self.ids.iter().position(|n| n == id) {
                self.health[i] = health.clone();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::Value;

    // -- test nodes ------------------------------------------------------------

    /// A source: on each `pulse`, emits `count` events of `out`, one per unit.
    struct Source {
        out: String,
        count: i64,
    }
    impl Node for Source {
        fn ports(&self) -> Ports {
            Ports::new(&["pulse"], &[&self.out])
        }
        fn handle(&mut self, ev: &Event, out: &mut Vec<Event>) {
            for k in 0..self.count {
                out.push(Event::new(self.out.clone(), ev.ts + k).field("n", Value::Int(k)));
            }
        }
    }

    /// A node that panics only on its FIRST event, then behaves — a transient
    /// bug, the case a restart policy exists for. It declares itself stateless.
    struct FlakyOnce {
        in_m: String,
        out_m: String,
        seen: u64,
    }

    impl Node for FlakyOnce {
        fn ports(&self) -> Ports {
            Ports::new(&[&self.in_m], &[&self.out_m])
        }
        fn handle(&mut self, ev: &Event, out: &mut Vec<Event>) {
            self.seen += 1;
            if self.seen == 1 {
                panic!("transient");
            }
            out.push(Event::new(&self.out_m, ev.ts));
        }
        fn recovery(&self) -> crate::supervision::Recovery {
            crate::supervision::Recovery::STATELESS
        }
    }

    /// A node that declares itself stateless stays ATTACHED after a failure and
    /// keeps working — it is degraded, not detached. Without a per-node policy
    /// the kernel would have to choose one behaviour for every plugin, and
    /// either drop recoverable nodes or silently reset stateful ones.
    #[test]
    fn a_stateless_node_is_degraded_not_detached() {
        let mut g = GraphBuilder::new()
            .node(
                "src",
                Source {
                    out: "tick".into(),
                    count: 3,
                },
            )
            .node(
                "flaky",
                FlakyOnce {
                    in_m: "tick".into(),
                    out_m: "ok".into(),
                    seen: 0,
                },
            )
            .edge("src", "flaky")
            .build()
            .expect("wires up");

        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        let log = g.run(vec![Event::new("pulse", 1)]);
        std::panic::set_hook(prev);

        // The first Event was lost to the panic; the rest still got through.
        assert_eq!(
            log.iter().filter(|e| e.measurement == "ok").count(),
            2,
            "it kept working after the transient failure"
        );
        assert_eq!(
            g.health_of("flaky"),
            Some(&crate::supervision::Health::Degraded { failures: 1 }),
            "attached, but the kernel knows it is not clean"
        );
        // Degraded is reported too — silence would look like health.
        let report = g.health_events(1);
        assert_eq!(report.len(), 1);
        assert_eq!(
            report[0].tags.get("state").map(String::as_str),
            Some("degraded")
        );
    }

    /// A node that panics on every event it sees — a buggy COMPILED plugin
    /// (a script cannot do this; its errors are caught by the Rhai host).
    struct Exploding {
        in_m: String,
        out_m: String,
    }
    impl Node for Exploding {
        fn ports(&self) -> Ports {
            Ports::new(&[&self.in_m], &[&self.out_m])
        }
        fn handle(&mut self, _ev: &Event, _out: &mut Vec<Event>) {
            panic!("boom");
        }
    }

    /// A panicking node must be QUARANTINED: its event is skipped and it is
    /// counted, while every OTHER pipeline in the graph still completes. Before
    /// the quarantine the panic unwound out of `run` and took the whole round
    /// (and the runtime task) with it — one bad node stopping everything.
    #[test]
    fn a_panicking_node_is_quarantined_and_the_graph_completes() {
        // Two independent pipelines from one source: one explodes, one works.
        let mut g = GraphBuilder::new()
            .node(
                "src",
                Source {
                    out: "tick".into(),
                    count: 2,
                },
            )
            .node(
                "boom",
                Exploding {
                    in_m: "tick".into(),
                    out_m: "dead".into(),
                },
            )
            .node(
                "ok",
                Scale {
                    in_m: "tick".into(),
                    out_m: "scaled".into(),
                },
            )
            .edge("src", "boom")
            .edge("src", "ok")
            .build()
            .expect("wires up");

        // The panic hook would print two backtraces; silence it for the test.
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        let log = g.run(vec![Event::new("pulse", 1)]);
        std::panic::set_hook(prev);

        // The healthy pipeline produced its events...
        let scaled: Vec<i64> = log
            .iter()
            .filter(|e| e.measurement == "scaled")
            .filter_map(|e| e.get_int("n"))
            .collect();
        assert_eq!(scaled, vec![0, 10], "the healthy pipeline still completed");
        // ...the exploding one produced none...
        assert!(!log.iter().any(|e| e.measurement == "dead"));
        // ...and the panic was counted, not swallowed.
        let stats = g.stats();
        let boom = stats.iter().find(|(id, _)| *id == "boom").unwrap().1;
        assert_eq!(boom.events_out, 0);
        // The node declares no recovery policy, so it is treated as stateful:
        // ONE panic detaches it. It is not called again for the second Event,
        // which is the whole point — before supervision it would have been
        // invoked once per Event forever.
        assert_eq!(boom.panics, 1, "detached after the first failure");
        assert_eq!(
            g.health_of("boom"),
            Some(&crate::supervision::Health::Removed {
                failures: 1,
                reason: crate::supervision::RemovedFor::Stateful,
            })
        );
        // And it is reported in band, not only to a log nobody is reading.
        let report = g.health_events(7);
        assert_eq!(report.len(), 1, "only the unhealthy node reports");
        assert_eq!(report[0].measurement, "node_health");
        assert_eq!(report[0].tags.get("node").map(String::as_str), Some("boom"));
        assert_eq!(
            report[0].tags.get("state").map(String::as_str),
            Some("removed")
        );
        assert_eq!(
            report[0].tags.get("reason").map(String::as_str),
            Some("stateful")
        );
    }

    /// A function operator: maps `in_m` → `out_m`, scaling field `n` by 10.
    struct Scale {
        in_m: String,
        out_m: String,
    }
    impl Node for Scale {
        fn ports(&self) -> Ports {
            Ports::new(&[&self.in_m], &[&self.out_m])
        }
        fn handle(&mut self, ev: &Event, out: &mut Vec<Event>) {
            let n = ev.get_int("n").unwrap_or(0);
            out.push(Event::new(self.out_m.clone(), ev.ts).field("n", Value::Int(n * 10)));
        }
    }

    /// A node with declared ports but no output — a sink shape (used for wiring).
    struct Sink {
        in_m: String,
    }
    impl Node for Sink {
        fn ports(&self) -> Ports {
            Ports::new(&[&self.in_m], &[])
        }
        fn handle(&mut self, _ev: &Event, _out: &mut Vec<Event>) {}
    }

    fn src(out: &str, count: i64) -> Source {
        Source {
            out: out.into(),
            count,
        }
    }
    fn scale(i: &str, o: &str) -> Scale {
        Scale {
            in_m: i.into(),
            out_m: o.into(),
        }
    }

    // -- the kernel proof ------------------------------------------------------

    #[test]
    fn a_three_node_dag_streams_events_source_to_sink() {
        let mut g = GraphBuilder::new()
            .node("source", src("tick", 3))
            .node("op", scale("tick", "scaled"))
            .node(
                "sink",
                Sink {
                    in_m: "scaled".into(),
                },
            )
            .edge("source", "op")
            .edge("op", "sink")
            .build()
            .unwrap();
        assert_eq!(g.len(), 3);

        // One pulse drives the source → 3 ticks → 3 scaled events.
        let log = g.run(vec![Event::new("pulse", 100)]);
        let scaled: Vec<i64> = log
            .iter()
            .filter(|e| e.measurement == "scaled")
            .filter_map(|e| e.get_int("n"))
            .collect();
        assert_eq!(scaled, vec![0, 10, 20], "source→op produced scaled ticks");
        // The log is the EventLog: 3 ticks + 3 scaled = 6 events.
        assert_eq!(log.len(), 6);
    }

    #[test]
    fn the_money_path_wires_when_types_line_up() {
        // strategy emits Target → risk mints ApprovedOrder → broker consumes it.
        let g = GraphBuilder::new()
            .node("strategy", scale("bar", "target"))
            .node("risk", scale("target", "approved_order"))
            .node(
                "broker",
                Sink {
                    in_m: "approved_order".into(),
                },
            )
            .edge("strategy", "risk")
            .edge("risk", "broker")
            .build();
        assert!(g.is_ok(), "the legal money path type-checks");
    }

    #[test]
    fn a_strategy_cannot_wire_straight_to_a_broker() {
        // The safety invariant, as a type rule: strategy emits `target`, broker
        // accepts only `approved_order`, so the edge is rejected AT BUILD TIME.
        let err = GraphBuilder::new()
            .node("strategy", scale("bar", "target"))
            .node(
                "broker",
                Sink {
                    in_m: "approved_order".into(),
                },
            )
            .edge("strategy", "broker")
            .build()
            .unwrap_err();
        match err {
            BuildError::TypeMismatch { from, to, .. } => {
                assert_eq!((from.as_str(), to.as_str()), ("strategy", "broker"));
            }
            other => panic!("expected a type mismatch, got {other:?}"),
        }
    }

    /// Regression: external delivery keys on `Ports::accepts`, NOT in-degree.
    /// A node that consumes a service's Type but also has an upstream edge must
    /// still receive the external events — in-degree-based "entry" delivery
    /// silently starved it.
    #[test]
    fn a_node_with_upstream_edges_still_receives_external_events() {
        // aux emits ticks into scaler; scaler ALSO consumes external ticks.
        let mut g = GraphBuilder::new()
            .node("aux", src("tick", 1)) // pulse -> 1 synthetic tick
            .node("scaler", scale("tick", "scaled"))
            .edge("aux", "scaler")
            .build()
            .unwrap();
        // One pulse (drives aux) + one EXTERNAL tick (must reach scaler too).
        let log = g.run(vec![
            Event::new("pulse", 1),
            Event::new("tick", 2).field("n", Value::Int(7)),
        ]);
        let scaled: Vec<i64> = log
            .iter()
            .filter(|e| e.measurement == "scaled")
            .filter_map(|e| e.get_int("n"))
            .collect();
        // The external tick (7 -> 70) AND aux's synthetic tick (0 -> 0).
        assert!(scaled.contains(&70), "external tick reached the wired node");
        assert_eq!(scaled.len(), 2, "both the edge and the external delivered");
    }

    #[test]
    fn a_cycle_is_rejected() {
        let err = GraphBuilder::new()
            .node("a", scale("y", "x"))
            .node("b", scale("x", "y"))
            .edge("a", "b")
            .edge("b", "a")
            .build()
            .unwrap_err();
        assert!(matches!(err, BuildError::Cycle(_)), "got {err:?}");
    }

    #[test]
    fn an_edge_to_an_unknown_node_is_rejected() {
        let err = GraphBuilder::new()
            .node("a", src("x", 1))
            .edge("a", "ghost")
            .build()
            .unwrap_err();
        assert_eq!(err, BuildError::UnknownNode("ghost".into()));
    }

    #[test]
    fn a_duplicate_node_id_is_rejected() {
        let err = GraphBuilder::new()
            .node("a", src("x", 1))
            .node("a", src("y", 1))
            .build()
            .unwrap_err();
        assert_eq!(err, BuildError::DuplicateNode("a".into()));
    }
}

#[cfg(test)]
mod streaming {
    use super::*;
    use crate::event::Event;
    use crate::node::Ports;

    struct Relay {
        out: String,
    }
    impl Node for Relay {
        fn ports(&self) -> Ports {
            Ports::new(&["in"], &[&self.out])
        }
        fn handle(&mut self, ev: &Event, out: &mut Vec<Event>) {
            out.push(Event::new(&self.out, ev.ts));
        }
    }
    struct Pass {
        input: String,
        out: String,
    }
    impl Node for Pass {
        fn ports(&self) -> Ports {
            Ports::new(&[&self.input], &[&self.out])
        }
        fn handle(&mut self, ev: &Event, out: &mut Vec<Event>) {
            out.push(Event::new(&self.out, ev.ts));
        }
    }
    fn trace(log: &[Event]) -> Vec<String> {
        log.iter()
            .map(|e| format!("{}{}", e.measurement, e.ts))
            .collect()
    }

    /// An Event reaches the last node before the next Event starts. A batched
    /// sweep would give `x1,x2,x3, y1,y2,y3, z1,z2,z3`.
    #[test]
    fn an_event_reaches_the_last_node_before_the_next_event_starts() {
        let mut g = GraphBuilder::new()
            .node("a", Relay { out: "x".into() })
            .node(
                "b",
                Pass {
                    input: "x".into(),
                    out: "y".into(),
                },
            )
            .node(
                "c",
                Pass {
                    input: "y".into(),
                    out: "z".into(),
                },
            )
            .edge("a", "b")
            .edge("b", "c")
            .build()
            .expect("builds");

        let log = g.run(vec![
            Event::new("in", 1),
            Event::new("in", 2),
            Event::new("in", 3),
        ]);
        assert_eq!(
            trace(&log),
            ["x1", "y1", "z1", "x2", "y2", "z2", "x3", "y3", "z3"],
            "each Event completes its journey before the next begins"
        );
    }

    /// The reason it matters. A batched sweep delivers `p1,p2,q1,q2` to a join
    /// — both of one branch's outputs before either of the other's — so
    /// anything pairing the branches pairs Event 1's main path with Event 2's
    /// skip path. This is the ordering a network with a skip connection would
    /// get wrong, silently, and only when more than one Event shares a round.
    #[test]
    fn a_join_sees_both_branches_of_one_event_before_the_next() {
        struct Join {
            seen: Vec<String>,
        }
        impl Node for Join {
            fn ports(&self) -> Ports {
                Ports::new(&["p", "q"], &["seen"])
            }
            fn handle(&mut self, ev: &Event, out: &mut Vec<Event>) {
                self.seen.push(format!("{}{}", ev.measurement, ev.ts));
                let mut e = Event::new("seen", ev.ts);
                e.tags.insert("order".into(), self.seen.join(","));
                out.push(e);
            }
        }

        let mut g = GraphBuilder::new()
            .node("a", Relay { out: "x".into() })
            .node(
                "p",
                Pass {
                    input: "x".into(),
                    out: "p".into(),
                },
            )
            .node(
                "q",
                Pass {
                    input: "x".into(),
                    out: "q".into(),
                },
            )
            .node("j", Join { seen: vec![] })
            .edge("a", "p")
            .edge("a", "q")
            .edge("p", "j")
            .edge("q", "j")
            .build()
            .expect("builds");

        let log = g.run(vec![Event::new("in", 1), Event::new("in", 2)]);
        assert_eq!(
            log.last()
                .expect("emitted")
                .tags
                .get("order")
                .map(String::as_str),
            Some("p1,q1,p2,q2"),
            "not p1,p2,q1,q2 — one Event's branches stay together"
        );
    }

    /// The common case — the frontier releases one timestamp tier at a time —
    /// is identical either way. Locked in, so this cannot be read as having
    /// changed normal running.
    #[test]
    fn one_event_behaves_exactly_as_before() {
        let mut g = GraphBuilder::new()
            .node("a", Relay { out: "x".into() })
            .node(
                "b",
                Pass {
                    input: "x".into(),
                    out: "y".into(),
                },
            )
            .edge("a", "b")
            .build()
            .expect("builds");
        assert_eq!(trace(&g.run(vec![Event::new("in", 9)])), ["x9", "y9"]);
    }

    /// Streaming must not hand a node a fresh world per Event: its own state
    /// and the kernel's counters carry across.
    #[test]
    fn state_and_counters_carry_across_streamed_events() {
        struct Counting {
            n: u64,
        }
        impl Node for Counting {
            fn ports(&self) -> Ports {
                Ports::new(&["in"], &["count"])
            }
            fn handle(&mut self, ev: &Event, out: &mut Vec<Event>) {
                self.n += 1;
                let mut e = Event::new("count", ev.ts);
                e.tags.insert("n".into(), self.n.to_string());
                out.push(e);
            }
        }
        let mut g = GraphBuilder::new()
            .node("c", Counting { n: 0 })
            .build()
            .expect("builds");
        let log = g.run(vec![
            Event::new("in", 1),
            Event::new("in", 2),
            Event::new("in", 3),
        ]);
        let ns: Vec<&str> = log
            .iter()
            .filter_map(|e| e.tags.get("n").map(String::as_str))
            .collect();
        assert_eq!(ns, ["1", "2", "3"], "one node, one running state");
        assert_eq!(g.stats()[0].1.events_in, 3);
    }
}
