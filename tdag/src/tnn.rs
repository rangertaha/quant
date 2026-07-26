//! **TNN** — an ordered cascade with bounded feedback.
//!
//! ```text
//!   forward    a ──▶ b ──▶ c ──▶ d ──▶ e        i → i+1
//!   back one   a ◀── b ◀── c ◀── d ◀── e        i ← i+1
//!   back two   a ◀──── c   b ◀──── d   c ◀──── e   i ← i+2
//! ```
//!
//! Every stage feeds **forward one** and hears **back two**. Nothing reaches
//! further, and that bound is the whole point.
//!
//! ## Why the bound matters
//!
//! | | connections |
//! |---|---|
//! | complete graph | `n(n-1)` — quadratic |
//! | TNN | `3n - 4` — linear |
//! | edges the builder sorts | `n - 1` |
//!
//! At twenty stages a complete graph is 380 connections and unreadable; a TNN is
//! 56, and **any stage's neighbourhood is still five things** — two behind, one
//! ahead, two behind me — whatever `n` is. The local view stays constant as the
//! system grows, which is what makes a large one comprehensible.
//!
//! ## It is cyclic, and that is fine
//!
//! A TNN is strongly connected: forward along the chain, back along the
//! feedback. It is not a DAG. The kernel makes it tractable by unrolling it in
//! **time** — acyclic within a round, cyclic across rounds:
//!
//! ```text
//!   round n     a ──▶ b ──▶ c ──▶ d      a DAG: sorts, runs, terminates
//!                            │
//!                            ▼ feedback crosses the round boundary
//!   round n+1   a ──▶ b ──▶ c ──▶ d
//! ```
//!
//! So a back-connection is not an edge — it is an Event delivered to a later
//! round. That has a physical justification rather than being a modelling
//! convenience: you send an order, the venue acts, the fill arrives later. A
//! zero-delay cycle would model something that cannot happen.
//!
//! The cost is that **feedback is always at least one round stale**, which is
//! why a stage sized against "held plus in-flight" is doing real work: held is
//! behind.
//!
//! ## The band is checked, not conventional
//!
//! [`Tnn::build`] REFUSES a stage that declares an interest in a Type emitted
//! more than [`BAND`] stages downstream. A rule nobody enforces is a rule that
//! lapses — the one hole ever found in the reserved-Type rule was a factory that
//! simply did not call the check. Reaching further is also exactly what turns
//! `3n` into `n²`, so the bound is what keeps the shape linear.
//!
//! When a stage genuinely needs something from further back, the fix is a **new
//! Type carrying that summary forward**, not a longer reach backward.

use crate::graph::{Graph, GraphBuilder};
use crate::node::{Node, Ports};

/// How many stages back a stage may hear from, unless a cascade says otherwise.
///
/// Two is the default because it is the smallest band that lets a stage see both
/// its own consequence and the one after it — enough for a decision to learn
/// what happened to it, without the reach that makes a cascade unreadable.
pub const DEFAULT_BAND: usize = 2;

/// Connections in a fully-banded cascade of `n` stages: `(B+1)n - (1 + B(B+1)/2)`.
///
/// **Linear at every band.** Widening B changes the constant, not the growth —
/// only a complete graph is quadratic at `n(n-1)`. So the argument for a small
/// band is not the total; it is the LOCAL view (`2B` neighbours, the number a
/// person holds in their head) and STALENESS: a back-`k` connection carries
/// information from `k` rounds ago, so a wide band means acting on older news.
pub fn connections_at(n: usize, band: usize) -> usize {
    if n < 2 {
        return 0;
    }
    let b = band.min(n - 1);
    (n - 1) + (1..=b).map(|k| n - k).sum::<usize>()
}

/// Why a cascade is not a valid TNN.
#[derive(Debug, thiserror::Error, PartialEq)]
pub enum TnnError {
    #[error("TNN.EMPTY: a cascade needs at least one stage")]
    Empty,
    #[error("TNN.DUPLICATE_STAGE: id '{0}' is declared more than once")]
    DuplicateStage(String),
    #[error("TNN.DUPLICATE_NAME: name '{0}' is used by more than one stage")]
    DuplicateName(String),
    #[error(
        "TNN.NAME_SHADOWS_ID: stage '{named}' is named '{name}', which is also the ID \
         of stage '{shadowed}' — a reference to it would be ambiguous"
    )]
    NameShadowsId {
        name: String,
        named: String,
        shadowed: String,
    },
    #[error(
        "TNN.OUT_OF_BAND: stage '{consumer}' (position {consumer_at}) wants '{ty}', \
         emitted by '{producer}' at position {producer_at} — {distance} stages away, \
         past the band of {band}. Carry a summary FORWARD instead of reaching back."
    )]
    OutOfBand {
        consumer: String,
        consumer_at: usize,
        producer: String,
        producer_at: usize,
        ty: String,
        distance: usize,
        /// This cascade's band, not a global constant — the message has to name
        /// the limit that was actually applied, or it sends the reader to the
        /// wrong place to change it.
        band: usize,
    },
    #[error(transparent)]
    Build(#[from] crate::graph::BuildError),
}

/// How to name a stage when asking for it.
///
/// Explicit rather than a bare string, because "by name or id" is a resolution
/// question and getting it wrong silently addresses the wrong node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ref<'a> {
    Id(&'a str),
    Name(&'a str),
    /// Either — id checked first. Safe because [`Tnn::build`] refuses a cascade
    /// in which a name could shadow another stage's id.
    Either(&'a str),
}

/// How one stage is connected to another.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Link {
    /// `i → i+1`. A real edge: the builder holds it and sorts it.
    Forward,
    /// `i ← i+1` or `i ← i+2`. Not an edge — an Event delivered to a later
    /// round, by re-entry or by declared interest.
    Feedback,
}

/// One connection in the cascade, for reporting. The graph only ever holds the
/// forward ones, so this is the only place the whole shape is visible.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Connection {
    pub from: String,
    pub to: String,
    pub ty: String,
    pub link: Link,
}

/// An ordered cascade. Position in the vector IS the stage order.
pub struct Tnn {
    /// How far back this cascade permits a stage to hear. Per-cascade rather
    /// than global: a wide band is a real cost, and one cascade needing it is
    /// not a reason to grant it to every other.
    band: usize,
    ids: Vec<String>,
    /// Human-facing labels, parallel to `ids`. Defaults to the id.
    names: Vec<String>,
    ports: Vec<Ports>,
    nodes: Vec<Box<dyn Node>>,
}

impl Default for Tnn {
    fn default() -> Self {
        Tnn::new()
    }
}

impl Tnn {
    pub fn new() -> Tnn {
        Tnn {
            band: DEFAULT_BAND,
            ids: Vec::new(),
            names: Vec::new(),
            ports: Vec::new(),
            nodes: Vec::new(),
        }
    }

    /// Set how many stages back this cascade may reach.
    ///
    /// Clamped to at least 1: a band of zero would forbid all feedback, which is
    /// a pipeline, not a TNN — and it would be expressed by declaring no
    /// backward Types rather than by a limit that makes the shape impossible.
    pub fn with_band(mut self, band: usize) -> Tnn {
        self.band = band.max(1);
        self
    }

    /// This cascade's band.
    pub fn band(&self) -> usize {
        self.band
    }

    /// Append a stage. Order matters: it defines the band. The name defaults to
    /// the id until [`rename`](Self::rename) says otherwise.
    pub fn stage(mut self, id: impl Into<String>, node: impl Node + 'static) -> Tnn {
        let node = Box::new(node);
        let id = id.into();
        self.names.push(id.clone());
        self.ids.push(id);
        self.ports.push(node.ports());
        self.nodes.push(node);
        self
    }

    /// Give a stage a human-facing name, keeping its id.
    ///
    /// **This is the whole reason the two are separate.** Wiring, supervision
    /// health and telemetry all key on the ID, so renaming changes what an
    /// operator reads and touches nothing the kernel relies on. Were they one
    /// field, a rename would be a rewire — and a rewire of a running money path
    /// to relabel a chart is not a trade anyone should be offered.
    pub fn rename(&mut self, r: Ref<'_>, name: impl Into<String>) -> bool {
        match self.resolve(r) {
            Some(i) => {
                self.names[i] = name.into();
                true
            }
            None => false,
        }
    }

    /// Resolve a reference to a position.
    pub fn resolve(&self, r: Ref<'_>) -> Option<usize> {
        match r {
            Ref::Id(id) => self.ids.iter().position(|i| i == id),
            Ref::Name(n) => self.names.iter().position(|m| m == n),
            // Id first: it is the stable one, so a lookup that could mean
            // either should mean the thing that cannot change underneath the
            // caller. `build` refuses a cascade where this could be ambiguous,
            // so the fallback is only ever reached when there is one answer.
            Ref::Either(s) => self
                .ids
                .iter()
                .position(|i| i == s)
                .or_else(|| self.names.iter().position(|m| m == s)),
        }
    }

    /// The human-facing names, in order.
    pub fn names(&self) -> &[String] {
        &self.names
    }

    /// Every connection implied by the declared Ports, forward and feedback.
    ///
    /// Derived from what the stages actually declare rather than from a wiring
    /// list, so it cannot disagree with what the kernel will do.
    pub fn connections(&self) -> Vec<Connection> {
        let mut out = Vec::new();
        for (to, to_ports) in self.ports.iter().enumerate() {
            for ty in &to_ports.inputs {
                for (from, from_ports) in self.ports.iter().enumerate() {
                    if from == to || !from_ports.emits(ty) {
                        continue;
                    }
                    out.push(Connection {
                        from: self.ids[from].clone(),
                        to: self.ids[to].clone(),
                        ty: ty.clone(),
                        // Forward means strictly one step down the cascade.
                        // Everything else — including a longer forward reach —
                        // cannot be an edge without breaking the band.
                        link: if from + 1 == to {
                            Link::Forward
                        } else {
                            Link::Feedback
                        },
                    });
                }
            }
        }
        out
    }

    /// Validate the band and build the forward chain.
    ///
    /// Only `i → i+1` becomes an edge. Feedback is left to re-entry and
    /// delivery-by-interest, which is what keeps the built graph acyclic.
    pub fn build(self) -> Result<Graph, TnnError> {
        if self.ids.is_empty() {
            return Err(TnnError::Empty);
        }
        let mut seen = std::collections::BTreeSet::new();
        for id in &self.ids {
            if !seen.insert(id.as_str()) {
                return Err(TnnError::DuplicateStage(id.clone()));
            }
        }
        // Names must be unique too, or referring to one is ambiguous.
        let mut named = std::collections::BTreeSet::new();
        for name in &self.names {
            if !named.insert(name.as_str()) {
                return Err(TnnError::DuplicateName(name.clone()));
            }
        }
        // And no name may shadow a DIFFERENT stage's id. Without this,
        // `Ref::Either` would silently address one of two stages depending on a
        // resolution order the caller cannot see — so the ambiguity is refused
        // at build rather than resolved at lookup.
        for (i, name) in self.names.iter().enumerate() {
            if let Some(j) = self.ids.iter().position(|id| id == name) {
                if i != j {
                    return Err(TnnError::NameShadowsId {
                        name: name.clone(),
                        named: self.ids[i].clone(),
                        shadowed: self.ids[j].clone(),
                    });
                }
            }
        }

        // The band check. A connection either goes forward one, or reaches back
        // at most BAND — anything else is refused with both ends named, because
        // "out of band" without positions is not actionable.
        for c in self.connections() {
            let to = self.position(&c.to);
            let from = self.position(&c.from);
            let ok = if from < to {
                to - from == 1 // forward: exactly one step
            } else {
                from - to <= self.band // backward: within THIS cascade's band
            };
            if !ok {
                return Err(TnnError::OutOfBand {
                    consumer: c.to,
                    consumer_at: to,
                    producer: c.from,
                    producer_at: from,
                    ty: c.ty,
                    distance: from.abs_diff(to),
                    band: self.band,
                });
            }
        }

        let mut b = GraphBuilder::new();
        let n = self.ids.len();
        for (id, node) in self.ids.iter().zip(self.nodes) {
            b = b.node(id.clone(), node);
        }
        for i in 0..n.saturating_sub(1) {
            b = b.edge(self.ids[i].clone(), self.ids[i + 1].clone());
        }
        Ok(b.build()?)
    }

    /// Insert a stage at `at`, shifting everything after it down.
    ///
    /// **Positions are relative, so an insertion can push a connection OUT of
    /// band.** Two stages that were neighbours are now two apart; two that were
    /// two apart are now three, and the second case is no longer legal. That is
    /// why this revalidates rather than assuming a previously-valid cascade
    /// stays valid — inserting is not an additive change.
    pub fn insert(mut self, at: usize, id: impl Into<String>, node: impl Node + 'static) -> Tnn {
        self.insert_at(at, id, node);
        self
    }

    /// Insert in place, returning the stages whose SEQUENCE NUMBER changed.
    ///
    /// An insert moves everything after it, and the forward chain re-forms
    /// around the new order at [`build`](Self::build) — so an insert changes
    /// both the sequence and the wiring. The returned list is what an operator
    /// needs to see: `#3` before an insert and `#3` after are different stages,
    /// and anything keyed on position now refers to something else.
    ///
    /// This is precisely why supervision keys on the ID rather than the
    /// position — otherwise one insert would silently reattribute every
    /// failure downstream of it.
    pub fn insert_at(
        &mut self,
        at: usize,
        id: impl Into<String>,
        node: impl Node + 'static,
    ) -> Vec<String> {
        let at = at.min(self.ids.len());
        let node = Box::new(node);
        let id = id.into();
        self.ports.insert(at, node.ports());
        self.names.insert(at, id.clone());
        self.ids.insert(at, id);
        self.nodes.insert(at, node);
        // Everything AFTER the new stage shifted; the new one has no previous
        // number to have changed from.
        self.ids[at + 1..].to_vec()
    }

    /// `(id, sequence number)` in order — the positions everything is measured
    /// against, and the thing an insert rewrites.
    pub fn sequence(&self) -> Vec<(&str, usize)> {
        self.ids
            .iter()
            .enumerate()
            .map(|(i, id)| (id.as_str(), i))
            .collect()
    }

    /// Place a stage directly after another, by reference.
    ///
    /// The useful form when adding to an existing cascade: position is what
    /// defines the band, so "after the deriver" is a statement about meaning,
    /// while "at index 3" is a statement about the current shape that stops
    /// being true the next time something is inserted.
    ///
    /// Appends if the anchor is not found — a caller building up a cascade
    /// should not have to special-case the first stage.
    pub fn insert_after(
        self,
        anchor: Ref<'_>,
        id: impl Into<String>,
        node: impl Node + 'static,
    ) -> Tnn {
        let at = self
            .resolve(anchor)
            .map(|i| i + 1)
            .unwrap_or(self.ids.len());
        self.insert(at, id, node)
    }

    /// Append to the end. The common case: extending a cascade.
    pub fn push(self, id: impl Into<String>, node: impl Node + 'static) -> Tnn {
        let at = self.ids.len();
        self.insert(at, id, node)
    }

    /// Remove a stage by id, closing the chain over the gap.
    ///
    /// `a → b → c` with `b` removed becomes `a → c`. Positions shift UP, so a
    /// removal can bring a connection back INTO band that was previously out of
    /// it — removal is not purely subtractive either.
    ///
    /// Returns whether the stage was there. Removing something absent is not an
    /// error: a caller reconciling toward a desired shape should be able to say
    /// "not this one" without checking first.
    pub fn remove(&mut self, r: Ref<'_>) -> bool {
        self.remove_reporting(r).is_some()
    }

    /// Remove, returning the stages whose sequence number changed — the mirror
    /// of [`insert_at`](Self::insert_at). Everything after the gap shifts UP,
    /// so a removal renumbers just as an insert does.
    ///
    /// `None` when the stage was not there. That is not an error: a caller
    /// reconciling toward a desired shape should be able to say "not this one"
    /// without checking first.
    pub fn remove_reporting(&mut self, r: Ref<'_>) -> Option<Vec<String>> {
        let at = self.resolve(r)?;
        self.ids.remove(at);
        self.names.remove(at);
        self.ports.remove(at);
        self.nodes.remove(at);
        Some(self.ids[at..].to_vec())
    }

    /// Types some stage consumes that NOTHING in the cascade emits.
    ///
    /// Removing a stage silently starves whoever depended on its output — the
    /// consumer keeps running and simply never fires again, which is
    /// indistinguishable from a quiet market. Call this after a removal: an
    /// orphaned input is a question for the caller, not necessarily an error
    /// (an external source may supply it).
    pub fn orphaned_inputs(&self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for (i, ports) in self.ports.iter().enumerate() {
            for ty in &ports.inputs {
                if !self.ports.iter().any(|p| p.emits(ty)) {
                    out.push((self.ids[i].clone(), ty.clone()));
                }
            }
        }
        out
    }

    /// The stages, in order.
    pub fn ids(&self) -> &[String] {
        &self.ids
    }

    fn position(&self, id: &str) -> usize {
        self.ids.iter().position(|i| i == id).unwrap_or(usize::MAX)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::Event;

    /// Consumes some Types, emits one. Enough to shape a cascade.
    struct Stage {
        inputs: Vec<String>,
        output: String,
    }

    impl Stage {
        fn new(inputs: &[&str], output: &str) -> Stage {
            Stage {
                inputs: inputs.iter().map(|s| s.to_string()).collect(),
                output: output.into(),
            }
        }
    }

    impl Node for Stage {
        fn ports(&self) -> Ports {
            let refs: Vec<&str> = self.inputs.iter().map(String::as_str).collect();
            Ports::new(&refs, &[&self.output])
        }
        fn handle(&mut self, ev: &Event, out: &mut Vec<Event>) {
            out.push(Event::new(&self.output, ev.ts));
        }
    }

    /// a → b → c, with b hearing back from c. Builds, and only the forward
    /// chain becomes edges.
    #[test]
    fn a_cascade_with_feedback_builds_as_a_forward_chain() {
        let t = Tnn::new()
            .stage("a", Stage::new(&["in"], "x"))
            .stage("b", Stage::new(&["x", "z"], "y")) // hears back from c
            .stage("c", Stage::new(&["y"], "z"));

        let conns = t.connections();
        let forward = conns.iter().filter(|c| c.link == Link::Forward).count();
        let feedback = conns.iter().filter(|c| c.link == Link::Feedback).count();
        assert_eq!(forward, 2, "a→b and b→c");
        assert_eq!(feedback, 1, "c→b is not an edge");

        let g = t.build().expect("builds");
        assert_eq!(g.len(), 3);
        assert_eq!(
            g.edges_by_id().len(),
            2,
            "only the forward chain is held: {:?}",
            g.edges_by_id()
        );
    }

    /// Reaching back exactly BAND is allowed — that is the shape's whole point.
    #[test]
    fn reaching_back_two_stages_is_within_the_band() {
        let t = Tnn::new()
            .stage("a", Stage::new(&["in", "z"], "x")) // hears back from c: 2
            .stage("b", Stage::new(&["x"], "y"))
            .stage("c", Stage::new(&["y"], "z"));
        assert!(t.build().is_ok());
    }

    /// Reaching back three is REFUSED, and the error names both ends and the
    /// distance — "out of band" without positions is not actionable.
    #[test]
    fn reaching_back_three_stages_is_refused() {
        let t = Tnn::new()
            .stage("a", Stage::new(&["in", "w"], "x")) // hears back from d: 3
            .stage("b", Stage::new(&["x"], "y"))
            .stage("c", Stage::new(&["y"], "z"))
            .stage("d", Stage::new(&["z"], "w"));

        match t.build() {
            Err(TnnError::OutOfBand {
                consumer,
                producer,
                distance,
                ty,
                ..
            }) => {
                assert_eq!(consumer, "a");
                assert_eq!(producer, "d");
                assert_eq!(distance, 3);
                assert_eq!(ty, "w");
            }
            other => panic!("expected OutOfBand, got {other:?}"),
        }
    }

    /// A long FORWARD reach is refused too. It would have to become an edge
    /// that skips a stage, and the band bounds both directions.
    #[test]
    fn skipping_forward_is_refused() {
        let t = Tnn::new()
            .stage("a", Stage::new(&["in"], "x"))
            .stage("b", Stage::new(&["x"], "y"))
            .stage("c", Stage::new(&["x"], "z")); // reaches forward-2 from a
        assert!(matches!(t.build(), Err(TnnError::OutOfBand { .. })));
    }

    /// The connection count is `3n - 4` for a fully-banded cascade — linear,
    /// which is the property that makes a large one comprehensible.
    #[test]
    fn a_fully_banded_cascade_is_linear_in_connections() {
        // a→b→c→d, each hearing back one and two.
        let t = Tnn::new()
            .stage("a", Stage::new(&["in", "y", "z"], "x"))
            .stage("b", Stage::new(&["x", "z", "w"], "y"))
            .stage("c", Stage::new(&["y", "w"], "z"))
            .stage("d", Stage::new(&["z"], "w"));

        let conns = t.connections();
        assert_eq!(conns.len(), 3 * 4 - 4, "3n-4 for n=4");
        assert_eq!(
            conns.iter().filter(|c| c.link == Link::Forward).count(),
            3,
            "n-1 edges"
        );
        t.build().expect("a fully-banded cascade is valid");
    }

    /// Nodes join in the ORDER THEY ARE ADDED, and that order is the cascade.
    #[test]
    fn stages_take_their_position_from_the_order_they_are_added() {
        let t = Tnn::new()
            .push("a", Stage::new(&["in"], "x"))
            .push("b", Stage::new(&["x"], "y"))
            .push("c", Stage::new(&["y"], "z"));
        assert_eq!(t.ids(), ["a", "b", "c"]);
        let g = t.build().expect("builds");
        assert_eq!(
            g.edges_by_id(),
            vec![("a".to_string(), "b".to_string()), ("b".into(), "c".into())],
            "the chain follows insertion order"
        );
    }

    /// Removing a middle stage closes the chain over the gap: a → b → c with b
    /// gone is a → c, not two fragments.
    #[test]
    fn removing_a_stage_closes_the_chain() {
        let mut t = Tnn::new()
            .push("a", Stage::new(&["in"], "x"))
            .push("b", Stage::new(&["x"], "y"))
            .push("c", Stage::new(&["y", "x"], "z")); // c can also take x
        assert!(t.remove(Ref::Either("b")));
        assert_eq!(t.ids(), ["a", "c"]);
        // Removing something absent is not an error — a caller reconciling
        // toward a shape should not have to check first.
        assert!(!t.remove(Ref::Either("nope")));

        let g = t.build().expect("still valid");
        assert_eq!(
            g.edges_by_id(),
            vec![("a".to_string(), "c".to_string())],
            "the gap closed"
        );
    }

    /// POSITIONS ARE RELATIVE, so inserting is not an additive change: two
    /// stages that were within band can be pushed out of it by a stage added
    /// between them.
    #[test]
    fn inserting_can_push_a_connection_out_of_band() {
        // a hears back from c — exactly 2, legal.
        let t = Tnn::new()
            .push("a", Stage::new(&["in", "z"], "x"))
            .push("b", Stage::new(&["x"], "y"))
            .push("c", Stage::new(&["y"], "z"));
        assert!(Tnn::new()
            .push("a", Stage::new(&["in", "z"], "x"))
            .push("b", Stage::new(&["x"], "y"))
            .push("c", Stage::new(&["y"], "z"))
            .build()
            .is_ok());

        // Insert between a and b: a↔c is now 3 apart.
        let widened = t.insert(1, "mid", Stage::new(&["x"], "m"));
        assert_eq!(widened.ids(), ["a", "mid", "b", "c"]);
        assert!(
            matches!(
                widened.build(),
                Err(TnnError::OutOfBand { distance: 3, .. })
            ),
            "the insertion pushed a→c past the band"
        );
    }

    /// And removal is not purely subtractive: taking a stage out can bring a
    /// connection back INTO band.
    #[test]
    fn removing_can_bring_a_connection_into_band() {
        // a hears back from d — 3 apart, refused.
        let far = Tnn::new()
            .push("a", Stage::new(&["in", "w"], "x"))
            .push("b", Stage::new(&["x"], "y"))
            .push("c", Stage::new(&["y"], "z"))
            .push("d", Stage::new(&["z"], "w"));
        assert!(matches!(
            far.build(),
            Err(TnnError::OutOfBand { distance: 3, .. })
        ));

        // Drop the middle stage and rewire d onto b's output: a↔d is now 2.
        let mut near = Tnn::new()
            .push("a", Stage::new(&["in", "w"], "x"))
            .push("b", Stage::new(&["x"], "y"))
            .push("c", Stage::new(&["y"], "z"))
            .push("d", Stage::new(&["y"], "w"));
        assert!(near.remove(Ref::Either("c")));
        assert_eq!(near.ids(), ["a", "b", "d"]);
        assert!(near.build().is_ok(), "a→d is now within band");
    }

    /// Removing a producer STARVES its consumers — they keep running and simply
    /// never fire again, which looks exactly like a quiet market. Reported so a
    /// caller can decide, rather than refused: an external source may supply it.
    #[test]
    fn removing_a_producer_reports_the_inputs_it_orphaned() {
        let mut t = Tnn::new()
            .push("a", Stage::new(&["in"], "x"))
            .push("b", Stage::new(&["x"], "y"))
            .push("c", Stage::new(&["y"], "z"));
        assert!(t.remove(Ref::Either("b")));

        let orphans = t.orphaned_inputs();
        assert!(
            orphans.contains(&("c".to_string(), "y".to_string())),
            "c still wants `y`, which nothing emits now: {orphans:?}"
        );
        // `in` is orphaned too — it comes from outside the cascade, which is
        // exactly why this reports rather than refuses.
        assert!(orphans.contains(&("a".to_string(), "in".to_string())));
    }

    /// The reason the two are separate: a rename changes what an OPERATOR
    /// reads and touches nothing the kernel keys on. Were they one field, a
    /// rename would be a rewire.
    #[test]
    fn renaming_leaves_the_wiring_untouched() {
        let mut t = Tnn::new()
            .push("n1", Stage::new(&["in"], "x"))
            .push("n2", Stage::new(&["x"], "y"));
        assert_eq!(t.names(), ["n1", "n2"], "name defaults to the id");

        assert!(t.rename(Ref::Id("n1"), "fast ema"));
        assert_eq!(t.names(), ["fast ema", "n2"]);
        assert_eq!(t.ids(), ["n1", "n2"], "ids are untouched");

        // Reachable under either, and the wiring still keys on the id.
        assert_eq!(t.resolve(Ref::Name("fast ema")), Some(0));
        assert_eq!(t.resolve(Ref::Id("n1")), Some(0));
        let g = t.build().expect("builds");
        assert_eq!(
            g.edges_by_id(),
            vec![("n1".to_string(), "n2".to_string())],
            "edges reference IDs, not names"
        );
    }

    /// An ambiguous reference is refused at BUILD rather than resolved at
    /// lookup: `Ref::Either` would otherwise silently address one of two stages
    /// by a rule the caller cannot see.
    #[test]
    fn a_name_shadowing_another_stages_id_is_refused() {
        let mut t = Tnn::new()
            .push("a", Stage::new(&["in"], "x"))
            .push("b", Stage::new(&["x"], "y"));
        // Move `a` out of the way first, so the NAMES stay unique — this is
        // specifically the shadowing case, not a duplicate-name one.
        assert!(t.rename(Ref::Id("a"), "first"));
        // Now name `b` "a": names are unique, but "a" is also a stage's ID.
        assert!(t.rename(Ref::Id("b"), "a"));
        match t.build() {
            Err(TnnError::NameShadowsId {
                name,
                named,
                shadowed,
            }) => {
                assert_eq!(name, "a");
                assert_eq!(named, "b");
                assert_eq!(shadowed, "a");
            }
            other => panic!("expected NameShadowsId, got {other:?}"),
        }
    }

    /// Two stages sharing a name makes referring to either ambiguous.
    #[test]
    fn duplicate_names_are_refused() {
        let mut t = Tnn::new()
            .push("n1", Stage::new(&["in"], "x"))
            .push("n2", Stage::new(&["x"], "y"));
        assert!(t.rename(Ref::Id("n1"), "sma"));
        assert!(t.rename(Ref::Id("n2"), "sma"));
        assert_eq!(t.build().err(), Some(TnnError::DuplicateName("sma".into())));
    }

    /// Remove takes a reference, so a stage can be dropped by either handle.
    #[test]
    fn a_stage_can_be_removed_by_name_or_by_id() {
        let mut t = Tnn::new()
            .push("n1", Stage::new(&["in"], "x"))
            .push("n2", Stage::new(&["x"], "y"))
            .push("n3", Stage::new(&["y"], "z"));
        assert!(t.rename(Ref::Id("n2"), "middle"));

        assert!(t.remove(Ref::Name("middle")));
        assert_eq!(t.ids(), ["n1", "n3"]);
        assert!(t.remove(Ref::Id("n3")));
        assert_eq!(t.ids(), ["n1"]);
        assert!(!t.remove(Ref::Name("middle")), "already gone");
    }

    /// An insert changes the SEQUENCE, and the sequence is what the wiring is
    /// measured against — so an insert into a TYPED chain does not splice
    /// silently. `b` still wants `a`'s Type, and there is now a stage between
    /// them.
    ///
    /// This is the difference between a structural band (re-formed from the
    /// order, so nothing can break) and a DECLARED one (derived from Types, so
    /// an insert can separate two stages that still refer to each other).
    /// The kernel has the second, which is why `build` revalidates.
    #[test]
    fn an_insert_renumbers_and_a_typed_chain_must_be_rewired() {
        let mut t = Tnn::new()
            .push("a", Stage::new(&["in"], "x"))
            .push("b", Stage::new(&["x"], "y"))
            .push("c", Stage::new(&["y"], "z"));
        assert_eq!(t.sequence(), vec![("a", 0), ("b", 1), ("c", 2)]);

        let moved = t.insert_at(1, "mid", Stage::new(&["x"], "m"));
        assert_eq!(moved, vec!["b", "c"], "both shifted down one");
        assert_eq!(t.sequence(), vec![("a", 0), ("mid", 1), ("b", 2), ("c", 3)]);

        // `#1` meant `b` before and means `mid` after — which is exactly why
        // supervision keys on the ID rather than the position.
        match t.build() {
            Err(TnnError::OutOfBand {
                consumer,
                producer,
                distance,
                ty,
                ..
            }) => {
                assert_eq!((consumer.as_str(), producer.as_str()), ("b", "a"));
                assert_eq!((distance, ty.as_str()), (2, "x"));
            }
            other => panic!("an unrewired insert must be refused, got {other:?}"),
        }

        // Rewire `b` onto the new stage's output and the chain is whole again.
        let fixed = Tnn::new()
            .push("a", Stage::new(&["in"], "x"))
            .push("mid", Stage::new(&["x"], "m"))
            .push("b", Stage::new(&["m"], "y"))
            .push("c", Stage::new(&["y"], "z"));
        let g = fixed.build().expect("builds once b consumes the new Type");
        assert_eq!(
            g.edges_by_id(),
            vec![
                ("a".to_string(), "mid".to_string()),
                ("mid".into(), "b".into()),
                ("b".into(), "c".into()),
            ],
            "the chain follows the new order"
        );
    }

    /// Removal is the mirror: everything after the gap shifts UP.
    #[test]
    fn a_removal_renumbers_everything_after_the_gap() {
        let mut t = Tnn::new()
            .push("a", Stage::new(&["in"], "x"))
            .push("b", Stage::new(&["x"], "y"))
            .push("c", Stage::new(&["y", "x"], "z"));
        assert_eq!(
            t.remove_reporting(Ref::Id("b")),
            Some(vec!["c".to_string()]),
            "c moved up"
        );
        assert_eq!(t.sequence(), vec![("a", 0), ("c", 1)]);
        // Absent is not an error — a caller reconciling toward a shape should
        // not have to check first.
        assert_eq!(t.remove_reporting(Ref::Id("gone")), None);
    }

    /// The band is per-cascade. A wide band is a real cost, so one cascade
    /// needing it is not a reason to grant it to every other.
    #[test]
    fn the_band_is_set_per_cascade() {
        // a hears back from d — 3 stages. Refused at the default band of 2...
        let build = |band: usize| {
            Tnn::new()
                .with_band(band)
                .push("a", Stage::new(&["in", "w"], "x"))
                .push("b", Stage::new(&["x"], "y"))
                .push("c", Stage::new(&["y"], "z"))
                .push("d", Stage::new(&["z"], "w"))
                .build()
        };
        match build(DEFAULT_BAND) {
            Err(TnnError::OutOfBand { distance, band, .. }) => {
                assert_eq!((distance, band), (3, 2));
            }
            other => panic!("expected OutOfBand at the default band, got {other:?}"),
        }
        // ...and permitted at 3. Same cascade, different declared limit.
        assert!(build(3).is_ok());
    }

    /// The error names THIS cascade's band, not a global constant — otherwise it
    /// sends the reader to the wrong place to change it.
    #[test]
    fn the_refusal_names_the_band_that_was_applied() {
        let t = Tnn::new()
            .with_band(1)
            .push("a", Stage::new(&["in", "z"], "x"))
            .push("b", Stage::new(&["x"], "y"))
            .push("c", Stage::new(&["y"], "z"));
        let msg = t.build().unwrap_err().to_string();
        assert!(msg.contains("past the band of 1"), "{msg}");
    }

    /// A band of zero would forbid all feedback — a pipeline, not a TNN. That
    /// shape is expressed by declaring no backward Types, not by a limit that
    /// makes the shape impossible.
    #[test]
    fn a_band_of_zero_is_clamped_to_one() {
        assert_eq!(Tnn::new().with_band(0).band(), 1);
    }

    /// Linear at EVERY band: widening B changes the constant, not the growth.
    /// Only a complete graph is quadratic.
    #[test]
    fn connections_stay_linear_as_the_band_widens() {
        assert_eq!(connections_at(4, 2), 3 * 4 - 4); // 8
        assert_eq!(connections_at(4, 3), 4 * 4 - 7); // 9
        assert_eq!(connections_at(5, 2), 3 * 5 - 4); // 11
        assert_eq!(connections_at(5, 3), 4 * 5 - 7); // 13
        assert_eq!(connections_at(5, 4), 5 * 5 - 11); // 14

        // Doubling n doubles the count, plus a fixed correction that depends on
        // the band alone and not on n: the `1 + B(B+1)/2` constant term, which
        // is subtracted once at n and once at 2n. Linear growth, exactly.
        for band in 1..=4usize {
            let constant = 1 + band * (band + 1) / 2;
            assert_eq!(
                connections_at(20, band),
                2 * connections_at(10, band) + constant,
                "band {band}"
            );
        }

        // And the gap against a complete graph widens without limit: at 100
        // stages a band of 4 is a few hundred connections where complete is
        // nearly ten thousand.
        let complete = 100 * 99;
        assert!(
            connections_at(100, 4) * 20 < complete,
            "{} vs {complete}",
            connections_at(100, 4)
        );
        // A band wider than the cascade is capped by the cascade itself.
        assert_eq!(connections_at(3, 9), connections_at(3, 2));
        assert_eq!(connections_at(1, 4), 0);
    }

    #[test]
    fn an_empty_or_duplicated_cascade_is_refused() {
        assert_eq!(Tnn::new().build().err(), Some(TnnError::Empty));
        let dup = Tnn::new()
            .stage("a", Stage::new(&["in"], "x"))
            .stage("a", Stage::new(&["x"], "y"));
        assert_eq!(
            dup.build().err(),
            Some(TnnError::DuplicateStage("a".into()))
        );
    }

    /// One stage is a valid cascade: it emits, nothing consumes. Same as a
    /// source alone in a graph.
    #[test]
    fn a_single_stage_is_a_valid_cascade() {
        let g = Tnn::new()
            .stage("only", Stage::new(&["in"], "out"))
            .build()
            .expect("builds");
        assert_eq!(g.len(), 1);
        assert!(g.edges_by_id().is_empty());
    }
}
