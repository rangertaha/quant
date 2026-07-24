//! `quant console` — the full-screen operator app.
//!
//! Four sections in one two-pane terminal app, every main view **generated
//! from schemas** — no per-type UI code anywhere:
//!
//! - **SETTINGS** — users and groups (read views over `/users`, `/groups`).
//! - **TYPES** — the entity meta-schemas (`GET /entity/types`), rendered as a
//!   schema sheet: properties, types, required flags, relations.
//! - **OBJECTS** — full CRUD over the records of every type: a browser with
//!   `/` filtering, a form with a widget per [`PropType`] (text buffers, a Bool
//!   toggle, an Enum cycler, a live record **picker** for References), and a
//!   relations mode that links/unlinks records along the declared edges.
//! - **PLUGINS** — the plugin registry's config forms (a widget per
//!   [`FieldKind`], secrets shown by name and read-only), saved to the
//!   override store via `PUT /plugins/{name}/override`.
//!
//! Define a new entity type (or register a plugin) and its whole UI exists
//! here immediately — the same meta-schema-as-data idea that lets the dataflow
//! watcher reconcile the running DAG from these very records. The server does
//! the enforcing (RBAC, validation, audit); this client surfaces its answers
//! in the status line.

use std::collections::BTreeMap;
use std::io::Write;

use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::style::{Attribute, Color, Print, ResetColor, SetAttribute, SetForegroundColor};
use crossterm::terminal::{Clear, ClearType};
use crossterm::{cursor, queue};
use serde_json::Value;

use crate::tui_plugin::{oops, put, Screen};
use quant::core::Result;
use quant::server::plugins::{descriptor, registry, FieldKind, PluginConfig, PluginDescriptor};
use quant::store::entity::{Entity, PropType, TypeDef};

// --- client -------------------------------------------------------------------

/// A minimal authenticated client, resolved the standard way (`--url` →
/// `QUANT_SERVER` → local session → default; bearer from `QUANT_TOKEN` or the
/// session).
struct Client {
    http: reqwest::Client,
    base: String,
    token: Option<String>,
}

impl Client {
    fn resolve(url_flag: Option<&str>) -> Self {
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

    async fn get(&self, path: &str) -> Result<Value> {
        self.send(self.req(reqwest::Method::GET, path)).await
    }

    async fn list_types(&self) -> Result<Vec<TypeDef>> {
        let v = self.get("/entity/types").await?;
        serde_json::from_value(v["types"].clone()).map_err(oops)
    }

    async fn list_of(&self, type_name: &str) -> Result<Vec<Entity>> {
        let v = self.get(&format!("/entity/of/{type_name}")).await?;
        serde_json::from_value(v["entities"].clone()).map_err(oops)
    }

    async fn create(&self, type_name: &str, props: &BTreeMap<String, Value>) -> Result<Entity> {
        let v = self
            .send(
                self.req(reqwest::Method::POST, &format!("/entity/of/{type_name}"))
                    .json(props),
            )
            .await?;
        serde_json::from_value(v).map_err(oops)
    }

    async fn update(&self, id: &str, props: &BTreeMap<String, Value>) -> Result<Entity> {
        let v = self
            .send(
                self.req(reqwest::Method::PUT, &format!("/entity/record/{id}"))
                    .json(props),
            )
            .await?;
        serde_json::from_value(v).map_err(oops)
    }

    async fn delete(&self, id: &str) -> Result<()> {
        self.send(self.req(reqwest::Method::DELETE, &format!("/entity/record/{id}")))
            .await
            .map(|_| ())
    }

    async fn related(&self, id: &str, edge: &str) -> Result<Vec<Entity>> {
        let v = self
            .get(&format!("/entity/record/{id}/related/{edge}"))
            .await?;
        serde_json::from_value(v["related"].clone()).map_err(oops)
    }

    async fn relate(&self, from: &str, edge: &str, to: &str, add: bool) -> Result<()> {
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

    async fn names(&self, path: &str, key: &str) -> Result<Vec<String>> {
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

    async fn get_override(&self, name: &str) -> Result<PluginConfig> {
        let v = self.get(&format!("/plugins/{name}/override")).await?;
        serde_json::from_value(v).map_err(oops)
    }

    async fn put_override(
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

// --- the schema-driven form ---------------------------------------------------

/// How a text buffer parses back into JSON on save.
#[derive(Clone, Copy, PartialEq)]
enum Parse {
    Text,
    Number,
    /// Comma-separated → array of strings (plugin `StringList` fields).
    StringList,
}

/// The editable widget behind one field — decided by the schema.
enum Editor {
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

struct Row {
    key: String,
    label: String,
    parse: Parse,
    required: bool,
    editor: Editor,
}

impl Row {
    fn editable(&self) -> bool {
        !matches!(self.editor, Editor::ReadOnly(_))
    }
}

/// What saving this form writes.
enum SaveKind {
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
struct Form {
    title: String,
    kind: SaveKind,
    rows: Vec<Row>,
    /// 0..rows = fields; rows.len() = Cancel; rows.len()+1 = Save.
    focus: usize,
}

/// A record's display label: its first Text property, else the id tail.
fn label_of(def: &TypeDef, e: &Entity) -> String {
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
    fn from_entity(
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
    fn from_plugin(desc: &PluginDescriptor, cfg: &PluginConfig) -> Self {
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
    fn collect(&self) -> std::result::Result<BTreeMap<String, Value>, String> {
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

    fn focus_count(&self) -> usize {
        self.rows.len() + 2
    }
}

// --- console state ------------------------------------------------------------

/// One left-tree entry. Sections are derived from the node kind.
#[derive(Clone)]
enum Node {
    User(String),
    Group(String),
    /// A type's schema sheet (TYPES section).
    Type(String),
    /// A type's records (OBJECTS section).
    Objects(String),
    Plugin(String),
}

impl Node {
    fn section(&self) -> &'static str {
        match self {
            Node::User(_) | Node::Group(_) => "SETTINGS",
            Node::Type(_) => "TYPES",
            Node::Objects(_) => "OBJECTS",
            Node::Plugin(_) => "PLUGINS",
        }
    }

    fn label(&self) -> String {
        match self {
            Node::User(n) => format!("user {n}"),
            Node::Group(n) => format!("group {n}"),
            Node::Type(n) | Node::Objects(n) | Node::Plugin(n) => n.clone(),
        }
    }
}

/// One relation edge's state in the relations mode.
struct EdgeView {
    edge: String,
    target: String,
    related: Vec<(String, String)>,
    picker: Option<(Vec<(String, String)>, usize)>,
    sel: usize,
}

/// What the right pane shows — every variant rendered from schema/data.
enum Pane {
    /// Read-only lines (user/group detail, a type's schema sheet).
    Sheet(Vec<String>),
    Records {
        type_name: String,
        list: Vec<(String, String)>,
        sel: usize,
        filter: String,
        filtering: bool,
        confirm_delete: bool,
    },
    Form(Form),
    Relations {
        type_name: String,
        record_id: String,
        record_label: String,
        edges: Vec<EdgeView>,
        sel: usize,
    },
    Message(String),
}

struct Console {
    client: Client,
    nodes: Vec<Node>,
    types: Vec<TypeDef>,
    records: BTreeMap<String, Vec<Entity>>,
    sel: usize,
    in_pane: bool,
    pane: Pane,
    status: String,
    dirty: bool,
    pending_cancel: bool,
}

/// The full tree: users, groups, types, object types, plugins.
fn build_nodes(users: &[String], groups: &[String], types: &[TypeDef]) -> Vec<Node> {
    let mut order: Vec<&TypeDef> = types.iter().collect();
    order.sort_by_key(|t| (t.kind.as_str(), t.name.clone()));
    let mut nodes = Vec::new();
    nodes.extend(users.iter().cloned().map(Node::User));
    nodes.extend(groups.iter().cloned().map(Node::Group));
    nodes.extend(order.iter().map(|t| Node::Type(t.name.clone())));
    nodes.extend(order.iter().map(|t| Node::Objects(t.name.clone())));
    let mut plugins: Vec<String> = registry().iter().map(|d| d.name.to_string()).collect();
    plugins.sort();
    nodes.extend(plugins.into_iter().map(Node::Plugin));
    nodes
}

/// The schema sheet for a type — the TYPES section's generated view.
fn schema_sheet(def: &TypeDef) -> Vec<String> {
    let mut out = vec![
        format!("{}  ·  kind: {}", def.name, def.kind.as_str()),
        String::new(),
        "PROPERTIES".into(),
    ];
    if def.properties.is_empty() {
        out.push("  (none)".into());
    }
    for p in &def.properties {
        let ty = match &p.ptype {
            PropType::Text => "text".to_string(),
            PropType::Number => "number".to_string(),
            PropType::Date => "date".to_string(),
            PropType::Bool => "bool".to_string(),
            PropType::Enum { options } => format!("enum [{}]", options.join(" | ")),
            PropType::Reference { target } => format!("reference → {target}"),
        };
        let req = if p.required { "  (required)" } else { "" };
        out.push(format!("  {:<16} {ty}{req}", p.key));
    }
    out.push(String::new());
    out.push("RELATIONS".into());
    if def.relations.is_empty() {
        out.push("  (none)".into());
    }
    for r in &def.relations {
        out.push(format!(
            "  {:<16} → {} ({:?})",
            r.edge, r.target_type, r.cardinality
        ));
    }
    out
}

/// Case-insensitive substring filter over record labels/ids.
fn apply_filter(list: &[(String, String)], filter: &str) -> Vec<(String, String)> {
    if filter.is_empty() {
        return list.to_vec();
    }
    let needle = filter.to_lowercase();
    list.iter()
        .filter(|(label, id)| {
            label.to_lowercase().contains(&needle) || id.to_lowercase().contains(&needle)
        })
        .cloned()
        .collect()
}

/// Pretty lines for a user/group JSON detail.
fn detail_sheet(title: &str, v: &Value) -> Vec<String> {
    let mut out = vec![title.to_string(), String::new()];
    match v.as_object() {
        Some(map) => {
            for (k, val) in map {
                match val {
                    Value::Array(a) => {
                        let items: Vec<String> = a
                            .iter()
                            .map(|x| {
                                x.as_str()
                                    .map(String::from)
                                    .unwrap_or_else(|| x.to_string())
                            })
                            .collect();
                        out.push(format!("{k}: {}", items.join(", ")));
                    }
                    other => out.push(format!("{k}: {other}")),
                }
            }
        }
        None => out.push(v.to_string()),
    }
    out
}

impl Console {
    fn block<T>(&self, fut: impl std::future::Future<Output = T>) -> T {
        tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(fut))
    }

    fn type_def(&self, name: &str) -> Option<TypeDef> {
        self.types.iter().find(|t| t.name == name).cloned()
    }

    /// (Re)load the right pane for the current selection.
    fn load_pane(&mut self) {
        self.dirty = false;
        self.pending_cancel = false;
        let Some(node) = self.nodes.get(self.sel).cloned() else {
            self.pane = Pane::Message("nothing here yet".into());
            return;
        };
        let pane = match &node {
            Node::User(name) => self
                .block(self.client.get(&format!("/users/{name}")))
                .map(|v| Pane::Sheet(detail_sheet(&format!("user {name}"), &v))),
            Node::Group(name) => self
                .block(self.client.get(&format!("/groups/{name}")))
                .map(|v| Pane::Sheet(detail_sheet(&format!("group {name}"), &v))),
            Node::Type(name) => match self.type_def(name) {
                Some(def) => Ok(Pane::Sheet(schema_sheet(&def))),
                None => Ok(Pane::Message(format!("unknown type '{name}'"))),
            },
            Node::Objects(name) => {
                let def = self.type_def(name);
                self.block(self.client.list_of(name)).map(|entities| {
                    let list = entities
                        .iter()
                        .map(|e| {
                            let label = def
                                .as_ref()
                                .map(|d| label_of(d, e))
                                .unwrap_or_else(|| e.id.clone());
                            (label, e.id.clone())
                        })
                        .collect();
                    self.records.insert(name.clone(), entities);
                    Pane::Records {
                        type_name: name.clone(),
                        list,
                        sel: 0,
                        filter: String::new(),
                        filtering: false,
                        confirm_delete: false,
                    }
                })
            }
            Node::Plugin(name) => match descriptor(name) {
                Some(desc) => self
                    .block(self.client.get_override(name))
                    .map(|cfg| Pane::Form(Form::from_plugin(&desc, &cfg))),
                None => Ok(Pane::Message(format!("unknown plugin '{name}'"))),
            },
        };
        self.pane = pane.unwrap_or_else(|e| Pane::Message(e.to_string()));
    }

    /// Pickable (label, id) records per Reference-target type of `def`.
    fn pickers_for(&mut self, def: &TypeDef) -> BTreeMap<String, Vec<(String, String)>> {
        let mut out = BTreeMap::new();
        let targets: std::collections::BTreeSet<String> = def
            .properties
            .iter()
            .filter_map(|p| match &p.ptype {
                PropType::Reference { target } => Some(target.clone()),
                _ => None,
            })
            .collect();
        for target in targets {
            let tdef = self.type_def(&target);
            let list = self.block(self.client.list_of(&target)).unwrap_or_default();
            let labelled = list
                .iter()
                .map(|e| {
                    let label = tdef
                        .as_ref()
                        .map(|d| label_of(d, e))
                        .unwrap_or_else(|| e.id.clone());
                    (label, e.id.clone())
                })
                .collect();
            out.insert(target, labelled);
        }
        out
    }

    /// Open the entity form for `record_id` (or a blank one) of `type_name`.
    fn open_entity_form(&mut self, type_name: &str, record_id: Option<String>) {
        let Some(def) = self.type_def(type_name) else {
            return;
        };
        let pickers = self.pickers_for(&def);
        let current = record_id.as_ref().and_then(|id| {
            self.records
                .get(type_name)
                .and_then(|list| list.iter().find(|e| &e.id == id))
                .cloned()
        });
        self.pane = Pane::Form(Form::from_entity(&def, current.as_ref(), &pickers));
        self.in_pane = true;
        self.dirty = false;
    }

    /// Open the relations mode for a record.
    fn open_relations(&mut self, type_name: String, record_id: String, record_label: String) {
        let Some(def) = self.type_def(&type_name) else {
            return;
        };
        let mut edges = Vec::new();
        for rel in &def.relations {
            let related = self
                .block(self.client.related(&record_id, &rel.edge))
                .unwrap_or_default();
            let tdef = self.type_def(&rel.target_type);
            let labelled = related
                .iter()
                .map(|e| {
                    let label = tdef
                        .as_ref()
                        .map(|d| label_of(d, e))
                        .unwrap_or_else(|| e.id.clone());
                    (label, e.id.clone())
                })
                .collect();
            edges.push(EdgeView {
                edge: rel.edge.clone(),
                target: rel.target_type.clone(),
                related: labelled,
                picker: None,
                sel: 0,
            });
        }
        if edges.is_empty() {
            self.status = "this type declares no relations".into();
            return;
        }
        self.pane = Pane::Relations {
            type_name,
            record_id,
            record_label,
            edges,
            sel: 0,
        };
        self.in_pane = true;
    }

    fn save_form(&mut self) {
        let Pane::Form(form) = &self.pane else { return };
        let mut props = match form.collect() {
            Ok(p) => p,
            Err(msg) => {
                self.status = msg;
                return;
            }
        };
        let result = match &form.kind {
            SaveKind::Entity {
                type_name,
                record_id,
            } => match record_id {
                Some(id) => self.block(self.client.update(id, &props)).map(|_| ()),
                None => self
                    .block(self.client.create(type_name, &props))
                    .map(|_| ()),
            },
            SaveKind::Plugin { name } => {
                let enabled = props
                    .remove("enabled")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                self.block(self.client.put_override(name, enabled, &props))
            }
        };
        match result {
            Ok(()) => {
                self.status = "saved".into();
                match &form.kind {
                    SaveKind::Entity { .. } => self.load_pane_records_after_form(),
                    SaveKind::Plugin { .. } => {
                        self.dirty = false;
                        self.load_pane();
                    }
                }
            }
            Err(e) => self.status = e.to_string(),
        }
    }

    /// After an entity form closes, return to that type's records.
    fn load_pane_records_after_form(&mut self) {
        // Reselect the OBJECTS node of the form's type if we're not on it.
        if let Pane::Form(Form {
            kind: SaveKind::Entity { type_name, .. },
            ..
        }) = &self.pane
        {
            let tn = type_name.clone();
            if let Some(pos) = self
                .nodes
                .iter()
                .position(|n| matches!(n, Node::Objects(t) if *t == tn))
            {
                self.sel = pos;
            }
        }
        self.load_pane();
    }
}

// --- key handling --------------------------------------------------------------

/// Handle one key; returns false to quit.
fn console_key(c: &mut Console, k: event::KeyEvent) -> bool {
    if k.kind != KeyEventKind::Press {
        return true;
    }
    if k.code == KeyCode::Char('c') && k.modifiers.contains(KeyModifiers::CONTROL) {
        return false;
    }

    // A typing filter captures characters first.
    if let Pane::Records {
        filter, filtering, ..
    } = &mut c.pane
    {
        if *filtering {
            match k.code {
                KeyCode::Esc => {
                    filter.clear();
                    *filtering = false;
                }
                KeyCode::Enter => *filtering = false,
                KeyCode::Backspace => {
                    filter.pop();
                }
                KeyCode::Char(ch) => filter.push(ch),
                _ => {}
            }
            return true;
        }
    }

    match &mut c.pane {
        Pane::Form(form) if c.in_pane => match k.code {
            KeyCode::Esc => {
                if c.dirty && !c.pending_cancel {
                    c.pending_cancel = true;
                    c.status = "unsaved changes — Esc again to discard".into();
                } else {
                    c.in_pane = false;
                    c.load_pane();
                }
            }
            KeyCode::Up => form.focus = form.focus.saturating_sub(1),
            KeyCode::Down | KeyCode::Tab => {
                form.focus = (form.focus + 1).min(form.focus_count() - 1)
            }
            KeyCode::Enter => {
                if form.focus == form.rows.len() {
                    c.in_pane = false;
                    c.load_pane(); // Cancel
                } else if form.focus == form.rows.len() + 1 {
                    c.save_form(); // Save
                } else {
                    form.focus = (form.focus + 1).min(form.focus_count() - 1);
                }
            }
            KeyCode::Left | KeyCode::Right => {
                if let Some(row) = form.rows.get_mut(form.focus) {
                    let fwd = k.code == KeyCode::Right;
                    match &mut row.editor {
                        Editor::Bool(b) => *b = !*b,
                        Editor::Choice { options, sel } => {
                            *sel = if fwd {
                                (*sel + 1) % options.len()
                            } else {
                                (*sel + options.len() - 1) % options.len()
                            }
                        }
                        Editor::Picker { options, sel } => {
                            *sel = if fwd {
                                (*sel + 1) % options.len()
                            } else {
                                (*sel + options.len() - 1) % options.len()
                            }
                        }
                        Editor::Text(_) | Editor::ReadOnly(_) => {}
                    }
                    c.dirty = true;
                    c.pending_cancel = false;
                }
            }
            KeyCode::Backspace => {
                if let Some(Row {
                    editor: Editor::Text(buf),
                    ..
                }) = form.rows.get_mut(form.focus)
                {
                    buf.pop();
                    c.dirty = true;
                }
            }
            KeyCode::Char(ch) => {
                if let Some(Row {
                    editor: Editor::Text(buf),
                    ..
                }) = form.rows.get_mut(form.focus)
                {
                    buf.push(ch);
                    c.dirty = true;
                    c.pending_cancel = false;
                }
            }
            _ => {}
        },

        Pane::Relations {
            type_name,
            record_id,
            record_label,
            edges,
            sel,
        } if c.in_pane => {
            let (type_name, record_id, record_label) =
                (type_name.clone(), record_id.clone(), record_label.clone());
            // A picker open on the selected edge captures the keys.
            if let Some(edge) = edges.get_mut(*sel) {
                if let Some((options, psel)) = &mut edge.picker {
                    match k.code {
                        KeyCode::Esc => edge.picker = None,
                        KeyCode::Left => *psel = (*psel + options.len() - 1) % options.len(),
                        KeyCode::Right => *psel = (*psel + 1) % options.len(),
                        KeyCode::Enter => {
                            let (_, to) = options[*psel].clone();
                            let edge_name = edge.edge.clone();
                            match c.block(c.client.relate(&record_id, &edge_name, &to, true)) {
                                Ok(()) => {
                                    c.status = "related".into();
                                    c.open_relations(type_name, record_id, record_label);
                                }
                                Err(e) => c.status = e.to_string(),
                            }
                        }
                        _ => {}
                    }
                    return true;
                }
            }
            match k.code {
                KeyCode::Esc => {
                    c.load_pane();
                }
                KeyCode::Up => *sel = sel.saturating_sub(1),
                KeyCode::Down => *sel = (*sel + 1).min(edges.len().saturating_sub(1)),
                KeyCode::Left | KeyCode::Right => {
                    if let Some(edge) = edges.get_mut(*sel) {
                        let n = edge.related.len();
                        if n > 0 {
                            edge.sel = if k.code == KeyCode::Right {
                                (edge.sel + 1) % n
                            } else {
                                (edge.sel + n - 1) % n
                            };
                        }
                    }
                }
                KeyCode::Char('a') => {
                    if let Some(edge) = edges.get(*sel) {
                        let target = edge.target.clone();
                        let tdef = c.type_def(&target);
                        let list = c.block(c.client.list_of(&target)).unwrap_or_default();
                        let options: Vec<(String, String)> = list
                            .iter()
                            .map(|e| {
                                let label = tdef
                                    .as_ref()
                                    .map(|d| label_of(d, e))
                                    .unwrap_or_else(|| e.id.clone());
                                (label, e.id.clone())
                            })
                            .collect();
                        if let Pane::Relations { edges, sel, .. } = &mut c.pane {
                            if options.is_empty() {
                                c.status = format!("no '{target}' records to link");
                            } else if let Some(edge) = edges.get_mut(*sel) {
                                edge.picker = Some((options, 0));
                            }
                        }
                    }
                }
                KeyCode::Char('x') => {
                    if let Some(edge) = edges.get(*sel) {
                        if let Some((_, to)) = edge.related.get(edge.sel).cloned() {
                            let edge_name = edge.edge.clone();
                            match c.block(c.client.relate(&record_id, &edge_name, &to, false)) {
                                Ok(()) => {
                                    c.status = "unlinked".into();
                                    c.open_relations(type_name, record_id, record_label);
                                }
                                Err(e) => c.status = e.to_string(),
                            }
                        }
                    }
                }
                _ => {}
            }
        }

        Pane::Records {
            type_name,
            list,
            sel,
            filter,
            filtering,
            confirm_delete,
        } if c.in_pane => {
            let type_name = type_name.clone();
            let visible = apply_filter(list, filter);
            match k.code {
                KeyCode::Esc | KeyCode::Left => c.in_pane = false,
                KeyCode::Up | KeyCode::Char('k') => {
                    *sel = sel.saturating_sub(1);
                    *confirm_delete = false;
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    *sel = (*sel + 1).min(visible.len().saturating_sub(1));
                    *confirm_delete = false;
                }
                KeyCode::Char('/') => *filtering = true,
                KeyCode::Char('n') => c.open_entity_form(&type_name, None),
                KeyCode::Enter | KeyCode::Char('e') => {
                    if let Some((_, id)) = visible.get(*sel).cloned() {
                        c.open_entity_form(&type_name, Some(id));
                    }
                }
                KeyCode::Char('r') => {
                    if let Some((label, id)) = visible.get(*sel).cloned() {
                        c.open_relations(type_name, id, label);
                    }
                }
                KeyCode::Char('d') => {
                    if let Some((_, id)) = visible.get(*sel).cloned() {
                        if *confirm_delete {
                            match c.block(c.client.delete(&id)) {
                                Ok(()) => {
                                    c.status = "deleted".into();
                                    c.load_pane();
                                }
                                Err(e) => c.status = e.to_string(),
                            }
                        } else {
                            *confirm_delete = true;
                            c.status = "press d again to delete".into();
                        }
                    }
                }
                KeyCode::Char('q') => return false,
                _ => {}
            }
        }

        // Left tree focus (or a read-only pane).
        _ => match k.code {
            KeyCode::Char('q') => return false,
            KeyCode::Up | KeyCode::Char('k') => {
                if c.sel > 0 {
                    c.sel -= 1;
                    c.load_pane();
                }
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if c.sel + 1 < c.nodes.len() {
                    c.sel += 1;
                    c.load_pane();
                }
            }
            KeyCode::Enter | KeyCode::Right | KeyCode::Tab => {
                if matches!(c.pane, Pane::Records { .. } | Pane::Form(_)) {
                    c.in_pane = true;
                }
            }
            KeyCode::F(5) => {
                let types = c.block(c.client.list_types()).unwrap_or_default();
                let users = c
                    .block(c.client.names("/users", "users"))
                    .unwrap_or_default();
                let groups = c
                    .block(c.client.names("/groups", "groups"))
                    .unwrap_or_default();
                c.types = types;
                c.nodes = build_nodes(&users, &groups, &c.types);
                c.sel = c.sel.min(c.nodes.len().saturating_sub(1));
                c.load_pane();
            }
            _ => {}
        },
    }
    true
}

// --- rendering ------------------------------------------------------------------

fn render(screen: &mut Screen, c: &Console) -> Result<()> {
    let out = &mut screen.out;
    let (cols_u, rows_u) = crossterm::terminal::size().map_err(oops)?;
    let (cols, rows) = (cols_u as usize, rows_u as usize);
    queue!(out, Clear(ClearType::All)).map_err(oops)?;
    if rows < 8 || cols < 48 {
        put(out, 0, 0, "terminal too small — enlarge the window", cols)?;
        out.flush().map_err(oops)?;
        return Ok(());
    }

    queue!(
        out,
        cursor::MoveTo(0, 0),
        SetForegroundColor(Color::Black),
        crossterm::style::SetBackgroundColor(Color::Cyan),
        Print(" quant console — settings · types · objects · plugins "),
        ResetColor,
    )
    .map_err(oops)?;

    let left_w = (cols / 3).clamp(18, 32);
    let right_x = left_w as u16 + 2;
    let right_w = cols.saturating_sub(right_x as usize + 1);
    let body_top: u16 = 2;
    let hints_y = rows as u16 - 2;
    let status_y = rows as u16 - 1;
    let body_h = hints_y.saturating_sub(body_top) as usize;
    for y in body_top..hints_y {
        put(out, left_w as u16, y, "│", 1)?;
    }

    // Left tree with section headers. Scroll so the selection stays visible.
    let mut lines: Vec<(Option<usize>, String, bool)> = Vec::new(); // (node idx, text, is_header)
    let mut last_section = "";
    for (i, node) in c.nodes.iter().enumerate() {
        if node.section() != last_section {
            last_section = node.section();
            lines.push((None, last_section.to_string(), true));
        }
        let marker = if i == c.sel {
            if c.in_pane {
                "· "
            } else {
                "▸ "
            }
        } else {
            "  "
        };
        lines.push((Some(i), format!("{marker}{}", node.label()), false));
    }
    let sel_line = lines
        .iter()
        .position(|(n, ..)| *n == Some(c.sel))
        .unwrap_or(0);
    let top = sel_line.saturating_sub(body_h.saturating_sub(1));
    for (row, (node_idx, text, is_header)) in lines.iter().skip(top).take(body_h).enumerate() {
        let y = body_top + row as u16;
        if *is_header {
            queue!(out, cursor::MoveTo(0, y), SetAttribute(Attribute::Bold)).map_err(oops)?;
            put(out, 0, y, text, left_w)?;
            queue!(out, SetAttribute(Attribute::Reset)).map_err(oops)?;
        } else {
            if *node_idx == Some(c.sel) {
                queue!(out, cursor::MoveTo(0, y), SetForegroundColor(Color::Cyan)).map_err(oops)?;
            }
            put(out, 0, y, text, left_w)?;
            queue!(out, ResetColor).map_err(oops)?;
        }
    }

    // Right pane.
    let hint = match &c.pane {
        Pane::Sheet(lines) => {
            for (i, line) in lines.iter().enumerate() {
                let yy = body_top + i as u16;
                if (yy as usize) >= body_top as usize + body_h {
                    break;
                }
                if i == 0 {
                    queue!(
                        out,
                        cursor::MoveTo(right_x, yy),
                        SetAttribute(Attribute::Bold)
                    )
                    .map_err(oops)?;
                }
                put(out, right_x, yy, line, right_w)?;
                queue!(out, SetAttribute(Attribute::Reset)).map_err(oops)?;
            }
            "↑↓ navigate · F5 reload · q quit"
        }
        Pane::Records {
            type_name,
            list,
            sel,
            filter,
            filtering,
            ..
        } => {
            let visible = apply_filter(list, filter);
            queue!(
                out,
                cursor::MoveTo(right_x, body_top),
                SetAttribute(Attribute::Bold)
            )
            .map_err(oops)?;
            put(
                out,
                right_x,
                body_top,
                &format!("{type_name} — {} record(s)", visible.len()),
                right_w,
            )?;
            queue!(out, SetAttribute(Attribute::Reset)).map_err(oops)?;
            if *filtering || !filter.is_empty() {
                put(out, right_x, body_top + 1, &format!("/{filter}"), right_w)?;
            }
            for (i, (label, id)) in visible.iter().enumerate() {
                let yy = body_top + 2 + i as u16;
                if (yy as usize) >= body_top as usize + body_h {
                    break;
                }
                if i == *sel && c.in_pane {
                    queue!(
                        out,
                        cursor::MoveTo(right_x, yy),
                        SetForegroundColor(Color::Cyan)
                    )
                    .map_err(oops)?;
                }
                put(out, right_x, yy, &format!("{label}  ({id})"), right_w)?;
                queue!(out, ResetColor).map_err(oops)?;
            }
            "↑↓ select · Enter edit · n new · d delete · r relations · / filter · Esc tree · q quit"
        }
        Pane::Form(form) => {
            queue!(
                out,
                cursor::MoveTo(right_x, body_top),
                SetAttribute(Attribute::Bold)
            )
            .map_err(oops)?;
            put(out, right_x, body_top, &form.title, right_w)?;
            queue!(out, SetAttribute(Attribute::Reset)).map_err(oops)?;
            for (i, row) in form.rows.iter().enumerate() {
                let yy = body_top + 2 + i as u16;
                if (yy as usize) >= body_top as usize + body_h {
                    break;
                }
                let shown = match &row.editor {
                    Editor::Text(buf) => buf.clone(),
                    Editor::Bool(b) => {
                        if *b {
                            "[x]".into()
                        } else {
                            "[ ]".into()
                        }
                    }
                    Editor::Choice { options, sel } => format!("◂ {} ▸", options[*sel]),
                    Editor::Picker { options, sel } => format!("◂ {} ▸", options[*sel].0),
                    Editor::ReadOnly(s) => s.clone(),
                };
                let req = if row.required { "*" } else { " " };
                if i == form.focus && c.in_pane {
                    queue!(
                        out,
                        cursor::MoveTo(right_x, yy),
                        SetForegroundColor(Color::Cyan)
                    )
                    .map_err(oops)?;
                }
                put(
                    out,
                    right_x,
                    yy,
                    &format!("{req}{:<18} {shown}", row.label),
                    right_w,
                )?;
                queue!(out, ResetColor).map_err(oops)?;
            }
            let by = body_top + 3 + form.rows.len() as u16;
            let cancel_focus = c.in_pane && form.focus == form.rows.len();
            let save_focus = c.in_pane && form.focus == form.rows.len() + 1;
            put(
                out,
                right_x,
                by,
                &format!(
                    "{}  {}",
                    if cancel_focus {
                        "[ CANCEL ]"
                    } else {
                        "  Cancel  "
                    },
                    if save_focus {
                        "[  SAVE  ]"
                    } else {
                        "   Save   "
                    },
                ),
                right_w,
            )?;
            "↑↓ field · type/←→ edit · Enter next/press · Esc cancel"
        }
        Pane::Relations {
            record_label,
            edges,
            sel,
            ..
        } => {
            queue!(
                out,
                cursor::MoveTo(right_x, body_top),
                SetAttribute(Attribute::Bold)
            )
            .map_err(oops)?;
            put(
                out,
                right_x,
                body_top,
                &format!("relations of {record_label}"),
                right_w,
            )?;
            queue!(out, SetAttribute(Attribute::Reset)).map_err(oops)?;
            for (i, edge) in edges.iter().enumerate() {
                let yy = body_top + 2 + i as u16;
                if (yy as usize) >= body_top as usize + body_h {
                    break;
                }
                if i == *sel {
                    queue!(
                        out,
                        cursor::MoveTo(right_x, yy),
                        SetForegroundColor(Color::Cyan)
                    )
                    .map_err(oops)?;
                }
                let line = if let Some((options, psel)) = &edge.picker {
                    format!("{} → add: ◂ {} ▸ (Enter)", edge.edge, options[*psel].0)
                } else {
                    let items: Vec<String> = edge
                        .related
                        .iter()
                        .enumerate()
                        .map(|(j, (label, _))| {
                            if i == *sel && j == edge.sel {
                                format!("[{label}]")
                            } else {
                                label.clone()
                            }
                        })
                        .collect();
                    format!(
                        "{} → {} ({})",
                        edge.edge,
                        if items.is_empty() {
                            "—".to_string()
                        } else {
                            items.join(", ")
                        },
                        edge.target
                    )
                };
                put(out, right_x, yy, &line, right_w)?;
                queue!(out, ResetColor).map_err(oops)?;
            }
            "↑↓ edge · ←→ pick · a add · x unlink · Esc back"
        }
        Pane::Message(m) => {
            put(out, right_x, body_top, m, right_w)?;
            "↑↓ navigate · F5 reload · q quit"
        }
    };

    put(out, 0, hints_y, hint, cols)?;
    queue!(
        out,
        cursor::MoveTo(0, status_y),
        SetForegroundColor(Color::Yellow)
    )
    .map_err(oops)?;
    put(out, 0, status_y, &c.status, cols)?;
    queue!(out, ResetColor).map_err(oops)?;
    out.flush().map_err(oops)?;
    Ok(())
}

// --- entry ----------------------------------------------------------------------

/// Run the console until quit.
pub async fn run(url: Option<&str>) -> Result<()> {
    let client = Client::resolve(url);
    let types = client.list_types().await.unwrap_or_default();
    let users = client.names("/users", "users").await.unwrap_or_default();
    let groups = client.names("/groups", "groups").await.unwrap_or_default();
    let nodes = build_nodes(&users, &groups, &types);
    let mut console = Console {
        client,
        nodes,
        types,
        records: BTreeMap::new(),
        sel: 0,
        in_pane: false,
        pane: Pane::Message("loading…".into()),
        status: String::new(),
        dirty: false,
        pending_cancel: false,
    };
    console.load_pane();

    let mut screen = Screen::enter()?;
    loop {
        render(&mut screen, &console)?;
        if let Event::Key(k) = event::read().map_err(oops)? {
            if !console_key(&mut console, k) {
                break;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use quant::store::entity::{Cardinality, EntityKind, PropDef, RelationDef};
    use serde_json::json;

    fn def() -> TypeDef {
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

    #[test]
    fn the_filter_matches_labels_and_ids_case_insensitively() {
        let list = vec![
            ("Ada".to_string(), "entity:a1".to_string()),
            ("Grace".to_string(), "entity:g1".to_string()),
        ];
        assert_eq!(apply_filter(&list, "gra").len(), 1);
        assert_eq!(apply_filter(&list, "A1").len(), 1);
        assert_eq!(apply_filter(&list, "").len(), 2);
        assert_eq!(apply_filter(&list, "zzz").len(), 0);
    }

    /// The tree covers all four sections in order, types grouped by kind.
    #[test]
    fn the_tree_builds_all_four_sections() {
        let types = vec![
            TypeDef {
                name: "zebra".into(),
                kind: EntityKind::Asset,
                properties: vec![],
                relations: vec![],
            },
            TypeDef {
                name: "desk".into(),
                kind: EntityKind::Group,
                properties: vec![],
                relations: vec![],
            },
        ];
        let nodes = build_nodes(&["ada".to_string()], &["admins".to_string()], &types);
        let sections: Vec<&str> = nodes.iter().map(|n| n.section()).collect();
        // Sections appear contiguously and in order.
        let mut seen = Vec::new();
        for s in sections {
            if seen.last() != Some(&s) {
                seen.push(s);
            }
        }
        assert_eq!(seen, vec!["SETTINGS", "TYPES", "OBJECTS", "PLUGINS"]);
        // Types + Objects both list every type.
        assert_eq!(
            nodes.iter().filter(|n| matches!(n, Node::Type(_))).count(),
            2
        );
        assert_eq!(
            nodes
                .iter()
                .filter(|n| matches!(n, Node::Objects(_)))
                .count(),
            2
        );
        assert!(nodes.iter().any(|n| matches!(n, Node::Plugin(_))));
    }

    /// The TYPES section's sheet is generated from the schema.
    #[test]
    fn the_schema_sheet_renders_properties_and_relations() {
        let sheet = schema_sheet(&def());
        let text = sheet.join("\n");
        assert!(text.contains("trader  ·  kind: person"));
        assert!(text.contains("enum [gold | silver]"));
        assert!(text.contains("reference → desk"));
        assert!(text.contains("mentors"));
        assert!(text.contains("(required)"));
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
}
