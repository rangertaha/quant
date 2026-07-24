//! The plugin registry — type name → factory.
//!
//! A factory turns one enabled config record (an [`Entity`] from the entity DB)
//! into a running plugin: a function [`Node`] or a long-lived [`Service`]. The
//! registry is where **compiled built-ins and directory-loaded script plugins
//! meet**: `with_builtins` registers the compiled ones, and the `rhai_node`
//! factory loads a `.rhai` file from a path named in the config — so a plugin
//! does not have to be compiled in, and both kinds coexist in one graph.

use std::collections::HashMap;

use crate::dataflow::builtin::{
    EventLogSink, PaperBroker, ReplaySource, RiskGate, ScriptNode, Sma, ThresholdStrategy, FRAC_ONE,
};
use crate::dataflow::node::Node;
use crate::dataflow::service::Service;
use crate::store::entity::Entity;

/// Types only trusted, compiled nodes may mint. `approved_order` is the money
/// Type — only the risk gate emits it, which is what makes "a strategy cannot
/// reach a broker" a structural guarantee. `target` is reserved too: only a
/// strategy node decides. And `fill` — a forged fill would corrupt every
/// position downstream; only a broker node reports executions. A config-defined
/// script declaring any of these as an output is refused at build time, so the
/// rule cannot be configured away. ONE explicit exception: a `replay_source`
/// with `allow_reserved: true` may re-emit a recorded EventLog containing
/// reserved Types — the replay/backtest switch, deliberately auditable.
pub const RESERVED_OUTPUT_TYPES: &[&str] = &["approved_order", "target", "fill"];

/// Why a config record would not become a plugin instance.
#[derive(Debug, thiserror::Error)]
pub enum FactoryError {
    #[error("PLUGIN.BAD_CONFIG: {id}: {msg}")]
    BadConfig { id: String, msg: String },
    #[error(
        "PLUGIN.RESERVED_TYPE: {id}: a script plugin may not emit '{ty}' — \
         only the built-in risk/strategy nodes mint reserved Types"
    )]
    ReservedType { id: String, ty: String },
}

fn bad(ent: &Entity, msg: impl Into<String>) -> FactoryError {
    FactoryError::BadConfig {
        id: ent.id.clone(),
        msg: msg.into(),
    }
}

/// The reserved-Type rule for CONFIG-CHOSEN outputs: any factory that lets a
/// config record pick an output measurement must refuse the reserved ones —
/// otherwise "only the gate mints approved_order" is one config away from
/// false. Compiled nodes with fixed Ports don't need this; every free-form
/// output does.
fn check_free_output(ent: &Entity, output: &str) -> Result<(), FactoryError> {
    if RESERVED_OUTPUT_TYPES.contains(&output) {
        return Err(FactoryError::ReservedType {
            id: ent.id.clone(),
            ty: output.to_string(),
        });
    }
    Ok(())
}

/// Read a text property.
fn text(ent: &Entity, key: &str) -> Option<String> {
    ent.props
        .get(key)
        .and_then(|v| v.as_str())
        .map(String::from)
}

/// Read a numeric property as usize.
fn num(ent: &Entity, key: &str) -> Option<usize> {
    ent.props
        .get(key)
        .and_then(|v| v.as_u64())
        .map(|v| v as usize)
}

/// Read a numeric property as i64 (scaled money/fraction fields).
fn num_i64(ent: &Entity, key: &str) -> Option<i64> {
    ent.props.get(key).and_then(|v| v.as_i64())
}

/// Split a comma-separated Types list ("tick,sma") into owned names.
fn types_list(s: &str) -> Vec<String> {
    s.split(',')
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .collect()
}

type NodeFactory = Box<dyn Fn(&Entity) -> Result<Box<dyn Node>, FactoryError> + Send + Sync>;
type ServiceFactory = Box<dyn Fn(&Entity) -> Result<Box<dyn Service>, FactoryError> + Send + Sync>;

/// Plugin factories by schema (type) name.
#[derive(Default)]
pub struct Registry {
    nodes: HashMap<String, NodeFactory>,
    services: HashMap<String, ServiceFactory>,
}

impl Registry {
    pub fn new() -> Self {
        Registry::default()
    }

    /// The stage-B built-ins:
    ///
    /// - `replay_source` (service) — `events`: JSON array of Events.
    /// - `sma` (node) — `window`; optional `input`/`output`/`field`.
    /// - `event_log` (node) — optional `accepts` ("tick,sma"), optional `path`.
    /// - `rhai_node` (node) — `path` to a `.rhai` file, `inputs`, `outputs`:
    ///   the directory-loaded plugin.
    pub fn with_builtins() -> Self {
        let mut r = Registry::new();

        r.register_service("replay_source", |ent| {
            let json = text(ent, "events").ok_or_else(|| bad(ent, "missing 'events'"))?;
            let replay = ReplaySource::from_json(&json)
                .map_err(|e| bad(ent, format!("bad 'events' JSON: {e}")))?;
            // A replay's outputs are whatever the recording contains — which
            // makes it a config-chosen-output factory, subject to the reserved
            // rule: a DB record must not forge fills/orders into the stream.
            // Replaying a REAL EventLog (which legitimately contains those
            // Types) is the explicit, auditable exception: set
            // `allow_reserved: true` — the replay/backtest switch, an operator
            // choice like bounded lateness.
            let allow_reserved = ent
                .props
                .get("allow_reserved")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if !allow_reserved {
                for o in &replay.ports().outputs {
                    check_free_output(ent, o)?;
                }
            }
            Ok(Box::new(replay))
        });

        r.register_node("sma", |ent| {
            let window = num(ent, "window").ok_or_else(|| bad(ent, "missing 'window'"))?;
            let input = text(ent, "input").unwrap_or_else(|| "tick".into());
            let output = text(ent, "output").unwrap_or_else(|| "sma".into());
            check_free_output(ent, &output)?;
            let field = text(ent, "field").unwrap_or_else(|| "px".into());
            Ok(Box::new(Sma::new(&input, &output, &field, window)))
        });

        r.register_node("event_log", |ent| {
            let accepts = text(ent, "accepts").unwrap_or_else(|| "tick,sma".into());
            let accepts = types_list(&accepts);
            let refs: Vec<&str> = accepts.iter().map(String::as_str).collect();
            let path = text(ent, "path").map(std::path::PathBuf::from);
            Ok(Box::new(EventLogSink::new(&refs, path)))
        });

        r.register_node("threshold_strategy", |ent| {
            let buy = num_i64(ent, "buy_below").ok_or_else(|| bad(ent, "missing 'buy_below'"))?;
            let sell =
                num_i64(ent, "sell_above").ok_or_else(|| bad(ent, "missing 'sell_above'"))?;
            let input = text(ent, "input").unwrap_or_else(|| "tick".into());
            let field = text(ent, "field").unwrap_or_else(|| "px".into());
            Ok(Box::new(ThresholdStrategy::new(&input, &field, buy, sell)))
        });

        r.register_node("risk", |ent| {
            let equity = num_i64(ent, "equity").ok_or_else(|| bad(ent, "missing 'equity'"))?;
            let max_frac = num_i64(ent, "max_frac").unwrap_or(FRAC_ONE);
            let deadband = num_i64(ent, "deadband").unwrap_or(0);
            let kill = ent
                .props
                .get("kill_switch")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            Ok(Box::new(RiskGate::new(equity, max_frac, deadband, kill)))
        });

        r.register_node("paper_broker", |_ent| Ok(Box::new(PaperBroker)));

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
            Ok(Box::new(crate::dataflow::feed::LiveFeed::new(
                venue, symbol,
            )))
        });

        // The gated venue broker: signs via the real EIP-712 path, NEVER sends.
        // Credentials + wallet key come from the environment BY NAME
        // (POLYMARKET_*), never from config records — the by-name rule holds.
        r.register_service("polymarket_broker", |ent| {
            let venue = match text(ent, "venue").as_deref() {
                Some("polymarket_intl") => crate::core::Venue::PolymarketIntl,
                _ => crate::core::Venue::PolymarketUs,
            };
            Ok(Box::new(crate::dataflow::venue::GatedVenueBroker::new(
                crate::plugins::egress::broker::PolymarketBroker::from_env(venue),
            )))
        });

        r.register_node("rhai_node", |ent| {
            let path = text(ent, "path").ok_or_else(|| bad(ent, "missing 'path'"))?;
            let inputs = types_list(&text(ent, "inputs").unwrap_or_default());
            let outputs = types_list(&text(ent, "outputs").unwrap_or_default());
            if inputs.is_empty() || outputs.is_empty() {
                return Err(bad(ent, "a rhai_node needs 'inputs' and 'outputs'"));
            }
            // THE reserved-Type rule: a config-defined script cannot mint the
            // money Types, no matter what its config claims.
            for o in &outputs {
                check_free_output(ent, o)?;
            }
            let i: Vec<&str> = inputs.iter().map(String::as_str).collect();
            let o: Vec<&str> = outputs.iter().map(String::as_str).collect();
            let node = ScriptNode::load(std::path::Path::new(&path), &i, &o)
                .map_err(|e| bad(ent, e.to_string()))?;
            Ok(Box::new(node))
        });

        r
    }

    /// Register a function-node factory under a schema name.
    pub fn register_node<F>(&mut self, type_name: &str, f: F)
    where
        F: Fn(&Entity) -> Result<Box<dyn Node>, FactoryError> + Send + Sync + 'static,
    {
        self.nodes.insert(type_name.into(), Box::new(f));
    }

    /// Register a service factory under a schema name.
    pub fn register_service<F>(&mut self, type_name: &str, f: F)
    where
        F: Fn(&Entity) -> Result<Box<dyn Service>, FactoryError> + Send + Sync + 'static,
    {
        self.services.insert(type_name.into(), Box::new(f));
    }

    pub fn has_node(&self, type_name: &str) -> bool {
        self.nodes.contains_key(type_name)
    }

    pub fn has_service(&self, type_name: &str) -> bool {
        self.services.contains_key(type_name)
    }

    /// Build a function node from its config record.
    pub fn build_node(&self, type_name: &str, ent: &Entity) -> Result<Box<dyn Node>, FactoryError> {
        (self.nodes[type_name])(ent)
    }

    /// Build a service from its config record.
    pub fn build_service(
        &self,
        type_name: &str,
        ent: &Entity,
    ) -> Result<Box<dyn Service>, FactoryError> {
        (self.services[type_name])(ent)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::BTreeMap;

    fn entity(type_name: &str, props: &[(&str, serde_json::Value)]) -> Entity {
        Entity {
            id: format!("entity:{type_name}-test"),
            type_name: type_name.into(),
            props: props
                .iter()
                .map(|(k, v)| (k.to_string(), v.clone()))
                .collect::<BTreeMap<_, _>>(),
        }
    }

    #[test]
    fn builtins_build_from_config_records() {
        let r = Registry::with_builtins();
        assert!(r.has_service("replay_source"));
        assert!(r.has_node("sma") && r.has_node("event_log") && r.has_node("rhai_node"));

        let sma = r
            .build_node("sma", &entity("sma", &[("window", json!(3))]))
            .unwrap();
        assert!(sma.ports().accepts("tick"));

        let sink = r
            .build_node("event_log", &entity("event_log", &[]))
            .unwrap();
        assert!(sink.ports().accepts("tick") && sink.ports().accepts("sma"));

        let svc = r
            .build_service(
                "replay_source",
                &entity("replay_source", &[("events", json!("[]"))]),
            )
            .unwrap();
        assert!(
            svc.ports().outputs.is_empty(),
            "empty recording emits nothing"
        );
    }

    /// Regression (convergence round): a replay recording carrying reserved
    /// Types (a forged fill straight into the position book) is refused by
    /// default — and permitted only via the explicit, auditable
    /// `allow_reserved` replay/backtest switch.
    #[test]
    fn a_replay_recording_with_reserved_types_needs_the_explicit_switch() {
        let r = Registry::with_builtins();
        let forged = serde_json::to_string(&vec![crate::dataflow::event::Event::new("fill", 1)
            .field("qty", crate::dataflow::event::Value::Int(1_000_000))])
        .unwrap();

        let err = r
            .build_service(
                "replay_source",
                &entity("replay_source", &[("events", json!(forged.clone()))]),
            )
            .err()
            .expect("a forged-fill recording must be refused by default")
            .to_string();
        assert!(err.contains("PLUGIN.RESERVED_TYPE"), "{err}");

        // The explicit switch — replaying a real EventLog — still works.
        let ok = r.build_service(
            "replay_source",
            &entity(
                "replay_source",
                &[("events", json!(forged)), ("allow_reserved", json!(true))],
            ),
        );
        assert!(ok.is_ok(), "the auditable replay switch permits it");
    }

    /// Regression: EVERY factory with a config-chosen output enforces the
    /// reserved rule — an `sma` record configured to emit `approved_order`
    /// was a bypass (only rhai_node checked).
    #[test]
    fn no_free_form_output_config_can_claim_a_reserved_type() {
        let r = Registry::with_builtins();
        for ty in super::RESERVED_OUTPUT_TYPES {
            let err = r
                .build_node(
                    "sma",
                    &entity("sma", &[("window", json!(2)), ("output", json!(*ty))]),
                )
                .err()
                .expect("reserved sma output must be refused")
                .to_string();
            assert!(err.contains("PLUGIN.RESERVED_TYPE"), "{err}");
        }
    }

    /// The reserved-Type rule: no config can make a script mint the money
    /// Types — the refusal happens at build time, before anything runs.
    #[test]
    fn a_script_config_cannot_claim_a_reserved_output_type() {
        let r = Registry::with_builtins();
        for ty in super::RESERVED_OUTPUT_TYPES {
            let err = r
                .build_node(
                    "rhai_node",
                    &entity(
                        "rhai_node",
                        &[
                            ("path", json!("/nonexistent.rhai")),
                            ("inputs", json!("tick")),
                            ("outputs", json!(*ty)),
                        ],
                    ),
                )
                .err()
                .expect("reserved output must be refused")
                .to_string();
            assert!(err.contains("PLUGIN.RESERVED_TYPE"), "{err}");
        }
    }

    #[test]
    fn the_decision_nodes_build_from_config() {
        let r = Registry::with_builtins();
        let strat = r
            .build_node(
                "threshold_strategy",
                &entity(
                    "threshold_strategy",
                    &[
                        ("buy_below", json!(400_000)),
                        ("sell_above", json!(600_000)),
                    ],
                ),
            )
            .unwrap();
        assert!(strat.ports().emits("target"));

        let risk = r
            .build_node("risk", &entity("risk", &[("equity", json!(1_000_000_000))]))
            .unwrap();
        assert!(risk.ports().emits("approved_order"));
        assert!(risk.ports().accepts("target"));
    }

    #[test]
    fn a_bad_config_is_a_named_error() {
        let r = Registry::with_builtins();
        let err = r
            .build_node("sma", &entity("sma", &[]))
            .err()
            .expect("missing window must fail")
            .to_string();
        assert!(err.contains("PLUGIN.BAD_CONFIG"), "{err}");
        assert!(err.contains("window"), "{err}");
    }
}
