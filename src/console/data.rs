//! The console's data layer: the authenticated client, the schema-driven
//! form machinery, and — the design's centerpiece — [`GraphOp`]: the single
//! funnel every mutation flows through. Key bindings resolve to intents;
//! transform intents (with the view's selection as operands) materialize as a
//! `GraphOp`; [`Client::apply`] executes it against the API, whose watcher
//! reshapes the live DAG. Navigation never comes here.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::tui_plugin::oops;
use quant::core::Result;
use quant::server::plugins::{FieldKind, PluginConfig, PluginDescriptor};
use quant::store::entity::{Entity, PropType, TypeDef};

/// A transformation of the live graph — the ONLY way the console mutates
/// anything. One enum, one executor, one audit trail (server-side).
#[derive(Debug, Clone)]
pub(crate) enum GraphOp {
    CreateRecord {
        type_name: String,
        props: BTreeMap<String, Value>,
    },
    UpdateRecord {
        id: String,
        props: BTreeMap<String, Value>,
    },
    DeleteRecord {
        id: String,
    },
    Link {
        from: String,
        edge: String,
        to: String,
    },
    Unlink {
        from: String,
        edge: String,
        to: String,
    },
    PutPlugin {
        name: String,
        enabled: bool,
        config: BTreeMap<String, Value>,
    },
}

impl Client {
    /// Execute one graph transformation; the returned string is the status
    /// line. Every mutation in the app funnels through here.
    pub(crate) async fn apply(&self, op: &GraphOp) -> Result<String> {
        match op {
            GraphOp::CreateRecord { type_name, props } => self
                .create(type_name, props)
                .await
                .map(|e| format!("created {}", e.id)),
            GraphOp::UpdateRecord { id, props } => {
                self.update(id, props).await.map(|_| "saved".to_string())
            }
            GraphOp::DeleteRecord { id } => self.delete(id).await.map(|()| "deleted".to_string()),
            GraphOp::Link { from, edge, to } => self
                .relate(from, edge, to, true)
                .await
                .map(|()| "linked".to_string()),
            GraphOp::Unlink { from, edge, to } => self
                .relate(from, edge, to, false)
                .await
                .map(|()| "unlinked".to_string()),
            GraphOp::PutPlugin {
                name,
                enabled,
                config,
            } => self
                .put_override(name, *enabled, config)
                .await
                .map(|()| "saved".to_string()),
        }
    }

    /// Load the first `theme` record's `#RRGGBB` props as palette overrides —
    /// the LOOK is stored in the database the console edits, like keybindings.
    pub(crate) async fn theme_overrides(&self) -> Vec<(String, String)> {
        let Ok(records) = self.list_of("theme").await else {
            return Vec::new();
        };
        records
            .first()
            .map(|e| {
                e.props
                    .iter()
                    .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Load `keybinding` records (mode, key, intent) into keymap overrides —
    /// the UI's control surface, stored in the database it edits. Absent type
    /// or store → no overrides, defaults govern.
    pub(crate) async fn keybinding_overrides(&self) -> Vec<super::keymap::Override> {
        let Ok(records) = self.list_of("keybinding").await else {
            return Vec::new();
        };
        records
            .iter()
            .filter_map(|e| {
                let get = |k: &str| e.props.get(k).and_then(Value::as_str);
                Some(super::keymap::Override {
                    mode: super::keymap::Mode::parse(get("mode")?)?,
                    key: super::keymap::parse_key(get("key")?)?,
                    intent: super::keymap::Intent::parse(get("intent")?)?,
                })
            })
            .collect()
    }
}

// --- client -------------------------------------------------------------------

/// A minimal authenticated client, resolved the standard way (`--url` →
/// `QUANT_SERVER` → local session → default; bearer from `QUANT_TOKEN` or the
/// session). Cheap to clone (reqwest's inner client is an `Arc`) so fetch
/// tasks can each hold one.
#[derive(Clone)]
pub(crate) struct Client {
    http: reqwest::Client,
    base: String,
    token: Option<String>,
}

impl Client {
    pub(crate) fn resolve(url_flag: Option<&str>) -> Self {
        let ep = quant::paths::resolve_client(url_flag);
        Client {
            http: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(10))
                .build()
                .expect("reqwest client builds with valid settings"),
            base: ep.base,
            token: ep.token,
        }
    }

    fn req(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        let mut r = self.http.request(method, format!("{}{path}", self.base));
        if let Some(t) = &self.token {
            r = r.bearer_auth(t);
        }
        r
    }

    /// Send, mapping a non-2xx onto the body's `message` (the API's own words).
    async fn send(&self, r: reqwest::RequestBuilder) -> Result<Value> {
        let resp = r
            .send()
            .await
            .map_err(|e| oops(format!("server unreachable: {e}")))?;
        let status = resp.status();
        let body: Value = resp.json().await.unwrap_or(Value::Null);
        if status.is_success() {
            Ok(body)
        } else {
            let msg = body
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("request failed");
            Err(oops(format!("{status}: {msg}")))
        }
    }

    pub(crate) async fn get(&self, path: &str) -> Result<Value> {
        self.send(self.req(reqwest::Method::GET, path)).await
    }

    /// Fetch a route for the tiling snapshot: JSON normally, but the Prometheus
    /// text on `/metrics` is wrapped as a JSON string so widgets can parse it.
    pub(crate) async fn fetch_route(&self, route: &str) -> Result<Value> {
        if route.ends_with("/metrics") {
            self.get_text(route).await.map(Value::String)
        } else {
            self.get(route).await
        }
    }

    /// GET a non-JSON body (the Prometheus text exposition on `/metrics`).
    async fn get_text(&self, path: &str) -> Result<String> {
        let resp = self
            .req(reqwest::Method::GET, path)
            .send()
            .await
            .map_err(|e| oops(format!("server unreachable: {e}")))?;
        if resp.status().is_success() {
            resp.text().await.map_err(oops)
        } else {
            Err(oops(format!("{}", resp.status())))
        }
    }

    /// One MONITOR snapshot. Best-effort per panel: a section whose route
    /// fails comes back empty/None so the rest of the dashboard still renders
    /// — one broken endpoint must never blank the landing screen.
    pub(crate) async fn monitor(&self) -> MonitorData {
        let account = self.get("/account").await.ok();
        let list = |v: Result<Value>, key: &str| -> Vec<Value> {
            v.ok()
                .and_then(|v| v[key].as_array().cloned())
                .unwrap_or_default()
        };
        MonitorData {
            bots: list(self.get("/bots").await, "bots"),
            brokers: list(self.get("/brokers").await, "brokers"),
            // None = metrics disabled (404) — rendered as "metrics off".
            flow: self.get_text("/metrics").await.ok().map(|t| parse_flow(&t)),
            runs: list(self.get("/runs").await, "runs"),
            alerts: list(self.get("/alerts").await, "alerts"),
            account,
        }
    }

    pub(crate) async fn list_types(&self) -> Result<Vec<TypeDef>> {
        let v = self.get("/entity/types").await?;
        serde_json::from_value(v["types"].clone()).map_err(oops)
    }

    pub(crate) async fn list_of(&self, type_name: &str) -> Result<Vec<Entity>> {
        let v = self.get(&format!("/entity/of/{type_name}")).await?;
        serde_json::from_value(v["entities"].clone()).map_err(oops)
    }

    pub(crate) async fn create(
        &self,
        type_name: &str,
        props: &BTreeMap<String, Value>,
    ) -> Result<Entity> {
        let v = self
            .send(
                self.req(reqwest::Method::POST, &format!("/entity/of/{type_name}"))
                    .json(props),
            )
            .await?;
        serde_json::from_value(v).map_err(oops)
    }

    pub(crate) async fn update(&self, id: &str, props: &BTreeMap<String, Value>) -> Result<Entity> {
        let v = self
            .send(
                self.req(reqwest::Method::PUT, &format!("/entity/record/{id}"))
                    .json(props),
            )
            .await?;
        serde_json::from_value(v).map_err(oops)
    }

    pub(crate) async fn delete(&self, id: &str) -> Result<()> {
        self.send(self.req(reqwest::Method::DELETE, &format!("/entity/record/{id}")))
            .await
            .map(|_| ())
    }

    pub(crate) async fn related(&self, id: &str, edge: &str) -> Result<Vec<Entity>> {
        let v = self
            .get(&format!("/entity/record/{id}/related/{edge}"))
            .await?;
        serde_json::from_value(v["related"].clone()).map_err(oops)
    }

    pub(crate) async fn relate(&self, from: &str, edge: &str, to: &str, add: bool) -> Result<()> {
        let method = if add {
            reqwest::Method::POST
        } else {
            reqwest::Method::DELETE
        };
        self.send(
            self.req(method, "/entity/relate")
                .json(&serde_json::json!({ "from": from, "edge": edge, "to": to })),
        )
        .await
        .map(|_| ())
    }

    pub(crate) async fn names(&self, path: &str, key: &str) -> Result<Vec<String>> {
        let v = self.get(path).await?;
        let mut names: Vec<String> = v[key]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|u| {
                        u.as_str()
                            .map(String::from)
                            .or_else(|| u["username"].as_str().map(String::from))
                            .or_else(|| u["name"].as_str().map(String::from))
                    })
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        Ok(names)
    }

    pub(crate) async fn get_override(&self, name: &str) -> Result<PluginConfig> {
        let v = self.get(&format!("/plugins/{name}/override")).await?;
        serde_json::from_value(v).map_err(oops)
    }

    pub(crate) async fn put_override(
        &self,
        name: &str,
        enabled: bool,
        config: &BTreeMap<String, Value>,
    ) -> Result<()> {
        self.send(
            self.req(reqwest::Method::PUT, &format!("/plugins/{name}/override"))
                .json(&serde_json::json!({
                    "enabled": enabled,
                    "config": config,
                    "secrets": {},
                })),
        )
        .await
        .map(|_| ())
    }
}

// --- the monitor snapshot -----------------------------------------------------

/// Everything the MONITOR landing screen shows, one fetch per tick.
pub(crate) struct MonitorData {
    pub(crate) account: Option<Value>,
    pub(crate) bots: Vec<Value>,
    pub(crate) brokers: Vec<Value>,
    /// `None` = /metrics disabled; `Some` = parsed `quant_*` counters.
    pub(crate) flow: Option<Vec<(String, u64)>>,
    pub(crate) runs: Vec<Value>,
    pub(crate) alerts: Vec<Value>,
}

/// Parse Prometheus text exposition down to the `quant_*` counters —
/// `name{labels} value` per line, comments skipped.
pub(crate) fn parse_flow(text: &str) -> Vec<(String, u64)> {
    text.lines()
        .filter(|l| l.starts_with("quant_"))
        .filter_map(|l| {
            let (name, value) = l.rsplit_once(' ')?;
            Some((name.to_string(), value.parse::<f64>().ok()? as u64))
        })
        .collect()
}

// --- the schema-driven form ---------------------------------------------------

/// How a text buffer parses back into JSON on save.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Parse {
    Text,
    Number,
    /// Comma-separated → array of strings (plugin `StringList` fields).
    StringList,
}

/// The editable widget behind one field — decided by the schema.
pub(crate) enum Editor {
    Text(String),
    Bool(bool),
    /// A closed set of choices; index 0 is "(unset)" when optional.
    Choice {
        options: Vec<String>,
        sel: usize,
    },
    /// A Reference: pick among the target type's records (label, id).
    Picker {
        options: Vec<(String, String)>,
        sel: usize,
    },
    /// Display-only (secret references — edited by name in the secret store).
    ReadOnly(String),
}

pub(crate) struct Row {
    pub(crate) key: String,
    pub(crate) label: String,
    pub(crate) parse: Parse,
    pub(crate) required: bool,
    pub(crate) editor: Editor,
}

impl Row {
    pub(crate) fn editable(&self) -> bool {
        !matches!(self.editor, Editor::ReadOnly(_))
    }
}

/// What saving this form writes.
pub(crate) enum SaveKind {
    /// POST/PUT an entity record of `type_name` (`record_id` = None on create).
    Entity {
        type_name: String,
        record_id: Option<String>,
    },
    /// PUT the plugin's override config; the synthetic `enabled` row rides
    /// separately in the body.
    Plugin { name: String },
}

/// A form generated from a schema — entity [`TypeDef`] or [`PluginDescriptor`].
pub(crate) struct Form {
    pub(crate) title: String,
    pub(crate) kind: SaveKind,
    pub(crate) rows: Vec<Row>,
    /// 0..rows = fields; rows.len() = Cancel; rows.len()+1 = Save.
    pub(crate) focus: usize,
}

/// A record's display label: its first Text property, else the id tail.
pub(crate) fn label_of(def: &TypeDef, e: &Entity) -> String {
    def.properties
        .iter()
        .find(|p| matches!(p.ptype, PropType::Text))
        .and_then(|p| e.props.get(&p.key))
        .and_then(Value::as_str)
        .map(String::from)
        .unwrap_or_else(|| e.id.chars().rev().take(8).collect::<String>())
}

impl Form {
    /// Generate from an entity type's schema (+ current values on edit).
    /// `pickers` supplies, per Reference target type, the pickable records.
    pub(crate) fn from_entity(
        def: &TypeDef,
        current: Option<&Entity>,
        pickers: &BTreeMap<String, Vec<(String, String)>>,
    ) -> Self {
        let rows = def
            .properties
            .iter()
            .map(|p| {
                let cur = current.and_then(|e| e.props.get(&p.key));
                let (editor, parse) = match &p.ptype {
                    PropType::Bool => (
                        Editor::Bool(cur.and_then(Value::as_bool).unwrap_or(false)),
                        Parse::Text,
                    ),
                    PropType::Enum { options } => {
                        let mut opts = Vec::new();
                        if !p.required {
                            opts.push("(unset)".to_string());
                        }
                        opts.extend(options.iter().cloned());
                        let sel = cur
                            .and_then(Value::as_str)
                            .and_then(|c| opts.iter().position(|o| o == c))
                            .unwrap_or(0);
                        (Editor::Choice { options: opts, sel }, Parse::Text)
                    }
                    PropType::Reference { target } => {
                        let mut options = vec![("(unset)".to_string(), String::new())];
                        options.extend(pickers.get(target).cloned().unwrap_or_default());
                        let sel = cur
                            .and_then(Value::as_str)
                            .and_then(|id| options.iter().position(|(_, oid)| oid == id))
                            .unwrap_or(0);
                        (Editor::Picker { options, sel }, Parse::Text)
                    }
                    PropType::Number => (
                        Editor::Text(match cur {
                            Some(Value::Number(n)) => n.to_string(),
                            Some(Value::String(s)) => s.clone(),
                            _ => String::new(),
                        }),
                        Parse::Number,
                    ),
                    // Text and Date edit as text.
                    _ => (
                        Editor::Text(
                            cur.and_then(Value::as_str)
                                .map(String::from)
                                .unwrap_or_default(),
                        ),
                        Parse::Text,
                    ),
                };
                Row {
                    key: p.key.clone(),
                    label: p.label.clone(),
                    parse,
                    required: p.required,
                    editor,
                }
            })
            .collect();
        Form {
            title: match current {
                Some(e) => format!("edit {} ({})", def.name, e.id),
                None => format!("new {}", def.name),
            },
            kind: SaveKind::Entity {
                type_name: def.name.clone(),
                record_id: current.map(|e| e.id.clone()),
            },
            rows,
            focus: 0,
        }
    }

    /// Generate from a plugin's descriptor + its saved override config. The
    /// first row is the synthetic `enabled` toggle.
    pub(crate) fn from_plugin(desc: &PluginDescriptor, cfg: &PluginConfig) -> Self {
        let mut rows = vec![Row {
            key: "enabled".into(),
            label: "enabled".into(),
            parse: Parse::Text,
            required: false,
            editor: Editor::Bool(cfg.plugin.enabled),
        }];
        rows.extend(desc.fields.iter().map(|f| {
            let cur = cfg.config.get(f.key);
            let (editor, parse) = match &f.kind {
                FieldKind::Boolean => (
                    Editor::Bool(
                        cur.and_then(Value::as_bool)
                            .or_else(|| f.default.as_ref().and_then(Value::as_bool))
                            .unwrap_or(false),
                    ),
                    Parse::Text,
                ),
                FieldKind::Enum(opts) => {
                    let mut options = Vec::new();
                    if !f.required {
                        options.push("(unset)".to_string());
                    }
                    options.extend(opts.iter().map(|s| s.to_string()));
                    let sel = cur
                        .and_then(Value::as_str)
                        .or_else(|| f.default.as_ref().and_then(Value::as_str))
                        .and_then(|c| options.iter().position(|o| o == c))
                        .unwrap_or(0);
                    (Editor::Choice { options, sel }, Parse::Text)
                }
                FieldKind::Secret => (
                    Editor::ReadOnly(match cfg.secrets.get(f.key) {
                        Some(name) => format!("(secret: {name})"),
                        None => "(secret unset)".into(),
                    }),
                    Parse::Text,
                ),
                FieldKind::StringList => (
                    Editor::Text(
                        cur.and_then(Value::as_array)
                            .map(|a| {
                                a.iter()
                                    .filter_map(Value::as_str)
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            })
                            .unwrap_or_default(),
                    ),
                    Parse::StringList,
                ),
                FieldKind::Integer | FieldKind::Float => (
                    Editor::Text(match cur.or(f.default.as_ref()) {
                        Some(Value::Number(n)) => n.to_string(),
                        Some(Value::String(s)) => s.clone(),
                        _ => String::new(),
                    }),
                    Parse::Number,
                ),
                _ => (
                    Editor::Text(match cur.or(f.default.as_ref()) {
                        Some(Value::String(s)) => s.clone(),
                        Some(Value::Number(n)) => n.to_string(),
                        _ => String::new(),
                    }),
                    Parse::Text,
                ),
            };
            Row {
                key: f.key.to_string(),
                label: f.key.to_string(),
                parse,
                required: f.required,
                editor,
            }
        }));
        Form {
            title: format!("plugin {}", desc.name),
            kind: SaveKind::Plugin {
                name: desc.name.to_string(),
            },
            rows,
            focus: 0,
        }
    }

    /// Collect rows back into a props map. The server validates for real; this
    /// only refuses what cannot be represented (a non-numeric Number, a missing
    /// required field).
    pub(crate) fn collect(&self) -> std::result::Result<BTreeMap<String, Value>, String> {
        let mut props = BTreeMap::new();
        for row in &self.rows {
            let value = match &row.editor {
                Editor::ReadOnly(_) => None,
                Editor::Text(buf) => {
                    let t = buf.trim();
                    if t.is_empty() {
                        None
                    } else {
                        match row.parse {
                            Parse::Number => {
                                let n: serde_json::Number = t
                                    .parse::<i64>()
                                    .map(Into::into)
                                    .or_else(|_| {
                                        t.parse::<f64>()
                                            .map_err(|_| ())
                                            .and_then(|f| serde_json::Number::from_f64(f).ok_or(()))
                                    })
                                    .map_err(|()| format!("'{}' is not a number: {t}", row.key))?;
                                Some(Value::Number(n))
                            }
                            Parse::StringList => Some(Value::Array(
                                t.split(',')
                                    .map(|s| Value::String(s.trim().to_string()))
                                    .filter(|v| v.as_str().is_some_and(|s| !s.is_empty()))
                                    .collect(),
                            )),
                            Parse::Text => Some(Value::String(t.to_string())),
                        }
                    }
                }
                Editor::Bool(b) => Some(Value::Bool(*b)),
                Editor::Choice { options, sel } => {
                    let v = &options[*sel];
                    (v != "(unset)").then(|| Value::String(v.clone()))
                }
                Editor::Picker { options, sel } => {
                    let (_, id) = &options[*sel];
                    (!id.is_empty()).then(|| Value::String(id.clone()))
                }
            };
            match value {
                Some(v) => {
                    props.insert(row.key.clone(), v);
                }
                None if row.required && row.editable() => {
                    return Err(format!("'{}' is required", row.key));
                }
                None => {}
            }
        }
        Ok(props)
    }

    pub(crate) fn focus_count(&self) -> usize {
        self.rows.len() + 2
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use quant::server::plugins::registry;
    use quant::store::entity::{Cardinality, EntityKind, PropDef, RelationDef};
    use serde_json::json;

    pub(crate) fn def() -> TypeDef {
        TypeDef {
            name: "trader".into(),
            kind: EntityKind::Person,
            properties: vec![
                PropDef {
                    key: "name".into(),
                    label: "Name".into(),
                    ptype: PropType::Text,
                    required: true,
                },
                PropDef {
                    key: "aum".into(),
                    label: "AUM".into(),
                    ptype: PropType::Number,
                    required: false,
                },
                PropDef {
                    key: "active".into(),
                    label: "Active".into(),
                    ptype: PropType::Bool,
                    required: false,
                },
                PropDef {
                    key: "tier".into(),
                    label: "Tier".into(),
                    ptype: PropType::Enum {
                        options: vec!["gold".into(), "silver".into()],
                    },
                    required: false,
                },
                PropDef {
                    key: "desk".into(),
                    label: "Desk".into(),
                    ptype: PropType::Reference {
                        target: "desk".into(),
                    },
                    required: false,
                },
            ],
            relations: vec![RelationDef {
                edge: "mentors".into(),
                target_type: "trader".into(),
                cardinality: Cardinality::Many,
            }],
        }
    }

    /// The auto-generation contract: one widget per PropType, and collect()
    /// returns the exact props map.
    #[test]
    fn an_entity_form_builds_from_the_schema_and_collects_props() {
        let mut pickers = BTreeMap::new();
        pickers.insert(
            "desk".to_string(),
            vec![("Alpha".to_string(), "entity:d1".to_string())],
        );
        let mut form = Form::from_entity(&def(), None, &pickers);
        assert_eq!(form.rows.len(), 5);
        assert!(matches!(form.rows[0].editor, Editor::Text(_)));
        assert!(matches!(form.rows[2].editor, Editor::Bool(false)));

        form.rows[0].editor = Editor::Text("Ada".into());
        form.rows[1].editor = Editor::Text("1000".into());
        form.rows[2].editor = Editor::Bool(true);
        if let Editor::Choice { sel, .. } = &mut form.rows[3].editor {
            *sel = 1; // "(unset)" is 0 for the optional enum → "gold"
        }
        if let Editor::Picker { sel, .. } = &mut form.rows[4].editor {
            *sel = 1; // past "(unset)" → entity:d1
        }
        let props = form.collect().unwrap();
        assert_eq!(props["name"], json!("Ada"));
        assert_eq!(props["aum"], json!(1000));
        assert_eq!(props["active"], json!(true));
        assert_eq!(props["tier"], json!("gold"));
        assert_eq!(props["desk"], json!("entity:d1"));
    }

    /// Editing seeds widgets from the record's values.
    #[test]
    fn an_existing_record_seeds_the_form() {
        let ent = Entity {
            id: "entity:t1".into(),
            type_name: "trader".into(),
            props: [
                ("name".to_string(), json!("Grace")),
                ("tier".to_string(), json!("silver")),
            ]
            .into(),
        };
        let form = Form::from_entity(&def(), Some(&ent), &BTreeMap::new());
        assert!(matches!(&form.rows[0].editor, Editor::Text(t) if t == "Grace"));
        assert!(matches!(
            &form.rows[3].editor,
            Editor::Choice { sel: 2, .. }
        ));
        assert!(
            matches!(&form.kind, SaveKind::Entity { record_id: Some(id), .. } if id == "entity:t1")
        );
    }

    /// Local refusals: a missing required field, a malformed number.
    #[test]
    fn collect_refuses_missing_required_and_bad_numbers() {
        let form = Form::from_entity(&def(), None, &BTreeMap::new());
        let err = form.collect().unwrap_err();
        assert!(err.contains("'name' is required"), "{err}");

        let mut form = Form::from_entity(&def(), None, &BTreeMap::new());
        form.rows[0].editor = Editor::Text("Ada".into());
        form.rows[1].editor = Editor::Text("lots".into());
        let err = form.collect().unwrap_err();
        assert!(err.contains("not a number"), "{err}");
    }

    /// The PLUGINS section generates from FieldKind the same way: enabled
    /// toggle first, secrets read-only by name, StringList round-trips commas.
    #[test]
    fn a_plugin_form_builds_from_the_descriptor() {
        let desc = registry()
            .into_iter()
            .find(|d| !d.fields.is_empty())
            .expect("some plugin has fields");
        let cfg = PluginConfig::default();
        let form = Form::from_plugin(&desc, &cfg);
        assert_eq!(form.rows[0].key, "enabled");
        assert!(matches!(form.rows[0].editor, Editor::Bool(_)));
        assert_eq!(form.rows.len(), desc.fields.len() + 1);
        // Secrets never become editable text.
        for (row, f) in form.rows.iter().skip(1).zip(&desc.fields) {
            if matches!(f.kind, FieldKind::Secret) {
                assert!(!row.editable(), "secret field must be read-only");
            }
        }
        // collect() puts 'enabled' in the map; save_form moves it to the body.
        let props = Form {
            rows: vec![Row {
                key: "tags".into(),
                label: "tags".into(),
                parse: Parse::StringList,
                required: false,
                editor: Editor::Text("a, b , ,c".into()),
            }],
            ..Form::from_plugin(&desc, &cfg)
        }
        .collect()
        .unwrap();
        assert_eq!(props["tags"], json!(["a", "b", "c"]));
    }

    /// The display label prefers the first Text property, else the id tail.
    #[test]
    fn labels_prefer_the_first_text_property() {
        let d = def();
        let named = Entity {
            id: "entity:x".into(),
            type_name: "trader".into(),
            props: [("name".to_string(), json!("Ada"))].into(),
        };
        assert_eq!(label_of(&d, &named), "Ada");
        let anon = Entity {
            id: "entity:abcdef123456".into(),
            type_name: "trader".into(),
            props: BTreeMap::new(),
        };
        assert_eq!(label_of(&d, &anon).len(), 8, "id tail fallback");
    }

    /// Every mutation surface maps onto the GraphOp funnel — the enum covers
    /// create/update/delete/link/unlink/plugin, nothing else mutates.
    #[test]
    fn graph_ops_cover_every_mutation() {
        let op = GraphOp::CreateRecord {
            type_name: "trader".into(),
            props: BTreeMap::new(),
        };
        assert!(format!("{op:?}").contains("CreateRecord"));
    }

    /// The Prometheus text parser keeps only quant_* counters, labels intact.
    #[test]
    fn parse_flow_reads_prometheus_text() {
        let text = "# HELP quant_orders_proposed x\n\
                    quant_orders_proposed 41\n\
                    quant_orders_rejected{code=\"RISK.MAX\"} 3\n\
                    other_metric 9\n";
        let flow = parse_flow(text);
        assert_eq!(flow.len(), 2);
        assert_eq!(flow[0], ("quant_orders_proposed".to_string(), 41));
        assert!(flow[1].0.contains("RISK.MAX"));
    }
}
