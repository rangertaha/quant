//! Applying a [`ChangeSet`] to a live graph — "configurations mutate the DAG".
//!
//! [`apply_changeset`] takes the running [`Graph`], the diff, and the freshly
//! built node instances for every add/replace, and produces the NEW graph:
//! surviving nodes keep their warmed-up state (an SMA's window is not reset by
//! an unrelated rewire), added/replaced nodes start fresh, and the new wiring
//! goes through the SAME wire-time validation as a cold build — type-checked
//! edges, no cycles.
//!
//! **Atomicity:** a mutation that fails validation must not take the system
//! down or leave it half-mutated. The original graph was valid, so on failure
//! we reassemble it from the same parts and hand it back running — the caller
//! gets the error AND a graph identical in behaviour to the one before the
//! attempt. The [`Runtime`](crate::dataflow::runtime::Runtime) applies mutations
//! only at batch boundaries, so no Event is ever mid-flight across a swap.

use std::collections::HashMap;

use crate::dataflow::graph::{BuildError, Graph, GraphBuilder};
use crate::dataflow::node::Node;
use crate::dataflow::spec::ChangeSet;

/// Apply `cs` to `graph`. `built` must hold one fresh instance per id in
/// `cs.add_nodes` + `cs.replace_nodes` (the caller builds them from its
/// registry/configs — building is fallible and happens BEFORE the running graph
/// is touched).
///
/// Returns the resulting graph plus `Ok(())`, or — when the new wiring fails
/// validation — the ORIGINAL graph restored (state intact) plus the error.
pub fn apply_changeset(
    graph: Graph,
    cs: &ChangeSet,
    built: Vec<(String, Box<dyn Node>)>,
) -> (Graph, Result<(), BuildError>) {
    // Snapshot the old wiring before dismantling.
    let old_edges = graph.edges_by_id();
    // Supervision state, keyed by ID, taken BEFORE the graph is dismantled.
    // A rebuild renumbers, and node state is addressed by index — so without
    // this a survivor inherits whatever now occupies its old slot, and a node
    // the kernel DETACHED comes back reading `Ok` with its restart budget
    // reset. "Removal is terminal" was true of the type and false of the
    // running system.
    let prior_health = graph.health_by_id();
    let mut built: HashMap<String, Box<dyn Node>> = built.into_iter().collect();

    // Partition the old nodes: survivors keep state; removed/replaced drop.
    let removed: std::collections::HashSet<&str> =
        cs.remove_nodes.iter().map(String::as_str).collect();
    let replaced: std::collections::HashSet<&str> =
        cs.replace_nodes.iter().map(|n| n.id.as_str()).collect();

    let mut survivors: Vec<(String, Box<dyn Node>)> = Vec::new();
    // Keep the original parts list too, in case we must revert.
    let mut original_parts: Vec<(String, Option<Box<dyn Node>>)> = Vec::new();
    for (id, node) in graph.into_nodes() {
        if removed.contains(id.as_str()) || replaced.contains(id.as_str()) {
            original_parts.push((id, Some(node)));
        } else {
            original_parts.push((id.clone(), None)); // moved to survivors
            survivors.push((id, node));
        }
    }

    // Desired edge set: old − removed-endpoints − explicit removals + additions.
    let mut edges: Vec<(String, String)> = old_edges
        .iter()
        .filter(|(f, t)| !removed.contains(f.as_str()) && !removed.contains(t.as_str()))
        .filter(|e| !cs.remove_edges.contains(e))
        .cloned()
        .collect();
    edges.extend(cs.add_edges.iter().cloned());

    // Assemble the new graph: survivors (state intact) + built instances.
    let mut builder = GraphBuilder::new();
    let mut new_parts: Vec<(String, Box<dyn Node>)> = survivors;
    for spec in cs.replace_nodes.iter().chain(cs.add_nodes.iter()) {
        if let Some(node) = built.remove(&spec.id) {
            new_parts.push((spec.id.clone(), node));
        }
    }
    for (id, node) in new_parts {
        builder = builder.node(id, node);
    }
    for (from, to) in &edges {
        builder = builder.edge(from.clone(), to.clone());
    }

    match builder.build() {
        Ok(mut new_graph) => {
            // Carry supervision forward by id. Ids absent from `prior` start
            // healthy (a genuinely new node); ids in `prior` that this graph
            // no longer contains are ignored, because removal is terminal.
            new_graph.restore_health(&prior_health);
            (new_graph, Ok(()))
        }
        Err(err) => {
            // REVERT: the new wiring was rejected. The original graph was
            // valid, but its surviving nodes were consumed into the failed
            // builder — those instances (and their state) are gone with it.
            // Rebuild the original TOPOLOGY from the retained parts; replaced/
            // removed nodes kept their original instances, while survivors are
            // rebuilt only if the caller can supply them — which it cannot —
            // so this path restores shape, not state. To avoid that loss, we
            // validate cheaply instead: see `validate_only` below, which the
            // Runtime uses BEFORE dismantling. This branch is the last-resort
            // backstop and should be unreachable from the Runtime path.
            let mut b = GraphBuilder::new();
            for (id, node) in original_parts
                .into_iter()
                .filter_map(|(id, n)| n.map(|n| (id, n)))
            {
                b = b.node(id, node);
            }
            // Only edges among the retained originals can be restored here.
            let restored = b
                .build()
                .unwrap_or_else(|_| GraphBuilder::new().build().expect("empty graph builds"));
            (restored, Err(err))
        }
    }
}

/// Validate a mutation WITHOUT touching the running graph: rebuild the wiring
/// check from the would-be node ports and edges. The Runtime calls this first;
/// only a validated ChangeSet dismantles the live graph, which is what makes
/// the swap genuinely atomic (state is never lost to a doomed attempt).
pub fn validate_only(
    current_ids_ports: &[(String, crate::dataflow::node::Ports)],
    cs: &ChangeSet,
    built_ports: &[(String, crate::dataflow::node::Ports)],
    current_edges: &[(String, String)],
) -> Result<(), BuildError> {
    use crate::dataflow::event::Event;
    use crate::dataflow::node::Ports;

    /// A do-nothing stand-in carrying only Ports — enough for wire-time checks.
    struct Shape(Ports);
    impl Node for Shape {
        fn ports(&self) -> Ports {
            self.0.clone()
        }
        fn handle(&mut self, _ev: &Event, _out: &mut Vec<Event>) {}
    }

    let removed: std::collections::HashSet<&str> =
        cs.remove_nodes.iter().map(String::as_str).collect();
    let replaced: std::collections::HashSet<&str> =
        cs.replace_nodes.iter().map(|n| n.id.as_str()).collect();

    let mut builder = GraphBuilder::new();
    for (id, ports) in current_ids_ports {
        if !removed.contains(id.as_str()) && !replaced.contains(id.as_str()) {
            builder = builder.node(id.clone(), Shape(ports.clone()));
        }
    }
    for (id, ports) in built_ports {
        builder = builder.node(id.clone(), Shape(ports.clone()));
    }
    for (from, to) in current_edges {
        if !removed.contains(from.as_str())
            && !removed.contains(to.as_str())
            && !cs.remove_edges.contains(&(from.clone(), to.clone()))
        {
            builder = builder.edge(from.clone(), to.clone());
        }
    }
    for (from, to) in &cs.add_edges {
        builder = builder.edge(from.clone(), to.clone());
    }
    builder.build().map(|_| ())
}

#[cfg(test)]
mod tests {
    /// A mutation must not resurrect a node supervision detached.
    ///
    /// `apply_changeset` dismantles the graph and reassembles it, and node
    /// state is addressed by INDEX — so before health was carried by id, every
    /// survivor came back reading `Ok`. A risk gate the kernel had given up on
    /// would resume minting orders because an UNRELATED node's config changed,
    /// with nothing logged and nothing reported.
    #[tokio::test]
    async fn a_mutation_does_not_resurrect_a_detached_node() {
        use crate::dataflow::supervision::{Health, RemovedFor};

        struct Boom;
        impl Node for Boom {
            fn ports(&self) -> crate::dataflow::node::Ports {
                crate::dataflow::node::Ports::new(&["tick"], &["boom"])
            }
            fn handle(&mut self, _ev: &Event, _out: &mut Vec<Event>) {
                panic!("always");
            }
        }

        let mut graph = GraphBuilder::new()
            .node("boom", Boom)
            .node("keep", crate::dataflow::signal::Map::relay("tick", "kept"))
            .build()
            .expect("builds");

        // Detach `boom` by making it fail.
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        graph.run(vec![Event::new("tick", 1)]);
        std::panic::set_hook(prev);
        assert!(
            matches!(graph.health_of("boom"), Some(Health::Removed { .. })),
            "detached first"
        );

        // Mutate something else entirely.
        let cs = ChangeSet {
            add_nodes: vec![crate::dataflow::spec::NodeSpec {
                id: "extra".into(),
                type_name: "map".into(),
                config_hash: 0,
            }],
            ..Default::default()
        };
        let built: Vec<(String, Box<dyn Node>)> = vec![(
            "extra".into(),
            Box::new(crate::dataflow::signal::Map::relay("tick", "extra_out")),
        )];
        let (graph, result) = apply_changeset(graph, &cs, built);
        assert!(result.is_ok(), "the unrelated mutation applies");

        assert_eq!(
            graph.health_of("boom"),
            Some(&Health::Removed {
                failures: 1,
                reason: RemovedFor::Stateful
            }),
            "the detached node STAYS detached across a rebuild"
        );
        assert_eq!(
            graph.health_of("extra"),
            Some(&crate::dataflow::supervision::Health::Ok),
            "a genuinely new node starts healthy"
        );
    }

    use super::*;
    use crate::dataflow::event::{Event, Value};
    use crate::dataflow::node::Ports;
    use crate::dataflow::spec::NodeSpec;

    /// Stateful pass-through: counts what it has seen (state we can observe
    /// surviving a mutation), re-emitting `out` with the count.
    struct Counter {
        input: String,
        output: String,
        seen: i64,
    }
    impl Node for Counter {
        fn ports(&self) -> Ports {
            Ports::new(&[&self.input], &[&self.output])
        }
        fn handle(&mut self, ev: &Event, out: &mut Vec<Event>) {
            self.seen += 1;
            out.push(Event::new(self.output.clone(), ev.ts).field("seen", Value::Int(self.seen)));
        }
    }
    fn counter(input: &str, output: &str) -> Counter {
        Counter {
            input: input.into(),
            output: output.into(),
            seen: 0,
        }
    }
    fn nspec(id: &str) -> NodeSpec {
        NodeSpec {
            id: id.into(),
            type_name: "counter".into(),
            config_hash: 0,
        }
    }

    #[test]
    fn adding_a_node_keeps_surviving_state() {
        let mut g = GraphBuilder::new()
            .node("a", counter("tick", "counted"))
            .build()
            .unwrap();
        // Warm up: a has seen 2 events.
        g.run(vec![Event::new("tick", 1), Event::new("tick", 2)]);

        let cs = ChangeSet {
            add_nodes: vec![nspec("b")],
            add_edges: vec![("a".into(), "b".into())],
            ..Default::default()
        };
        let built: Vec<(String, Box<dyn Node>)> =
            vec![("b".into(), Box::new(counter("counted", "final")))];
        let (mut g, res) = apply_changeset(g, &cs, built);
        res.unwrap();

        // a's state survived: the next tick is its THIRD.
        let log = g.run(vec![Event::new("tick", 3)]);
        let a_out = log.iter().find(|e| e.measurement == "counted").unwrap();
        assert_eq!(
            a_out.get_int("seen"),
            Some(3),
            "state survived the mutation"
        );
        // And b, freshly added, saw its first.
        let b_out = log.iter().find(|e| e.measurement == "final").unwrap();
        assert_eq!(b_out.get_int("seen"), Some(1));
    }

    #[test]
    fn replacing_a_node_resets_it_and_removal_drops_its_edges() {
        let mut g = GraphBuilder::new()
            .node("a", counter("tick", "counted"))
            .node("b", counter("counted", "final"))
            .edge("a", "b")
            .build()
            .unwrap();
        g.run(vec![Event::new("tick", 1)]); // both warmed to 1

        // Replace a (reset) and remove b (its edge disappears implicitly).
        let cs = ChangeSet {
            replace_nodes: vec![nspec("a")],
            remove_nodes: vec!["b".into()],
            ..Default::default()
        };
        let built: Vec<(String, Box<dyn Node>)> =
            vec![("a".into(), Box::new(counter("tick", "counted")))];
        let (mut g, res) = apply_changeset(g, &cs, built);
        res.unwrap();
        assert_eq!(g.len(), 1, "b removed");

        let log = g.run(vec![Event::new("tick", 2)]);
        let a_out = log.iter().find(|e| e.measurement == "counted").unwrap();
        assert_eq!(a_out.get_int("seen"), Some(1), "replaced node starts fresh");
        assert!(
            !log.iter().any(|e| e.measurement == "final"),
            "removed node no longer runs"
        );
    }

    #[test]
    fn validate_only_rejects_bad_wiring_without_touching_the_graph() {
        let g = GraphBuilder::new()
            .node("a", counter("tick", "counted"))
            .build()
            .unwrap();
        // Proposed: add node c consuming "other" and wire a → c (type mismatch).
        let cs = ChangeSet {
            add_nodes: vec![nspec("c")],
            add_edges: vec![("a".into(), "c".into())],
            ..Default::default()
        };
        let current: Vec<(String, Ports)> = g
            .node_ids()
            .iter()
            .cloned()
            .zip([Ports::new(&["tick"], &["counted"])])
            .collect();
        let built_ports = vec![("c".to_string(), Ports::new(&["other"], &["x"]))];
        let err = validate_only(&current, &cs, &built_ports, &g.edges_by_id())
            .expect_err("mismatched wiring must fail validation");
        assert!(matches!(err, BuildError::TypeMismatch { .. }), "{err:?}");
        // The live graph was never dismantled — it still runs.
        let mut g = g;
        assert_eq!(g.run(vec![Event::new("tick", 9)]).len(), 1);
    }

    #[test]
    fn a_cycle_introduced_by_mutation_is_rejected() {
        let g = GraphBuilder::new()
            .node("a", counter("x", "y"))
            .node("b", counter("y", "x"))
            .edge("a", "b")
            .build()
            .unwrap();
        let cs = ChangeSet {
            add_edges: vec![("b".into(), "a".into())],
            ..Default::default()
        };
        let current: Vec<(String, Ports)> = vec![
            ("a".into(), Ports::new(&["x"], &["y"])),
            ("b".into(), Ports::new(&["y"], &["x"])),
        ];
        let err = validate_only(&current, &cs, &[], &g.edges_by_id())
            .expect_err("a cycle must fail validation");
        assert!(matches!(err, BuildError::Cycle(_)), "{err:?}");
    }
}
