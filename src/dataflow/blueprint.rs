//! **The graph, declared in code.** A blueprint is a data structure naming the
//! nodes, their config files, and the edges between them.
//!
//! This replaces "the entity database is desired state". There, a schema was a
//! record, every enabled record became an instance, edges came from `feeds`
//! relations, and a watcher reconciled the running graph against the database.
//! That bought hot reconfiguration and cost a great deal: a record could name a
//! type that does not exist, wire an edge that only fails when it is built, or
//! be edited while the graph runs.
//!
//! A blueprint is fixed when the process starts, so there is nothing to
//! reconcile — which is the same conclusion the static-graph decision reached
//! from the other direction (see `docs/planning/kernel-and-execution.md`).
//!
//! ## Topology in code, settings in files
//!
//! The split is deliberate and it is not arbitrary:
//!
//! - **Topology is code.** What is connected to what is a program's structure.
//!   It is reviewed, versioned, and diffed with the code that depends on it, and
//!   a typo is caught before anything runs.
//! - **Settings are files.** A window size, an endpoint, a threshold — these
//!   change per deployment and per operator without changing the program. Each
//!   plugin loads its own, so adding a setting touches one plugin rather than a
//!   central schema.
//!
//! The blueprint therefore carries a config *path* per node, never the settings
//! themselves.
//!
//! ## Mode is a blueprint, not a flag
//!
//! Train, test, paper and live are four blueprints over the SAME nodes. What
//! differs is only what sits on either side of the strategy:
//!
//! | | source | terminal |
//! |---|---|---|
//! | train | historical | a fitter |
//! | test | historical | simulated execution |
//! | paper | live | simulated execution |
//! | live | live | real execution |
//!
//! The strategy is identical in all of them, so it has no mode and needs no
//! branch. Two things follow.
//!
//! **Parity becomes structural.** The known backtest/live divergences exist
//! because they are separate code paths — a rate limit that cannot fire in one
//! of three implementations, an approval priced at the bar close and filled at
//! the next open. Running the same nodes under a different blueprint makes those
//! unwriteable rather than merely tested for.
//!
//! **Going live is choosing a program, not setting a value.** A mode flag is
//! something that can be flipped on a running system, by mistake, in a file.
//! Only the live blueprint ever constructs a real broker, so there is no value
//! anywhere whose accidental change starts trading.
//!
//! ## What is checked, and when
//!
//! [`Blueprint::validate`] runs before anything is built and needs no registry,
//! no filesystem and no I/O — so a blueprint can be checked in a unit test.
//! [`Blueprint::build`] then resolves types against the registry, loads each
//! config file, and hands the wiring to `GraphBuilder`, which type-checks every
//! edge against the nodes' Ports and rejects a cycle.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::dataflow::graph::{Graph, GraphBuilder};
use crate::dataflow::registry::Registry;
use crate::dataflow::service::Service;
use crate::store::entity::Entity;

/// One declared node: an id unique within the blueprint, the registry type that
/// builds it, and where its settings live.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeDecl {
    pub id: String,
    /// The registry key — `signal_source`, `map`, `event_log`, …
    pub type_name: String,
    /// Settings file, relative to the blueprint's config root. `None` means the
    /// plugin's own defaults, which is not the same as an empty file: absent is
    /// "you decide", empty is "I decided nothing".
    pub config: Option<PathBuf>,
}

impl NodeDecl {
    pub fn new(id: &str, type_name: &str) -> NodeDecl {
        NodeDecl {
            id: id.into(),
            type_name: type_name.into(),
            config: None,
        }
    }

    /// Point this node at a settings file.
    pub fn with_config(mut self, path: impl Into<PathBuf>) -> NodeDecl {
        self.config = Some(path.into());
        self
    }
}

/// Why a blueprint is not runnable.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum BlueprintError {
    #[error("BLUEPRINT.DUPLICATE_ID: '{0}' is declared more than once")]
    DuplicateId(String),
    #[error("BLUEPRINT.EMPTY_ID: a node was declared with no id")]
    EmptyId,
    #[error(
        "BLUEPRINT.UNKNOWN_EDGE: edge {from} -> {to} names '{missing}', which is not declared"
    )]
    UnknownEdge {
        from: String,
        to: String,
        missing: String,
    },
    #[error("BLUEPRINT.SELF_EDGE: '{0}' is wired to itself")]
    SelfEdge(String),
    #[error("BLUEPRINT.UNKNOWN_TYPE: '{id}' has type '{type_name}', which no plugin provides")]
    UnknownType { id: String, type_name: String },
    #[error("BLUEPRINT.CONFIG: '{id}': {path}: {msg}")]
    Config {
        id: String,
        path: String,
        msg: String,
    },
}

/// A declared graph: nodes, services, and the edges between them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Blueprint {
    pub nodes: Vec<NodeDecl>,
    /// `from -> to`, by declared id.
    pub edges: Vec<(String, String)>,
}

/// A built blueprint: the services to spawn, and the graph to run.
pub struct Built {
    pub services: Vec<(String, Box<dyn Service>)>,
    pub graph: Graph,
}

impl Blueprint {
    pub fn new() -> Blueprint {
        Blueprint::default()
    }

    pub fn node(mut self, decl: NodeDecl) -> Blueprint {
        self.nodes.push(decl);
        self
    }

    pub fn edge(mut self, from: &str, to: &str) -> Blueprint {
        self.edges.push((from.into(), to.into()));
        self
    }

    /// Check everything that can be checked without a registry, a filesystem,
    /// or building anything — so a blueprint is testable on its own.
    ///
    /// Deliberately NOT checked here: whether the types exist (that needs a
    /// registry) and whether the wiring type-checks or contains a cycle (that
    /// needs built nodes and their Ports). Both are caught by [`build`], and
    /// splitting them keeps this half free of I/O.
    ///
    /// [`build`]: Self::build
    pub fn validate(&self) -> Result<(), BlueprintError> {
        let mut seen = std::collections::BTreeSet::new();
        for n in &self.nodes {
            if n.id.trim().is_empty() {
                return Err(BlueprintError::EmptyId);
            }
            if !seen.insert(n.id.as_str()) {
                return Err(BlueprintError::DuplicateId(n.id.clone()));
            }
        }
        for (from, to) in &self.edges {
            if from == to {
                return Err(BlueprintError::SelfEdge(from.clone()));
            }
            for end in [from, to] {
                if !seen.contains(end.as_str()) {
                    return Err(BlueprintError::UnknownEdge {
                        from: from.clone(),
                        to: to.clone(),
                        missing: end.clone(),
                    });
                }
            }
        }
        Ok(())
    }

    /// Build every declared node, loading each one's settings from
    /// `config_root`, and wire the graph.
    ///
    /// A node whose type the registry provides as a *service* becomes a service;
    /// one it provides as a *node* joins the graph. Edges naming a service are
    /// dropped, exactly as the entity-DB path did: a service's Events enter by
    /// Type at whatever nodes accept them, so an edge from one is decoration.
    pub fn build(&self, registry: &Registry, config_root: &Path) -> Result<Built, BlueprintError> {
        self.validate()?;

        let mut services = Vec::new();
        let mut builder = GraphBuilder::new();
        let mut is_node = std::collections::BTreeSet::new();

        for decl in &self.nodes {
            let props = self.load_config(decl, config_root)?;
            let ent = Entity {
                id: decl.id.clone(),
                type_name: decl.type_name.clone(),
                props,
            };
            if registry.has_service(&decl.type_name) {
                let svc = registry.build_service(&decl.type_name, &ent).map_err(|e| {
                    BlueprintError::Config {
                        id: decl.id.clone(),
                        path: Self::config_label(decl),
                        msg: e.to_string(),
                    }
                })?;
                services.push((decl.id.clone(), svc));
            } else if registry.has_node(&decl.type_name) {
                let node = registry.build_node(&decl.type_name, &ent).map_err(|e| {
                    BlueprintError::Config {
                        id: decl.id.clone(),
                        path: Self::config_label(decl),
                        msg: e.to_string(),
                    }
                })?;
                is_node.insert(decl.id.clone());
                builder = builder.node(decl.id.clone(), node);
            } else {
                return Err(BlueprintError::UnknownType {
                    id: decl.id.clone(),
                    type_name: decl.type_name.clone(),
                });
            }
        }

        for (from, to) in &self.edges {
            // Both ends must be graph nodes. An edge from a service is
            // decoration — its Events enter by Type, not along an edge.
            if is_node.contains(from) && is_node.contains(to) {
                builder = builder.edge(from.clone(), to.clone());
            }
        }

        let graph = builder.build().map_err(|e| BlueprintError::Config {
            id: "<graph>".into(),
            path: "wiring".into(),
            msg: e.to_string(),
        })?;
        Ok(Built { services, graph })
    }

    fn config_label(decl: &NodeDecl) -> String {
        decl.config
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "<defaults>".into())
    }

    /// Read one node's settings. Absent path means the plugin's own defaults.
    ///
    /// A path that IS declared and cannot be read is an error, not a fallback:
    /// silently running on defaults because a settings file was misspelled is
    /// the kind of failure that is discovered much later, by its consequences.
    fn load_config(
        &self,
        decl: &NodeDecl,
        root: &Path,
    ) -> Result<BTreeMap<String, serde_json::Value>, BlueprintError> {
        let Some(rel) = &decl.config else {
            return Ok(BTreeMap::new());
        };
        let path = root.join(rel);
        let err = |msg: String| BlueprintError::Config {
            id: decl.id.clone(),
            path: path.display().to_string(),
            msg,
        };
        let text = std::fs::read_to_string(&path).map_err(|e| err(e.to_string()))?;
        match serde_json::from_str::<serde_json::Value>(&text) {
            Ok(serde_json::Value::Object(m)) => Ok(m.into_iter().collect()),
            Ok(other) => Err(err(format!(
                "expected a JSON object of settings, found {}",
                match other {
                    serde_json::Value::Array(_) => "an array",
                    serde_json::Value::Null => "null",
                    _ => "a scalar",
                }
            ))),
            Err(e) => Err(err(e.to_string())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `map` requires an explicit `output`, so the fixture writes it a settings
    /// file — which is the point of the split: the plugin states what it needs
    /// and the blueprint only says where to find it.
    fn linear(dir: &Path) -> Blueprint {
        write(dir, "mid.json", r#"{"input":"signal","output":"signal"}"#);
        Blueprint::new()
            .node(NodeDecl::new("src", "signal_source"))
            .node(NodeDecl::new("mid", "map").with_config("mid.json"))
            .node(NodeDecl::new("out", "signal_sink"))
            .edge("src", "mid")
            .edge("mid", "out")
    }

    fn write(dir: &Path, name: &str, body: &str) {
        std::fs::write(dir.join(name), body).expect("write");
    }

    #[test]
    fn a_wellformed_blueprint_validates() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(linear(dir.path()).validate(), Ok(()));
    }

    /// Structure errors are caught with NO registry and NO filesystem, so a
    /// blueprint is checkable in an ordinary unit test.
    #[test]
    fn structural_mistakes_are_caught_before_anything_is_built() {
        let dup = Blueprint::new()
            .node(NodeDecl::new("a", "map"))
            .node(NodeDecl::new("a", "map"));
        assert_eq!(
            dup.validate(),
            Err(BlueprintError::DuplicateId("a".into())),
            "a duplicate id would silently shadow one of them"
        );

        let dangling = Blueprint::new()
            .node(NodeDecl::new("a", "map"))
            .edge("a", "ghost");
        assert!(matches!(
            dangling.validate(),
            Err(BlueprintError::UnknownEdge { .. })
        ));

        let loop_ = Blueprint::new()
            .node(NodeDecl::new("a", "map"))
            .edge("a", "a");
        assert_eq!(loop_.validate(), Err(BlueprintError::SelfEdge("a".into())));

        let empty = Blueprint::new().node(NodeDecl::new("  ", "map"));
        assert_eq!(empty.validate(), Err(BlueprintError::EmptyId));
    }

    #[test]
    fn it_builds_a_runnable_graph_from_code() {
        let dir = tempfile::tempdir().unwrap();
        let built = linear(dir.path())
            .build(&Registry::kernel(), dir.path())
            .expect("builds");
        assert_eq!(built.services.len(), 1, "the source is a service");
        assert_eq!(built.graph.len(), 2, "map and sink are graph nodes");
    }

    /// Topology in code, settings in files: the blueprint names a path and the
    /// plugin reads its own settings from it.
    #[test]
    fn each_plugin_loads_its_own_settings_from_its_own_file() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "src.json", r#"{"wave":"ramp","count":3}"#);
        write(dir.path(), "mid.json", r#"{"output":"scaled","scale":2.0}"#);

        let bp = Blueprint::new()
            .node(NodeDecl::new("src", "signal_source").with_config("src.json"))
            .node(NodeDecl::new("mid", "map").with_config("mid.json"))
            .edge("src", "mid");
        let built = bp.build(&Registry::kernel(), dir.path()).expect("builds");
        assert_eq!(built.services.len(), 1);
        // The settings reached the plugin: `map` emits the configured Type.
        assert_eq!(built.graph.len(), 1);
    }

    /// A DECLARED settings file that cannot be read is an error, not a silent
    /// fallback to defaults. Running on defaults because a filename was
    /// misspelled is discovered much later, by its consequences.
    #[test]
    fn a_missing_declared_config_file_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let bp = Blueprint::new().node(NodeDecl::new("mid", "map").with_config("absent.json"));
        match bp.build(&Registry::kernel(), dir.path()) {
            Err(BlueprintError::Config { id, .. }) => assert_eq!(id, "mid"),
            other => panic!("expected a config error, got {:?}", other.map(|_| ())),
        }

        // ...and a file that is not an object of settings is refused too.
        write(dir.path(), "bad.json", "[1,2,3]");
        let bp = Blueprint::new().node(NodeDecl::new("mid", "map").with_config("bad.json"));
        match bp.build(&Registry::kernel(), dir.path()) {
            Err(BlueprintError::Config { msg, .. }) => assert!(msg.contains("array"), "{msg}"),
            other => panic!("expected a config error, got {:?}", other.map(|_| ())),
        }
    }

    #[test]
    fn an_unknown_plugin_type_is_named() {
        let dir = tempfile::tempdir().unwrap();
        let bp = Blueprint::new().node(NodeDecl::new("x", "no_such_plugin"));
        assert_eq!(
            bp.build(&Registry::kernel(), dir.path()).err(),
            Some(BlueprintError::UnknownType {
                id: "x".into(),
                type_name: "no_such_plugin".into()
            })
        );
    }

    /// The wiring is still type-checked by the graph builder — declaring an
    /// edge in code does not exempt it from the Ports contract.
    #[test]
    fn incompatible_wiring_is_still_refused() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "a.json", r#"{"output":"alpha"}"#);
        write(dir.path(), "b.json", r#"{"input":"beta","output":"gamma"}"#);
        let bp = Blueprint::new()
            .node(NodeDecl::new("a", "map").with_config("a.json"))
            .node(NodeDecl::new("b", "map").with_config("b.json"))
            .edge("a", "b");
        assert!(
            bp.build(&Registry::kernel(), dir.path()).is_err(),
            "`a` emits alpha, `b` accepts beta — the edge must not build"
        );
    }
}
