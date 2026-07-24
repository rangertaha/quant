//! The declarative graph spec and its diff — the foundation for LIVE MUTATION.
//!
//! "Configurations can be applied to the live DAG, mutating it." The mutation
//! pipeline is: read desired state (the entity DB) → express it as a
//! [`GraphSpec`] → [`GraphSpec::diff`] against the spec of what is currently
//! running → a [`ChangeSet`] of adds/removes/replaces the reconciler applies to
//! the running slice. This file is the pure half: specs and the diff, no async,
//! no store, no money. The applying half lives in [`crate::dataflow::mutate`]
//! and the runtime's `Mutator`; the drain-before-swap discipline for
//! money-path nodes arrives with the money-path stages.

use std::collections::{BTreeMap, BTreeSet};
use std::hash::{Hash, Hasher};

/// One desired node: its id, which factory builds it, and a fingerprint of its
/// config record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeSpec {
    pub id: String,
    /// The registry factory key (the plugin's schema name).
    pub type_name: String,
    /// Fingerprint of the config — see [`config_hash`]. Change detection only.
    pub config_hash: u64,
}

/// A declarative description of a wired slice — what SHOULD be running.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GraphSpec {
    pub nodes: Vec<NodeSpec>,
    /// `from → to` edges. Duplicates are meaningless (one dependency).
    pub edges: Vec<(String, String)>,
}

/// What must change to get from `current` to `desired`. Everything is sorted,
/// so the same pair of specs always yields the identical ChangeSet.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ChangeSet {
    pub add_nodes: Vec<NodeSpec>,
    pub remove_nodes: Vec<String>,
    /// Same id, different type or config — torn down and rebuilt. (An in-place
    /// update is indistinguishable from replace at this layer; whether a swap
    /// must first DRAIN is the applier's per-node policy, not the diff's.)
    pub replace_nodes: Vec<NodeSpec>,
    pub add_edges: Vec<(String, String)>,
    pub remove_edges: Vec<(String, String)>,
}

impl ChangeSet {
    /// Nothing to do — current already matches desired.
    pub fn is_empty(&self) -> bool {
        self.add_nodes.is_empty()
            && self.remove_nodes.is_empty()
            && self.replace_nodes.is_empty()
            && self.add_edges.is_empty()
            && self.remove_edges.is_empty()
    }
}

impl GraphSpec {
    /// The changes that turn `current` into `desired`.
    ///
    /// Edge rules: an edge is compared as a set member (duplicates collapse).
    /// An edge with an endpoint in `remove_nodes` is NOT reported in
    /// `remove_edges` — removing the node removes its edges; reporting both
    /// would make the applier tear the same thing down twice. Edges between
    /// surviving nodes ARE reported individually.
    pub fn diff(current: &GraphSpec, desired: &GraphSpec) -> ChangeSet {
        let cur: BTreeMap<&str, &NodeSpec> =
            current.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
        let des: BTreeMap<&str, &NodeSpec> =
            desired.nodes.iter().map(|n| (n.id.as_str(), n)).collect();

        let mut add_nodes = Vec::new();
        let mut replace_nodes = Vec::new();
        for (id, want) in &des {
            match cur.get(id) {
                None => add_nodes.push((*want).clone()),
                Some(have) if have != want => replace_nodes.push((*want).clone()),
                Some(_) => {}
            }
        }
        let mut remove_nodes: Vec<String> = cur
            .keys()
            .filter(|id| !des.contains_key(**id))
            .map(|id| id.to_string())
            .collect();

        // Edge sets, deduped. Removal of an edge touching a removed node is
        // implied by the node removal.
        let cur_edges: BTreeSet<&(String, String)> = current.edges.iter().collect();
        let des_edges: BTreeSet<&(String, String)> = desired.edges.iter().collect();
        let removed: BTreeSet<&str> = remove_nodes.iter().map(String::as_str).collect();

        let mut add_edges: Vec<(String, String)> = des_edges
            .iter()
            .filter(|e| !cur_edges.contains(*e))
            .map(|e| (*e).clone())
            .collect();
        let mut remove_edges: Vec<(String, String)> = cur_edges
            .iter()
            .filter(|e| !des_edges.contains(*e))
            .filter(|(from, to)| !removed.contains(from.as_str()) && !removed.contains(to.as_str()))
            .map(|e| (*e).clone())
            .collect();

        // Deterministic output: sorted everywhere.
        add_nodes.sort_by(|a, b| a.id.cmp(&b.id));
        replace_nodes.sort_by(|a, b| a.id.cmp(&b.id));
        remove_nodes.sort();
        add_edges.sort();
        remove_edges.sort();

        ChangeSet {
            add_nodes,
            remove_nodes,
            replace_nodes,
            add_edges,
            remove_edges,
        }
    }
}

/// Diff two id-keyed spec lists (the service half of desired state — services
/// have no edges): `(add, remove, replace)`, each sorted for determinism. A
/// same-id entry with a different type or config is a replace — the applier
/// drains and swaps it.
pub fn diff_ids(
    current: &[NodeSpec],
    desired: &[NodeSpec],
) -> (Vec<NodeSpec>, Vec<String>, Vec<NodeSpec>) {
    let cur: BTreeMap<&str, &NodeSpec> = current.iter().map(|n| (n.id.as_str(), n)).collect();
    let des: BTreeMap<&str, &NodeSpec> = desired.iter().map(|n| (n.id.as_str(), n)).collect();
    let mut add = Vec::new();
    let mut replace = Vec::new();
    for (id, want) in &des {
        match cur.get(id) {
            None => add.push((*want).clone()),
            Some(have) if have != want => replace.push((*want).clone()),
            Some(_) => {}
        }
    }
    let mut remove: Vec<String> = cur
        .keys()
        .filter(|id| !des.contains_key(**id))
        .map(|id| id.to_string())
        .collect();
    add.sort_by(|a, b| a.id.cmp(&b.id));
    replace.sort_by(|a, b| a.id.cmp(&b.id));
    remove.sort();
    (add, remove, replace)
}

/// A stable fingerprint of a config record's properties.
///
/// Hashes the canonical JSON rendering (BTreeMap keys are already sorted) with
/// the std hasher. **Change detection only** — not cryptographic, and not
/// stable across Rust releases; never persist it, only compare within a
/// process.
pub fn config_hash(props: &BTreeMap<String, serde_json::Value>) -> u64 {
    // serde_json::Value cannot hold NaN/Inf, so this cannot fail today — but a
    // silent empty-string fallback would make two broken configs hash EQUAL
    // and mask a replace. Fail loudly if the impossible happens.
    let canonical = serde_json::to_string(props).expect("serde_json::Value maps always serialize");
    let mut h = std::collections::hash_map::DefaultHasher::new();
    canonical.hash(&mut h);
    h.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn node(id: &str, type_name: &str, hash: u64) -> NodeSpec {
        NodeSpec {
            id: id.into(),
            type_name: type_name.into(),
            config_hash: hash,
        }
    }

    fn spec(nodes: &[NodeSpec], edges: &[(&str, &str)]) -> GraphSpec {
        GraphSpec {
            nodes: nodes.to_vec(),
            edges: edges
                .iter()
                .map(|(f, t)| (f.to_string(), t.to_string()))
                .collect(),
        }
    }

    #[test]
    fn an_empty_current_adds_everything() {
        let desired = spec(
            &[node("a", "sma", 1), node("b", "event_log", 2)],
            &[("a", "b")],
        );
        let cs = GraphSpec::diff(&GraphSpec::default(), &desired);
        assert_eq!(cs.add_nodes.len(), 2);
        assert_eq!(cs.add_edges, vec![("a".into(), "b".into())]);
        assert!(cs.remove_nodes.is_empty() && cs.remove_edges.is_empty());
    }

    #[test]
    fn identical_specs_are_an_empty_changeset() {
        let s = spec(&[node("a", "sma", 1)], &[]);
        assert!(GraphSpec::diff(&s, &s).is_empty());
    }

    #[test]
    fn a_config_change_is_a_replace() {
        let cur = spec(&[node("a", "sma", 1)], &[]);
        let des = spec(&[node("a", "sma", 99)], &[]);
        let cs = GraphSpec::diff(&cur, &des);
        assert_eq!(cs.replace_nodes, vec![node("a", "sma", 99)]);
        assert!(cs.add_nodes.is_empty() && cs.remove_nodes.is_empty());
    }

    #[test]
    fn a_type_change_is_a_replace_too() {
        let cur = spec(&[node("a", "sma", 1)], &[]);
        let des = spec(&[node("a", "rhai_node", 1)], &[]);
        let cs = GraphSpec::diff(&cur, &des);
        assert_eq!(cs.replace_nodes, vec![node("a", "rhai_node", 1)]);
    }

    #[test]
    fn edges_between_surviving_nodes_are_reported() {
        let a = node("a", "sma", 1);
        let b = node("b", "event_log", 1);
        let c = node("c", "event_log", 1);
        let cur = spec(&[a.clone(), b.clone(), c.clone()], &[("a", "b")]);
        let des = spec(&[a, b, c], &[("a", "c")]);
        let cs = GraphSpec::diff(&cur, &des);
        assert_eq!(cs.add_edges, vec![("a".into(), "c".into())]);
        assert_eq!(cs.remove_edges, vec![("a".into(), "b".into())]);
    }

    #[test]
    fn a_removed_nodes_edges_are_not_double_reported() {
        let a = node("a", "sma", 1);
        let b = node("b", "event_log", 1);
        let cur = spec(&[a.clone(), b], &[("a", "b")]);
        let des = spec(&[a], &[]);
        let cs = GraphSpec::diff(&cur, &des);
        assert_eq!(cs.remove_nodes, vec!["b".to_string()]);
        assert!(
            cs.remove_edges.is_empty(),
            "removing b removes a→b implicitly"
        );
    }

    #[test]
    fn duplicate_edges_collapse() {
        let a = node("a", "sma", 1);
        let b = node("b", "event_log", 1);
        let cur = spec(&[a.clone(), b.clone()], &[]);
        let mut des = spec(&[a, b], &[("a", "b")]);
        des.edges.push(("a".into(), "b".into())); // duplicate
        let cs = GraphSpec::diff(&cur, &des);
        assert_eq!(cs.add_edges.len(), 1, "one dependency, not two");
    }

    #[test]
    fn diffs_are_deterministic() {
        let cur = spec(
            &[node("b", "sma", 1), node("a", "sma", 1)],
            &[("b", "a"), ("a", "b")],
        );
        let des = spec(&[node("c", "sma", 2), node("d", "sma", 2)], &[("c", "d")]);
        assert_eq!(GraphSpec::diff(&cur, &des), GraphSpec::diff(&cur, &des));
    }

    #[test]
    fn config_hash_tracks_content_not_identity() {
        let a = BTreeMap::from([("window".to_string(), json!(2))]);
        let b = BTreeMap::from([("window".to_string(), json!(2))]);
        let c = BTreeMap::from([("window".to_string(), json!(3))]);
        assert_eq!(config_hash(&a), config_hash(&b), "same content, same hash");
        assert_ne!(
            config_hash(&a),
            config_hash(&c),
            "different content differs"
        );
    }
}
