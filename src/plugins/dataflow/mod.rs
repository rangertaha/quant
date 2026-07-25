//! **Trading plugins for the dataflow kernel.**
//!
//! The kernel ([`crate::dataflow`]) knows nothing about markets. It moves typed
//! Events between nodes and has no opinion about what the fields mean. Trading
//! is one *application* of it, and this module is that application: a set of
//! nodes and services that register themselves into a kernel
//! [`Registry`](crate::dataflow::registry::Registry).
//!
//! That separation is the point. A graph built from kernel plugins alone —
//! `signal_source → signal_sink`, a `rhai_node` between them — is a complete,
//! runnable, testable system with no money in it. Nothing here is reachable
//! from the kernel; the dependency runs one way only, which is what keeps the
//! kernel provable on its own.
//!
//! ## The money-path guarantee
//!
//! [`RESERVED_OUTPUT_TYPES`] are the Types only compiled nodes may mint. The
//! kernel supplies the *mechanism* ([`ReservedTypes`](crate::dataflow::registry::ReservedTypes))
//! and holds no list of its own; [`register`] installs the policy alongside the
//! nodes that mint those Types. The two are inseparable on purpose — registering
//! the trading nodes without reserving their Types would leave a script one
//! config line away from forging an order, so a single function does both and
//! there is no way to call one half.

pub mod broker;
pub mod feed;
pub mod indicator;
pub mod risk;
mod runtime_tests;
pub mod strategy;
pub mod venue;

use crate::dataflow::registry::{bad, num_i64, text, Registry};

/// Types only trusted, compiled nodes may mint.
///
/// `approved_order` is the money Type — only the risk gate emits it, which is
/// what makes "a strategy cannot reach a broker" a structural guarantee.
/// `target` is reserved too: only a strategy node decides. And `fill` — a forged
/// fill would corrupt every position downstream; only a broker node reports
/// executions. A config-defined script declaring any of these as an output is
/// refused at build time, so the rule cannot be configured away.
pub const RESERVED_OUTPUT_TYPES: &[&str] = &["approved_order", "target", "fill"];

/// Register every trading plugin into a kernel registry, and reserve the Types
/// they mint.
///
/// Both halves in one call, deliberately — see the module docs.
pub fn register(r: &mut Registry) {
    r.reserve_outputs(RESERVED_OUTPUT_TYPES);

    let reserved = r.reserved();
    r.register_node("sma", move |ent| {
        let window = crate::dataflow::registry::num(ent, "window")
            .ok_or_else(|| bad(ent, "missing 'window'"))?;
        let input = text(ent, "input").unwrap_or_else(|| "tick".into());
        let output = text(ent, "output").unwrap_or_else(|| "sma".into());
        reserved.check(ent, &output)?;
        let field = text(ent, "field").unwrap_or_else(|| "px".into());
        Ok(Box::new(indicator::Sma::new(
            &input, &output, &field, window,
        )))
    });

    r.register_node("threshold_strategy", |ent| {
        let buy = num_i64(ent, "buy_below").ok_or_else(|| bad(ent, "missing 'buy_below'"))?;
        let sell = num_i64(ent, "sell_above").ok_or_else(|| bad(ent, "missing 'sell_above'"))?;
        let input = text(ent, "input").unwrap_or_else(|| "tick".into());
        let field = text(ent, "field").unwrap_or_else(|| "px".into());
        Ok(Box::new(strategy::ThresholdStrategy::new(
            &input, &field, buy, sell,
        )))
    });

    r.register_node("risk", |ent| {
        let equity = num_i64(ent, "equity").ok_or_else(|| bad(ent, "missing 'equity'"))?;
        let max_frac = num_i64(ent, "max_frac").unwrap_or(strategy::FRAC_ONE);
        let deadband = num_i64(ent, "deadband").unwrap_or(0);
        let kill = crate::dataflow::registry::flag(ent, "kill_switch", false);
        Ok(Box::new(risk::RiskGate::new(
            equity, max_frac, deadband, kill,
        )))
    });

    r.register_node("paper_broker", |_ent| Ok(Box::new(broker::PaperBroker)));

    // A live venue feed: the resilient websocket streamer as a source.
    r.register_service("live_feed", |ent| {
        let venue: crate::core::Venue = text(ent, "venue")
            .ok_or_else(|| bad(ent, "missing 'venue'"))?
            .parse()
            .map_err(|e| bad(ent, format!("bad venue: {e}")))?;
        let symbol = crate::core::Symbol::new(
            text(ent, "symbol").ok_or_else(|| bad(ent, "missing 'symbol'"))?,
        )
        .map_err(|e| bad(ent, format!("bad symbol: {e}")))?;
        Ok(Box::new(feed::LiveFeed::new(venue, symbol)))
    });

    // The gated venue broker: signs via the real EIP-712 path, NEVER sends.
    // Credentials + wallet key come from the environment BY NAME
    // (POLYMARKET_*), never from config records — the by-name rule holds.
    r.register_service("polymarket_broker", |ent| {
        let venue = match text(ent, "venue").as_deref() {
            Some("polymarket_intl") => crate::core::Venue::PolymarketIntl,
            _ => crate::core::Venue::PolymarketUs,
        };
        Ok(Box::new(venue::GatedVenueBroker::new(
            crate::plugins::egress::broker::PolymarketBroker::from_env(venue),
        )))
    });
}

/// A kernel registry with the trading plugins registered — the composition root
/// for anything that runs a trading graph.
pub fn registry() -> Registry {
    let mut r = Registry::kernel();
    register(&mut r);
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::entity::Entity;
    use serde_json::json;
    use std::collections::BTreeMap;

    fn ent(type_name: &str, props: &[(&str, serde_json::Value)]) -> Entity {
        Entity {
            id: "entity:t".into(),
            type_name: type_name.into(),
            props: props
                .iter()
                .map(|(k, v)| (k.to_string(), v.clone()))
                .collect::<BTreeMap<_, _>>(),
        }
    }

    /// The kernel on its own reserves NOTHING — it has no privileged Types to
    /// protect, and inventing some would be the kernel holding a domain opinion.
    #[test]
    fn a_bare_kernel_reserves_no_types() {
        assert!(
            Registry::kernel().reserved().all().is_empty(),
            "the kernel has no domain policy"
        );
    }

    /// Registering the trading plugins installs the policy in the same call, so
    /// the nodes that mint privileged Types can never be present without the
    /// rule that protects them.
    #[test]
    fn registering_the_domain_reserves_the_types_it_mints() {
        let r = registry();
        let mut expected: Vec<String> = RESERVED_OUTPUT_TYPES
            .iter()
            .map(|s| s.to_string())
            .collect();
        expected.sort();
        assert_eq!(r.reserved().all(), expected);
        for ty in RESERVED_OUTPUT_TYPES {
            assert!(r.reserved().contains(ty), "{ty}");
        }
    }

    /// The guarantee itself: no config-defined plugin can claim a reserved Type,
    /// whatever its config says.
    #[test]
    fn no_config_defined_plugin_can_claim_a_reserved_type() {
        let r = registry();
        for ty in RESERVED_OUTPUT_TYPES {
            let e = ent(
                "rhai_node",
                &[
                    ("path", json!("/nonexistent.rhai")),
                    ("inputs", json!("tick")),
                    ("outputs", json!(ty)),
                ],
            );
            let err = r
                .build_node("rhai_node", &e)
                .err()
                .expect("a reserved output must be refused");
            assert!(
                err.to_string().contains("PLUGIN.RESERVED_TYPE"),
                "{ty}: {err}"
            );

            // ...a SOURCE, which mints straight into the graph. This one was
            // unchecked: `output: "approved_order"` reached the broker, and the
            // gated venue broker signed it.
            let e = ent("signal_source", &[("output", json!(ty))]);
            let err = r
                .build_service("signal_source", &e)
                .err()
                .expect("a reserved source output must be refused");
            assert!(
                err.to_string().contains("PLUGIN.RESERVED_TYPE"),
                "{ty}: {err}"
            );

            // ...and a `map`, whose output is equally config-chosen.
            let e = ent("map", &[("input", json!("signal")), ("output", json!(ty))]);
            let err = r
                .build_node("map", &e)
                .err()
                .expect("a reserved map output must be refused");
            assert!(
                err.to_string().contains("PLUGIN.RESERVED_TYPE"),
                "{ty}: {err}"
            );

            // ...and the same for a replay that would forge them into the stream.
            let e = ent(
                "replay_source",
                &[(
                    "events",
                    json!(format!(
                        r#"[{{"measurement":"{ty}","tags":{{}},"fields":{{}},"ts":1}}]"#
                    )),
                )],
            );
            let err = r
                .build_service("replay_source", &e)
                .err()
                .expect("a forged recording must be refused");
            assert!(
                err.to_string().contains("PLUGIN.RESERVED_TYPE"),
                "{ty}: {err}"
            );
        }
    }

    /// Reserving is additive: a second domain cannot widen what the first
    /// protected.
    #[test]
    fn reserving_never_removes() {
        let mut r = registry();
        r.reserve_outputs(&["something_else"]);
        for ty in RESERVED_OUTPUT_TYPES {
            assert!(r.reserved().contains(ty), "{ty} still reserved");
        }
        assert!(r.reserved().contains("something_else"));
    }
}
