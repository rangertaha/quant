//! The plugin registry — type name → factory.
//!
//! A factory turns one enabled config record (an [`Entity`] from the entity DB)
//! into a running plugin: a function [`Node`] or a long-lived [`Service`]. The
//! registry is where **compiled plugins and directory-loaded script plugins
//! meet**: [`Registry::kernel`] registers the domain-free ones, and the
//! `rhai_node` factory loads a `.rhai` file from a path named in the config — so
//! a plugin does not have to be compiled in, and both kinds coexist in one
//! graph.
//!
//! **The kernel registers no domain plugins.** Everything here works on Events
//! carrying arbitrary fields and knows nothing about any application. Domain
//! plugins live outside the kernel and register themselves into a `Registry`;
//! see [`crate::plugins::dataflow`].

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, RwLock};

use crate::builtin::{EventLogSink, ReplaySource, ScriptNode};
use crate::node::Node;
use crate::service::Service;
use crate::signal::{Map, SignalSink, SignalSource};


/// One plugin's configuration: what to build, and with what settings.
///
/// The kernel's OWN config record, deliberately — it was previously the
/// application's database entity, which meant the kernel knew where settings
/// came from. It has no business knowing: a file, a database, or a literal in a
/// test are all the same to it, and importing a storage type would have been a
/// domain leak wearing a config-shaped hat.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PluginConfig {
    /// Unique within a graph. Becomes the node's id, and what supervision and
    /// telemetry report against.
    pub id: String,
    /// Which registered factory builds it.
    pub type_name: String,
    /// The plugin's own settings. Untyped here because the kernel does not know
    /// what any plugin needs — the factory reads what it requires and refuses
    /// what it cannot.
    pub props: std::collections::BTreeMap<String, serde_json::Value>,
}

impl PluginConfig {
    pub fn new(id: &str, type_name: &str) -> PluginConfig {
        PluginConfig {
            id: id.into(),
            type_name: type_name.into(),
            props: Default::default(),
        }
    }

    /// Set one setting (builder style) — for tests and for callers assembling
    /// config in code rather than reading it from a file.
    pub fn with(mut self, key: &str, value: serde_json::Value) -> PluginConfig {
        self.props.insert(key.into(), value);
        self
    }
}

/// The kernel's config record, under the name the factories use.
pub type Entity = PluginConfig;

/// Why a config record would not become a plugin instance.
#[derive(Debug, thiserror::Error)]
pub enum FactoryError {
    #[error("PLUGIN.BAD_CONFIG: {id}: {msg}")]
    BadConfig { id: String, msg: String },
    #[error(
        "PLUGIN.RESERVED_TYPE: {id}: a config-defined plugin may not emit \
         '{ty}' — only a compiled node may mint a reserved Type"
    )]
    ReservedType { id: String, ty: String },
}

pub fn bad(ent: &Entity, msg: impl Into<String>) -> FactoryError {
    FactoryError::BadConfig {
        id: ent.id.clone(),
        msg: msg.into(),
    }
}

/// Types that only trusted, COMPILED nodes may mint.
///
/// The kernel provides the mechanism and holds no opinion about the contents:
/// which Types are reserved is the domain's policy, installed by whoever
/// registers the compiled nodes that mint them (see
/// [`crate::plugins::dataflow`]). A kernel with no domain registered reserves
/// nothing, which is correct — there is nothing privileged to protect.
///
/// **Additive only.** [`reserve`](Self::reserve) extends the set and there is no
/// way to remove from it, so a later registration can never widen what a
/// config-defined plugin is allowed to emit. Combined with the set being
/// reachable only from compiled code, that makes "a script cannot mint this"
/// structural rather than conventional.
#[derive(Default, Clone)]
pub struct ReservedTypes(Arc<RwLock<BTreeSet<String>>>);

impl ReservedTypes {
    /// Reserve more Types. Additive; never removes.
    pub fn reserve(&self, types: &[&str]) {
        let mut g = self.0.write().unwrap_or_else(|e| e.into_inner());
        for t in types {
            g.insert((*t).to_string());
        }
    }

    pub fn contains(&self, ty: &str) -> bool {
        self.0
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .contains(ty)
    }

    /// Every reserved Type, sorted — for diagnostics and tests.
    pub fn all(&self) -> Vec<String> {
        self.0
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .cloned()
            .collect()
    }

    /// The reserved-Type rule for CONFIG-CHOSEN outputs: any factory that lets a
    /// config record pick an output measurement must refuse the reserved ones —
    /// otherwise "only a compiled node mints this" is one config away from
    /// false. Compiled nodes with fixed Ports don't need this; every free-form
    /// output does.
    pub fn check(&self, ent: &Entity, output: &str) -> Result<(), FactoryError> {
        if self.contains(output) {
            return Err(FactoryError::ReservedType {
                id: ent.id.clone(),
                ty: output.to_string(),
            });
        }
        Ok(())
    }
}

/// Read a text property.
pub fn text(ent: &Entity, key: &str) -> Option<String> {
    ent.props
        .get(key)
        .and_then(|v| v.as_str())
        .map(String::from)
}

/// Read a numeric property as usize.
pub fn num(ent: &Entity, key: &str) -> Option<usize> {
    ent.props
        .get(key)
        .and_then(|v| v.as_u64())
        .map(|v| v as usize)
}

/// Read a numeric property as i64.
pub fn num_i64(ent: &Entity, key: &str) -> Option<i64> {
    ent.props.get(key).and_then(|v| v.as_i64())
}

/// Read a numeric property as f64.
pub fn num_f64(ent: &Entity, key: &str) -> Option<f64> {
    ent.props.get(key).and_then(|v| v.as_f64())
}

/// Read a boolean property, defaulting when absent.
pub fn flag(ent: &Entity, key: &str, default: bool) -> bool {
    ent.props
        .get(key)
        .and_then(|v| v.as_bool())
        .unwrap_or(default)
}

/// Split a comma-separated Types list ("tick,sma") into owned names.
pub fn types_list(s: &str) -> Vec<String> {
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
    reserved: ReservedTypes,
}

impl Registry {
    pub fn new() -> Self {
        Registry::default()
    }

    /// The DOMAIN-FREE plugins — everything needed to build, run, and observe a
    /// graph without any application vocabulary in it:
    ///
    /// - `signal_source` (service) — a synthetic series with fault injection.
    /// - `signal_sink` (node) — counts what reaches it; the end of the line.
    /// - `replay_source` (service) — `events`: JSON array of Events.
    /// - `event_log` (node) — optional `accepts`, optional `path`.
    /// - `rhai_node` (node) — `path` to a `.rhai` file, `inputs`, `outputs`:
    ///   the directory-loaded plugin.
    ///
    /// Domain plugins are registered on top by the composition root; the kernel
    /// does not know they exist.
    pub fn kernel() -> Self {
        let mut r = Registry::new();
        let reserved = r.reserved.clone();
        let reserved_for_map = reserved.clone();

        let reserved_for_source = reserved.clone();
        r.register_service("signal_source", move |ent| {
            let output = text(ent, "output").unwrap_or_else(|| DEFAULT_TYPE.into());
            // A source picks its output Type from config, so it is subject to
            // the reserved rule like every other free-form output. It was NOT
            // checked, and it is a source — so `output: "approved_order"` put
            // synthetic values straight into the graph, where the broker
            // consumes them and the gated venue broker signs them. Every
            // sibling factory checked; this one did not even capture the policy.
            reserved_for_source.check(ent, &output)?;
            let spec = signal_spec(ent)?;
            let src = SignalSource::new(&ent.id, &output, spec);
            let start_ts = num_i64(ent, "start_ts").unwrap_or(0);
            let ts_step = num_i64(ent, "ts_step").unwrap_or(DEFAULT_TS_STEP_NS);
            Ok(Box::new(src.with_timestamps(start_ts, ts_step)))
        });

        r.register_node("map", move |ent| {
            let input = text(ent, "input").unwrap_or_else(|| DEFAULT_TYPE.into());
            let output = text(ent, "output").ok_or_else(|| bad(ent, "missing \'output\'"))?;
            reserved_for_map.check(ent, &output)?;
            let field = text(ent, "field").unwrap_or_else(|| VALUE_FIELD.into());
            let scale = num_f64(ent, "scale").unwrap_or(1.0);
            let offset = num_f64(ent, "offset").unwrap_or(0.0);
            if !scale.is_finite() || !offset.is_finite() {
                return Err(bad(ent, "scale and offset must be finite"));
            }
            Ok(Box::new(Map::new(&input, &output, &field, scale, offset)))
        });

        r.register_node("signal_sink", |ent| {
            let accepts = types_list(&text(ent, "accepts").unwrap_or_else(|| DEFAULT_TYPE.into()));
            if accepts.is_empty() {
                return Err(bad(ent, "a signal_sink needs at least one input Type"));
            }
            let refs: Vec<&str> = accepts.iter().map(String::as_str).collect();
            let keep = num(ent, "keep").unwrap_or(0);
            Ok(Box::new(SignalSink::new(&refs, keep)))
        });

        let res = reserved.clone();
        r.register_service("replay_source", move |ent| {
            let json = text(ent, "events").ok_or_else(|| bad(ent, "missing 'events'"))?;
            let replay = ReplaySource::from_json(&json)
                .map_err(|e| bad(ent, format!("bad 'events' JSON: {e}")))?;
            // A replay's outputs are whatever the recording contains — which
            // makes it a config-chosen-output factory, subject to the reserved
            // rule: a DB record must not forge privileged Types into the
            // stream. Replaying a REAL EventLog (which legitimately contains
            // them) is the explicit, auditable exception: set
            // `allow_reserved: true` — an operator choice, like bounded
            // lateness.
            if !flag(ent, "allow_reserved", false) {
                for o in &replay.ports().outputs {
                    res.check(ent, o)?;
                }
            }
            Ok(Box::new(replay))
        });

        r.register_node("event_log", |ent| {
            let accepts = text(ent, "accepts").unwrap_or_else(|| DEFAULT_TYPE.into());
            let accepts = types_list(&accepts);
            let refs: Vec<&str> = accepts.iter().map(String::as_str).collect();
            let path = text(ent, "path").map(std::path::PathBuf::from);
            Ok(Box::new(EventLogSink::new(&refs, path)))
        });

        let res = reserved.clone();
        r.register_node("rhai_node", move |ent| {
            let path = text(ent, "path").ok_or_else(|| bad(ent, "missing 'path'"))?;
            let inputs = types_list(&text(ent, "inputs").unwrap_or_default());
            let outputs = types_list(&text(ent, "outputs").unwrap_or_default());
            if inputs.is_empty() || outputs.is_empty() {
                return Err(bad(ent, "a rhai_node needs 'inputs' and 'outputs'"));
            }
            // THE reserved-Type rule: a config-defined script cannot mint a
            // privileged Type, no matter what its config claims.
            for o in &outputs {
                res.check(ent, o)?;
            }
            let i: Vec<&str> = inputs.iter().map(String::as_str).collect();
            let o: Vec<&str> = outputs.iter().map(String::as_str).collect();
            let node = ScriptNode::load(std::path::Path::new(&path), &i, &o)
                .map_err(|e| bad(ent, e.to_string()))?;
            Ok(Box::new(node))
        });

        r
    }

    /// The reserved-Type set, for a domain to extend and a factory to consult.
    pub fn reserved(&self) -> ReservedTypes {
        self.reserved.clone()
    }

    /// Reserve Types to compiled nodes. Additive — see [`ReservedTypes`].
    pub fn reserve_outputs(&mut self, types: &[&str]) {
        self.reserved.reserve(types);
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

use crate::signal::{DEFAULT_TS_STEP_NS, DEFAULT_TYPE, VALUE_FIELD};

/// Build a [`synth::Spec`](crate::synth::Spec) from a config record. An unknown
/// wave name is REFUSED rather than defaulted: a typo that quietly produced a
/// flat line would look like a working source that never triggers anything.
fn signal_spec(ent: &Entity) -> Result<crate::synth::Spec, FactoryError> {
    use crate::synth::{Faults, Spec, Wave};
    let wave = match text(ent, "wave") {
        Some(w) => Wave::parse(&w).ok_or_else(|| bad(ent, format!("unknown wave '{w}'")))?,
        None => Wave::default(),
    };
    let ms = |key: &str| num(ent, key).map(|v| std::time::Duration::from_millis(v as u64));
    Ok(Spec {
        wave,
        start: num_f64(ent, "start").unwrap_or(100.0),
        step: num_f64(ent, "step").unwrap_or(1.0),
        period: num(ent, "period").unwrap_or(10) as u64,
        seed: num(ent, "seed").unwrap_or(42) as u64,
        count: num(ent, "count").map(|v| v as u64),
        interval: ms("interval_ms").unwrap_or(std::time::Duration::ZERO),
        faults: Faults {
            error_after: num(ent, "error_after").map(|v| v as u64),
            close_after: num(ent, "close_after").map(|v| v as u64),
            stall_after: num(ent, "stall_after").map(|v| v as u64),
            delay: ms("delay_ms"),
        },
    })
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

    /// The kernel builds a complete, runnable graph from config records with no
    /// application vocabulary anywhere in it.
    #[test]
    fn the_kernel_plugins_build_from_config_records() {
        let r = Registry::kernel();
        assert!(r.has_service("signal_source") && r.has_service("replay_source"));
        assert!(r.has_node("signal_sink") && r.has_node("event_log") && r.has_node("rhai_node"));

        let src = r
            .build_service(
                "signal_source",
                &entity(
                    "signal_source",
                    &[("wave", json!("ramp")), ("count", json!(3))],
                ),
            )
            .unwrap();
        assert_eq!(src.ports().outputs, vec!["signal"]);
        assert!(src.ports().inputs.is_empty(), "a source consumes nothing");

        let sink = r
            .build_node("signal_sink", &entity("signal_sink", &[]))
            .unwrap();
        assert!(sink.ports().accepts("signal"));
        assert!(sink.ports().outputs.is_empty(), "a sink is the end");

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

    /// A source Type is configurable, and so is the sink that accepts it — the
    /// wiring contract is data, not a hard-coded name.
    #[test]
    fn a_source_and_sink_take_their_types_from_config() {
        let r = Registry::kernel();
        let src = r
            .build_service(
                "signal_source",
                &entity("signal_source", &[("output", json!("temperature"))]),
            )
            .unwrap();
        assert_eq!(src.ports().outputs, vec!["temperature"]);

        let sink = r
            .build_node(
                "signal_sink",
                &entity(
                    "signal_sink",
                    &[("accepts", json!("temperature, pressure"))],
                ),
            )
            .unwrap();
        assert!(sink.ports().accepts("temperature") && sink.ports().accepts("pressure"));
    }

    /// An unknown waveform is REFUSED, not quietly defaulted: a typo that
    /// produced a flat line would look like a working source that never fires.
    #[test]
    fn an_unknown_wave_is_a_named_error() {
        let r = Registry::kernel();
        let err = r
            .build_service(
                "signal_source",
                &entity("signal_source", &[("wave", json!("sawtooth"))]),
            )
            .err()
            .expect("an unknown wave must be refused")
            .to_string();
        assert!(err.contains("PLUGIN.BAD_CONFIG"), "{err}");
        assert!(err.contains("sawtooth"), "{err}");
    }

    /// Fault injection is configurable, which is what makes a config-defined DAG
    /// able to exercise its own failure paths.
    #[test]
    fn a_source_takes_its_faults_from_config() {
        let r = Registry::kernel();
        assert!(r
            .build_service(
                "signal_source",
                &entity(
                    "signal_source",
                    &[
                        ("stall_after", json!(2)),
                        ("error_after", json!(5)),
                        ("delay_ms", json!(1)),
                    ],
                ),
            )
            .is_ok());
    }

    #[test]
    fn a_bad_config_is_a_named_error() {
        let r = Registry::kernel();
        let err = r
            .build_node("rhai_node", &entity("rhai_node", &[]))
            .err()
            .expect("missing path must fail")
            .to_string();
        assert!(err.contains("PLUGIN.BAD_CONFIG"), "{err}");
        assert!(err.contains("path"), "{err}");
    }

    /// A sink with no declared Types would accept nothing and silently sit
    /// dead in the graph — refuse it instead.
    #[test]
    fn a_sink_accepting_nothing_is_refused() {
        let r = Registry::kernel();
        let err = r
            .build_node(
                "signal_sink",
                &entity("signal_sink", &[("accepts", json!(" , "))]),
            )
            .err()
            .expect("a sink that accepts nothing must be refused")
            .to_string();
        assert!(err.contains("PLUGIN.BAD_CONFIG"), "{err}");
    }
}
