//! Signals published by bots, for other bots.
//!
//! `ctx.publish("regime", "risk_off")` in one script becomes
//! `ctx.signal("regime")` in another. Mechanically this is just a
//! [`SignalSource`](super::SignalSource) whose values arrive from inside the
//! process rather than from a venue — which is the point: a bot-published
//! signal is logged, ordered, recorded and validated by exactly the same code
//! as a funding rate, so it cannot become a second, weaker path.
//!
//! The two rules that keep it deterministic (docs/bots/index.md) are enforced
//! elsewhere, deliberately:
//!
//! - **The one-bar lag** lives in `SignalBook::visible_at`, as a `<` rather
//!   than a `<=`. Enforcing it here instead would leave a direct book write as
//!   a way around it.
//! - **Cycle rejection** lives in [`SignalGraph`], checked at submission.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};

use crate::core::signal::{SignalName, SignalSpec, SignalValue};
use crate::core::{Error, Result};
use crate::plugins::ingress::signal_source::SignalSource;

/// A source fed by bots inside this process.
pub struct PublishedSignals {
    specs: Vec<SignalSpec>,
    pending: Vec<SignalValue>,
}

impl PublishedSignals {
    /// `specs` are the signals bots have declared they publish.
    pub fn new(specs: Vec<SignalSpec>) -> Self {
        PublishedSignals {
            specs,
            pending: Vec::new(),
        }
    }

    /// Queue a value for delivery on the next poll.
    ///
    /// Refused if no bot declared this signal. Undeclared publishing would let
    /// a bot conjure a signal at runtime that no other bot could have been
    /// validated against, and that the cycle check never saw.
    pub fn publish(&mut self, value: SignalValue) -> Result<()> {
        let Some(spec) = self.specs.iter().find(|s| s.name == value.name) else {
            return Err(Error::UnknownSignal(value.name.to_string()));
        };
        if !spec.accepts(&value) {
            return Err(Error::BadSignalValue {
                name: value.name.to_string(),
                reason: format!(
                    "declared {} but published {}",
                    spec.kind,
                    value.value.kind()
                ),
            });
        }
        self.pending.push(value);
        Ok(())
    }

    pub fn pending(&self) -> usize {
        self.pending.len()
    }
}

impl SignalSource for PublishedSignals {
    fn name(&self) -> &str {
        "bots"
    }

    fn signals(&self) -> Vec<SignalSpec> {
        self.specs.clone()
    }

    fn poll(&mut self, _now: DateTime<Utc>) -> Result<Vec<SignalValue>> {
        Ok(std::mem::take(&mut self.pending))
    }
}

/// The publish/subscribe graph across all loaded bots.
///
/// Bot A publishing `regime` and subscribing to `vol`, while bot B publishes
/// `vol` and subscribes to `regime`, is a cycle. With the one-bar lag it would
/// not deadlock — it would do something worse, converging on values that depend
/// on how many bars have elapsed since startup, which no backtest reproduces.
///
/// So it is rejected at submission, where the fix is to edit a script, rather
/// than diagnosed later from a divergence report.
#[derive(Default)]
pub struct SignalGraph {
    /// bot -> what it publishes
    publishes: BTreeMap<String, BTreeSet<SignalName>>,
    /// bot -> what it subscribes to
    subscribes: BTreeMap<String, BTreeSet<SignalName>>,
}

impl SignalGraph {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_bot(
        &mut self,
        bot: impl Into<String>,
        publishes: &[SignalName],
        subscribes: &[SignalName],
    ) {
        let bot = bot.into();
        self.publishes
            .entry(bot.clone())
            .or_default()
            .extend(publishes.iter().cloned());
        self.subscribes
            .entry(bot)
            .or_default()
            .extend(subscribes.iter().cloned());
    }

    /// Reject a cyclic graph.
    ///
    /// Edges run bot -> bot: an edge from A to B means B consumes something A
    /// publishes, so A must decide first. A cycle means no such order exists.
    pub fn validate(&self) -> Result<()> {
        // producer -> consumers
        let mut edges: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
        for (producer, published) in &self.publishes {
            for (consumer, wanted) in &self.subscribes {
                if producer == consumer {
                    // A bot reading its own signal is a self-loop, but a
                    // harmless one: the one-bar lag means it reads its own
                    // PREVIOUS value, which is just state. Not a cycle.
                    continue;
                }
                if published.intersection(wanted).next().is_some() {
                    edges.entry(producer).or_default().insert(consumer);
                }
            }
        }

        // Iterative DFS with a three-colour marking. Recursion would blow the
        // stack on a deep chain built from a directory of bots, and this runs
        // on operator input.
        #[derive(Clone, Copy, PartialEq)]
        enum Mark {
            Open,
            Done,
        }
        let mut marks: BTreeMap<&str, Mark> = BTreeMap::new();
        let nodes: Vec<&str> = self.publishes.keys().map(|s| s.as_str()).collect();

        for start in nodes {
            if marks.contains_key(start) {
                continue;
            }
            // (node, whether we are entering or leaving it)
            let mut stack: Vec<(&str, bool)> = vec![(start, false)];
            while let Some((node, leaving)) = stack.pop() {
                if leaving {
                    marks.insert(node, Mark::Done);
                    continue;
                }
                match marks.get(node) {
                    Some(Mark::Done) => continue,
                    Some(Mark::Open) => {
                        return Err(Error::Other(anyhow::anyhow!(
                            "VALIDATION.CYCLE_DETECTED: bots form a publish/subscribe \
                             cycle through '{node}'"
                        )))
                    }
                    None => {}
                }
                marks.insert(node, Mark::Open);
                stack.push((node, true));
                for next in edges.get(node).into_iter().flatten() {
                    if marks.get(*next) != Some(&Mark::Done) {
                        stack.push((next, false));
                    }
                }
            }
        }
        Ok(())
    }

    /// Every signal subscribed to but published by nobody.
    ///
    /// Not an error here — an external source may provide it. The registry is
    /// what decides, in `validate_subscriptions`.
    pub fn unsatisfied(&self) -> Vec<SignalName> {
        let produced: BTreeSet<&SignalName> = self.publishes.values().flatten().collect();
        let mut out: Vec<SignalName> = self
            .subscribes
            .values()
            .flatten()
            .filter(|n| !produced.contains(n))
            .cloned()
            .collect();
        out.sort();
        out.dedup();
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::signal::SignalDatum;
    use chrono::{Duration, TimeZone};

    fn t(secs: i64) -> DateTime<Utc> {
        Utc.timestamp_opt(secs, 0).single().unwrap()
    }

    fn name(s: &str) -> SignalName {
        SignalName::new(s).unwrap()
    }

    fn regime_spec() -> SignalSpec {
        SignalSpec::text("regime", Duration::hours(2)).unwrap()
    }

    fn regime(v: &str, ts: i64) -> SignalValue {
        SignalValue::immediate(name("regime"), t(ts), SignalDatum::Text(v.into())).unwrap()
    }

    #[test]
    fn a_published_value_is_delivered_on_the_next_poll() {
        let mut src = PublishedSignals::new(vec![regime_spec()]);
        src.publish(regime("risk_off", 0)).unwrap();

        let got = src.poll(t(60)).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].value, SignalDatum::Text("risk_off".into()));
        assert_eq!(src.poll(t(120)).unwrap().len(), 0, "drained, not repeated");
    }

    #[test]
    fn publishing_an_undeclared_signal_is_refused() {
        let mut src = PublishedSignals::new(vec![]);
        let err = src.publish(regime("risk_off", 0)).expect_err("refused");
        assert_eq!(err.code(), "VALIDATION.UNKNOWN_SIGNAL");
    }

    #[test]
    fn publishing_the_wrong_type_is_refused() {
        let mut src = PublishedSignals::new(vec![regime_spec()]);
        let wrong = SignalValue::immediate(name("regime"), t(0), SignalDatum::Float(1.0)).unwrap();

        let err = src.publish(wrong).expect_err("refused");
        assert_eq!(err.code(), "DATA.BAD_SIGNAL");
    }

    // -- graph -------------------------------------------------------------

    #[test]
    fn a_chain_of_bots_is_acyclic() {
        let mut g = SignalGraph::new();
        g.add_bot("a", &[name("vol")], &[]);
        g.add_bot("b", &[name("regime")], &[name("vol")]);
        g.add_bot("c", &[], &[name("regime")]);
        assert!(g.validate().is_ok());
    }

    #[test]
    fn a_two_bot_cycle_is_rejected() {
        let mut g = SignalGraph::new();
        g.add_bot("a", &[name("regime")], &[name("vol")]);
        g.add_bot("b", &[name("vol")], &[name("regime")]);

        let err = g.validate().expect_err("must be rejected");
        assert!(err.to_string().contains("CYCLE_DETECTED"), "{err}");
    }

    #[test]
    fn a_longer_cycle_is_rejected() {
        let mut g = SignalGraph::new();
        g.add_bot("a", &[name("x")], &[name("z")]);
        g.add_bot("b", &[name("y")], &[name("x")]);
        g.add_bot("c", &[name("z")], &[name("y")]);

        assert!(g.validate().is_err());
    }

    /// Reading your own signal is reading your own PREVIOUS value — that is
    /// state, not a cycle, and rejecting it would ban a legitimate pattern.
    #[test]
    fn a_bot_subscribing_to_its_own_signal_is_allowed() {
        let mut g = SignalGraph::new();
        g.add_bot("a", &[name("regime")], &[name("regime")]);
        assert!(g.validate().is_ok());
    }

    /// A diamond has two paths to the same bot but no cycle. A naive
    /// "already visited" check that never marks nodes done would report one.
    #[test]
    fn a_diamond_is_not_a_cycle() {
        let mut g = SignalGraph::new();
        g.add_bot("top", &[name("a"), name("b")], &[]);
        g.add_bot("left", &[name("l")], &[name("a")]);
        g.add_bot("right", &[name("r")], &[name("b")]);
        g.add_bot("bottom", &[], &[name("l"), name("r")]);

        assert!(g.validate().is_ok());
    }

    #[test]
    fn a_signal_nobody_publishes_is_reported_as_unsatisfied() {
        let mut g = SignalGraph::new();
        g.add_bot("a", &[], &[name("funding_rate"), name("vol")]);
        g.add_bot("b", &[name("vol")], &[]);

        assert_eq!(g.unsatisfied(), vec![name("funding_rate")]);
    }
}
