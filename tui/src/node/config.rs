//! A node's stored configuration: the operator's choices against its manifest.
//!
//! A node declares `params`; the operator answers them; the answers live here.
//! They are the `[params]` table of the node's file — see [`super::registry`],
//! which owns the file itself. They are a SEPARATE table from the registration
//! because a node may declare a param called `command` or `enabled`, and flat
//! they would silently overwrite how the node is started.
//!
//! **The manifest is the schema for this file.** That is the whole point of the
//! redesign: nothing about a node's configuration is written in Rust, so this
//! module never knows what a `venue` is. It knows only that the node declared a
//! param called `venue` of type `enum` with two choices, and can therefore say
//! that `kracken` is not one of them — naming the key, so the generated form
//! can mark the control rather than showing a message beside the pane.
//!
//! Values are checked against the declared type here rather than at the node,
//! for the same reason the console validates a point: the node that gets it
//! wrong is exactly the one that did not read the rule.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::Value;

use super::schema::{ParamSpec, ParamType, Schema};

/// A node's name reduced to one safe path segment.
///
/// A node name reaches this from a manifest, which is untrusted input. Without
/// this, a node calling itself `../../authorized_keys` chooses where the
/// console writes. The console already learned this for layout profiles; the
/// rule is the same one.
pub fn sanitize(name: &str) -> String {
    segment(
        Path::new(name)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(name),
    )
}

/// One safe path segment from a string that is ALREADY a name.
///
/// The character rule alone — no `file_stem`. That distinction is the whole
/// point of this existing separately, and getting it wrong deleted the wrong
/// node: [`sanitize`] strips what looks like an extension, which is correct
/// when deriving a name from a SCRIPT PATH (`services/gen.py` → `gen`) and
/// destructive when mapping a NAME back to its file. A node listed as `gen.v2`
/// (from `gen.v2.toml`, whose stem really is `gen.v2`) mapped through
/// `sanitize` to `gen`, so `service remove gen.v2` deleted `gen.toml` — a
/// different node — and reported success.
///
/// Anything addressing an existing name uses this. Anything deriving a name
/// from a path uses [`sanitize`].
pub fn segment(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('_');
    if trimmed.is_empty() {
        "node".to_string()
    } else {
        trimmed.to_string()
    }
}

/// The operator's answers, as read off disk.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct NodeConfig {
    pub values: BTreeMap<String, Value>,
}

/// A problem with a config file, tied to the key that caused it.
#[derive(Debug, Clone, PartialEq)]
pub struct ConfigProblem {
    /// Dotted, matching the wire's error `path` — `params.venue`. The generated
    /// form marks the control with this.
    pub path: String,
    pub message: String,
    /// Fatal, or something the console can carry on through.
    pub fatal: bool,
}

impl NodeConfig {
    /// Read a node's config file. A missing file is not an error — a node that
    /// has never been configured runs on its declared defaults.
    pub fn load(path: &Path) -> Result<NodeConfig, String> {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(NodeConfig::default()),
            Err(e) => return Err(format!("{}: {e}", path.display())),
        };
        NodeConfig::parse(&text).map_err(|e| format!("{}: {e}", path.display()))
    }

    /// Build from the `[params]` table of a node's file.
    pub fn from_table(table: toml::Table) -> NodeConfig {
        let mut values = BTreeMap::new();
        for (k, v) in table {
            values.insert(k, toml_to_json(v));
        }
        NodeConfig { values }
    }

    /// Parse a bare TOML table of answers.
    ///
    /// For `--node-config <file>`, where the file is only the params — there is
    /// no registration in it to keep apart.
    pub fn parse(text: &str) -> Result<NodeConfig, String> {
        let t: toml::Value = toml::from_str(text).map_err(|e| e.to_string())?;
        match t {
            toml::Value::Table(t) => Ok(NodeConfig::from_table(t)),
            _ => Err("a config file is a table of key = value".into()),
        }
    }

    /// The values to send, with declared defaults filled in for anything the
    /// operator did not answer.
    ///
    /// Defaults are applied HERE rather than left to the node, so that what the
    /// console believes the node is running with and what it is actually
    /// running with are the same thing. A default applied only inside the node
    /// is a value the config UI cannot show.
    pub fn effective(&self, schema: &Schema) -> BTreeMap<String, Value> {
        let mut out = self.values.clone();
        for p in &schema.params {
            if !out.contains_key(&p.id) {
                if let Some(d) = &p.default {
                    out.insert(p.id.clone(), d.clone());
                }
            }
        }
        out
    }

    /// Check every stored value against the manifest that declares it.
    pub fn problems(&self, schema: &Schema) -> Vec<ConfigProblem> {
        let mut out = Vec::new();
        for (k, v) in &self.values {
            match schema.params.iter().find(|p| &p.id == k) {
                Some(p) => {
                    if let Err(m) = check(p, v) {
                        out.push(ConfigProblem {
                            path: format!("params.{k}"),
                            message: m,
                            fatal: true,
                        });
                    }
                }
                // NOT fatal, and NOT deleted. The rule this codebase already
                // learned as `Grid::unparsed`: never delete operator config
                // behind their back. A key the node no longer declares may be
                // one it will declare again after an upgrade, and silently
                // dropping it means retyping work nobody knew was lost.
                None => out.push(ConfigProblem {
                    path: format!("params.{k}"),
                    message: format!(
                        "`{k}` is not a parameter this node declares — kept, not \
                         deleted, in case a later version declares it again"
                    ),
                    fatal: false,
                }),
            }
        }
        // A param with neither an answer nor a default is one the node cannot
        // start on, and finding that out from the node's own error message is
        // strictly worse than finding it out here.
        for p in &schema.params {
            let answered = self.values.contains_key(&p.id);
            if !answered && p.default.is_none() && p.ty != ParamType::Secret {
                out.push(ConfigProblem {
                    path: format!("params.{}", p.id),
                    message: format!("`{}` has no value and no declared default", p.id),
                    fatal: false,
                });
            }
        }
        out
    }
}

/// Is this value acceptable for that declared param?
fn check(p: &ParamSpec, v: &Value) -> Result<(), String> {
    let wrong = |want: &str| Err(format!("`{}` wants {want}", p.id));
    match p.ty {
        ParamType::Text | ParamType::Query | ParamType::Ref | ParamType::Secret => v
            .as_str()
            .map(|_| ())
            .ok_or_else(|| format!("`{}` wants a string", p.id)),
        ParamType::Integer => v
            .as_i64()
            .map(|_| ())
            .ok_or_else(|| format!("`{}` wants an integer", p.id)),
        ParamType::Float => v
            .as_f64()
            .map(|_| ())
            .ok_or_else(|| format!("`{}` wants a number", p.id)),
        // Same rule as a decimal FIELD: a string, because a TOML float has
        // already been through an f64 by the time it is read.
        ParamType::Decimal => match v.as_str() {
            Some(s) => super::point::Decimal::parse(s)
                .map(|_| ())
                .map_err(|e| e.to_string()),
            None => Err(format!(
                "`{}` wants a decimal as a STRING — a bare number has already been \
                 through a float and cannot be made exact again",
                p.id
            )),
        },
        ParamType::Bool => v
            .as_bool()
            .map(|_| ())
            .ok_or_else(|| format!("`{}` wants true or false", p.id)),
        // A duration is a count of nanoseconds or a string like `30s`. Both are
        // accepted because an operator writes `30s` and a program writes nanos,
        // and refusing either would make one of them wrong for no reason.
        ParamType::Duration => match v {
            Value::Number(_) => Ok(()),
            Value::String(s) => parse_duration(s).map(|_| ()),
            _ => wrong("a duration (`30s`, `5m`) or a count of nanoseconds"),
        },
        ParamType::Enum => match v.as_str() {
            Some(s) if p.of.iter().any(|o| o == s) => Ok(()),
            Some(s) => Err(format!("`{s}` is not one of {:?}", p.of)),
            None => wrong("one of its declared choices"),
        },
        ParamType::MultiEnum => match v.as_array() {
            Some(items) => {
                for it in items {
                    match it.as_str() {
                        Some(s) if p.of.iter().any(|o| o == s) => {}
                        Some(s) => return Err(format!("`{s}` is not one of {:?}", p.of)),
                        None => return wrong("a list of its declared choices"),
                    }
                }
                Ok(())
            }
            None => wrong("a list"),
        },
        ParamType::List => v
            .as_array()
            .map(|_| ())
            .ok_or_else(|| format!("`{}` wants a list", p.id)),
    }
}

/// `30s`, `5m`, `2h`, `100ms` → nanoseconds.
fn parse_duration(s: &str) -> Result<i64, String> {
    let t = s.trim();
    let (num, mult) = if let Some(n) = t.strip_suffix("ms") {
        (n, 1_000_000i64)
    } else if let Some(n) = t.strip_suffix('s') {
        (n, 1_000_000_000)
    } else if let Some(n) = t.strip_suffix('m') {
        (n, 60 * 1_000_000_000)
    } else if let Some(n) = t.strip_suffix('h') {
        (n, 3_600 * 1_000_000_000)
    } else {
        return Err(format!("`{s}` has no unit — try `30s`, `5m`, `100ms`"));
    };
    num.trim()
        .parse::<i64>()
        .map_err(|_| format!("`{s}` is not a number of units"))?
        .checked_mul(mult)
        .ok_or_else(|| format!("`{s}` is longer than nanoseconds can count"))
}

fn toml_to_json(v: toml::Value) -> Value {
    match v {
        toml::Value::String(s) => Value::String(s),
        toml::Value::Integer(i) => Value::Number(i.into()),
        toml::Value::Float(f) => serde_json::Number::from_f64(f)
            .map(Value::Number)
            .unwrap_or(Value::Null),
        toml::Value::Boolean(b) => Value::Bool(b),
        // A TOML datetime is text on the wire; the node decides what it means.
        toml::Value::Datetime(d) => Value::String(d.to_string()),
        toml::Value::Array(a) => Value::Array(a.into_iter().map(toml_to_json).collect()),
        toml::Value::Table(t) => {
            Value::Object(t.into_iter().map(|(k, v)| (k, toml_to_json(v))).collect())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node::schema::{Retain, Schema};
    use serde_json::json;

    fn param(id: &str, ty: ParamType) -> ParamSpec {
        ParamSpec {
            id: id.into(),
            ty,
            of: Vec::new(),
            default: None,
            lang: None,
            label: None,
        }
    }

    fn schema(params: Vec<ParamSpec>) -> Schema {
        Schema {
            version: 1,
            measurement: "quote".into(),
            tags: vec![],
            fields: vec![],
            params,
            actions: vec![],
            retain: Retain::default(),
        }
    }

    #[test]
    fn config_is_toml_and_becomes_json_for_the_wire() {
        let c = NodeConfig::parse(
            r#"
            venue = "XNAS"
            depth = 10
            live = true
            symbols = ["BTC", "ETH"]
            "#,
        )
        .expect("parses");
        assert_eq!(c.values["venue"], json!("XNAS"));
        assert_eq!(c.values["depth"], json!(10));
        assert_eq!(c.values["live"], json!(true));
        assert_eq!(c.values["symbols"], json!(["BTC", "ETH"]));
    }

    /// A default declared in the manifest is applied by the CONSOLE, so what it
    /// believes the node is running with is what the node is running with.
    #[test]
    fn declared_defaults_fill_in_what_the_operator_did_not_answer() {
        let mut venue = param("venue", ParamType::Enum);
        venue.of = vec!["XCME".into(), "XNAS".into()];
        venue.default = Some(json!("XCME"));
        let s = schema(vec![venue, param("depth", ParamType::Integer)]);

        let empty = NodeConfig::default().effective(&s);
        assert_eq!(empty["venue"], json!("XCME"));
        assert!(
            !empty.contains_key("depth"),
            "no default, so nothing invented"
        );

        let answered = NodeConfig::parse("venue = \"XNAS\"").unwrap().effective(&s);
        assert_eq!(answered["venue"], json!("XNAS"), "the operator wins");
    }

    #[test]
    fn a_value_that_contradicts_its_declared_param_is_refused_by_key() {
        let mut venue = param("venue", ParamType::Enum);
        venue.of = vec!["XCME".into(), "XNAS".into()];
        let s = schema(vec![venue, param("depth", ParamType::Integer)]);

        let c = NodeConfig::parse("venue = \"kracken\"\ndepth = \"ten\"").unwrap();
        let p = c.problems(&s);
        let venue_problem = p.iter().find(|x| x.path == "params.venue").expect("venue");
        assert!(venue_problem.fatal);
        assert!(venue_problem.message.contains("kracken"));
        assert!(p.iter().any(|x| x.path == "params.depth" && x.fatal));
    }

    /// Never delete operator config behind their back — the rule this codebase
    /// already learned as `Grid::unparsed`.
    #[test]
    fn a_key_the_node_no_longer_declares_is_kept_and_reported_not_dropped() {
        let s = schema(vec![param("venue", ParamType::Text)]);
        let c = NodeConfig::parse("venue = \"x\"\nold_thing = 3").unwrap();
        let p = c.problems(&s);
        let orphan = p
            .iter()
            .find(|x| x.path == "params.old_thing")
            .expect("reported");
        assert!(!orphan.fatal, "an unknown key does not stop the node");
        assert!(
            orphan.message.contains("kept, not deleted"),
            "{}",
            orphan.message
        );
        // And it is still there.
        assert_eq!(c.values["old_thing"], json!(3));
    }

    #[test]
    fn a_param_with_no_answer_and_no_default_is_pointed_out() {
        let s = schema(vec![param("token", ParamType::Text)]);
        let p = NodeConfig::default().problems(&s);
        assert!(p
            .iter()
            .any(|x| x.message.contains("no value and no declared default")));
        // A secret is exempt: it is deliberately not stored in this file.
        let secret = schema(vec![param("token", ParamType::Secret)]);
        assert!(NodeConfig::default().problems(&secret).is_empty());
    }

    /// Same rule as a decimal field, for the same reason.
    #[test]
    fn a_decimal_param_wants_a_string() {
        let s = schema(vec![param("tick", ParamType::Decimal)]);
        assert!(NodeConfig::parse("tick = \"0.01\"")
            .unwrap()
            .problems(&s)
            .is_empty());
        let bad = NodeConfig::parse("tick = 0.01").unwrap().problems(&s);
        assert!(bad[0].message.contains("STRING"), "{}", bad[0].message);
    }

    #[test]
    fn a_duration_takes_a_unit_or_a_count_of_nanos() {
        let s = schema(vec![param("every", ParamType::Duration)]);
        for good in [
            "every = \"30s\"",
            "every = \"100ms\"",
            "every = \"5m\"",
            "every = 1000",
        ] {
            assert!(
                NodeConfig::parse(good).unwrap().problems(&s).is_empty(),
                "{good} should be accepted"
            );
        }
        let bad = NodeConfig::parse("every = \"soon\"").unwrap().problems(&s);
        assert!(!bad.is_empty());
        assert_eq!(parse_duration("30s").unwrap(), 30_000_000_000);
        assert_eq!(parse_duration("100ms").unwrap(), 100_000_000);
        assert!(
            parse_duration("9999999999h").is_err(),
            "overflow is refused, not wrapped"
        );
    }

    #[test]
    fn a_multi_enum_checks_every_item() {
        let mut p = param("venues", ParamType::MultiEnum);
        p.of = vec!["A".into(), "B".into()];
        let s = schema(vec![p]);
        assert!(NodeConfig::parse("venues = [\"A\", \"B\"]")
            .unwrap()
            .problems(&s)
            .is_empty());
        let bad = NodeConfig::parse("venues = [\"A\", \"Z\"]")
            .unwrap()
            .problems(&s);
        assert!(bad[0].message.contains('Z'), "{}", bad[0].message);
    }

    /// A node name comes from a manifest, which is untrusted input.
    #[test]
    fn a_node_name_cannot_choose_where_the_console_writes() {
        assert_eq!(sanitize("gen.py"), "gen");
        assert_eq!(
            sanitize("./bin/gen.py"),
            "gen",
            "one node, one config, however launched"
        );
        assert_eq!(sanitize("/usr/local/bin/gen.py"), "gen");
        for hostile in ["../../authorized_keys", "..", "/etc/passwd", "a/b/c"] {
            let s = sanitize(hostile);
            assert!(!s.contains('/') && !s.contains(".."), "{hostile} -> {s}");
        }
        assert_eq!(sanitize(""), "node", "never an empty path segment");
        assert_eq!(sanitize("___"), "node");
    }
}
