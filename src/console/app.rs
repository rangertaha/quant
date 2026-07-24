//! The console app: state, the intent router, and immediate-mode rendering.
//!
//! Every frame is re-rendered from state (ratatui); every key resolves through
//! the [`Keymap`] to an [`Intent`]; navigation intents move the cursor, and
//! transform intents materialize into a [`GraphOp`] the client applies — the
//! architecture the design rule demands: *navigation is pure; keys apply
//! graph transformations*.
//!
//! The composition hierarchy (the operator's taxonomy) and where each level
//! lives: **App** ([`App`] + chrome) → **Sections** (the numbered menu,
//! [`Node::section`]) → **Layouts** ([`Region`] grids, the [`Pane::Deck`]
//! push/pop columns, or a single pane) → **Panels** ([`PanelKind`],
//! [`DeckCol`]) → **Components** ([`table`], forms, key/value lists) →
//! **Elements** (cells, editors, spans).

use std::collections::BTreeMap;

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use ratatui::Frame;
use serde_json::Value;

use super::data::{label_of, Client, Editor, Form, GraphOp, MonitorData, Row, SaveKind};
use super::keymap::{Intent, Keymap, Mode};
use super::theme::{Severity, Theme};
use quant::server::plugins::{descriptor, registry};
use quant::store::entity::{Entity, PropType, TypeDef};

/// One left-tree entry; sections derive from the node kind.
#[derive(Clone)]
pub(crate) enum Node {
    /// The landing dashboard — always first in the tree.
    Monitor,
    User(String),
    Group(String),
    Type(String),
    Objects(String),
    Plugin(String),
}

impl Node {
    fn section(&self) -> &'static str {
        match self {
            Node::Monitor => "MONITOR",
            Node::User(_) | Node::Group(_) => "SETTINGS",
            Node::Type(_) => "TYPES",
            Node::Objects(_) => "OBJECTS",
            Node::Plugin(_) => "PLUGINS",
        }
    }
    fn label(&self) -> String {
        match self {
            Node::Monitor => "overview".to_string(),
            Node::User(n) => format!("user {n}"),
            Node::Group(n) => format!("group {n}"),
            Node::Type(n) | Node::Objects(n) | Node::Plugin(n) => n.clone(),
        }
    }
}

/// The full tree: users, groups, types, object types, plugins.
pub(crate) fn build_nodes(users: &[String], groups: &[String], types: &[TypeDef]) -> Vec<Node> {
    let mut order: Vec<&TypeDef> = types.iter().collect();
    order.sort_by_key(|t| (t.kind.as_str(), t.name.clone()));
    let mut nodes = vec![Node::Monitor];
    nodes.extend(users.iter().cloned().map(Node::User));
    nodes.extend(groups.iter().cloned().map(Node::Group));
    nodes.extend(order.iter().map(|t| Node::Type(t.name.clone())));
    nodes.extend(order.iter().map(|t| Node::Objects(t.name.clone())));
    let mut plugins: Vec<String> = registry().iter().map(|d| d.name.to_string()).collect();
    plugins.sort();
    nodes.extend(plugins.into_iter().map(Node::Plugin));
    nodes
}

/// One relation edge's state in the relations view.
pub(crate) struct EdgeView {
    pub edge: String,
    pub target: String,
    pub related: Vec<(String, String)>,
    pub picker: Option<(Vec<(String, String)>, usize)>,
    pub sel: usize,
}

/// One column in the traversal deck (the yazi-style Miller columns): a
/// list of records, or one record's detail with its relation edges.
pub(crate) enum DeckCol {
    List {
        title: String,
        type_name: String,
        items: Vec<(String, String)>,
        sel: usize,
    },
    Entity {
        title: String,
        id: String,
        props: Vec<(String, String)>,
        edges: Vec<(String, String)>,
        sel: usize,
    },
}

/// The main panel's content — all generated from schema/data. Layouts vary
/// by pane: Monitor is a static Region grid, Deck is a dynamic push/pop
/// column stack, the rest are single panels — all peers under one chrome.
pub(crate) enum Pane {
    Monitor(MonitorData),
    /// The traversal deck: record → relations → related record → … Pushing
    /// adds a column on the right; popping removes it (Esc at depth 1 exits).
    Deck(Vec<DeckCol>),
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

/// The header truth-strip: the facts that must never be off-screen.
pub(crate) struct Truth {
    pub equity: String,
    pub kill_ok: bool,
    /// No live-connected broker anywhere → PAPER.
    pub paper: bool,
}

/// The bottom search bar (the whiteboard's Search slot): fuzzy jump to any
/// menu node from anywhere.
pub(crate) struct CmdBar {
    pub query: String,
    pub sel: usize,
}

/// Rank nodes for a query: prefix beats contains beats in-order subsequence;
/// stable by tree order. Matches labels and section names, case-insensitive.
pub(crate) fn command_matches(nodes: &[Node], query: &str) -> Vec<usize> {
    let q = query.to_lowercase();
    if q.is_empty() {
        return Vec::new();
    }
    let subseq = |hay: &str| {
        let mut it = hay.chars();
        q.chars().all(|c| it.by_ref().any(|h| h == c))
    };
    let mut ranked: Vec<(u8, usize)> = nodes
        .iter()
        .enumerate()
        .filter_map(|(i, n)| {
            let hay = format!(
                "{} {}",
                n.section().to_lowercase(),
                n.label().to_lowercase()
            );
            let rank = if hay.split(' ').any(|w| w.starts_with(&q)) {
                0
            } else if hay.contains(&q) {
                1
            } else if subseq(&hay) {
                2
            } else {
                return None;
            };
            Some((rank, i))
        })
        .collect();
    ranked.sort_by_key(|&(r, i)| (r, i));
    ranked.into_iter().map(|(_, i)| i).collect()
}

/// Tick direction per live number since the previous refresh: the
/// Bloomberg/Eikon convention — green uptick, red downtick, neutral hold —
/// so direction reads before the digits do.
pub(crate) fn tick_of(prev: Option<&f64>, now: f64) -> i8 {
    match prev {
        Some(p) if now > *p => 1,
        Some(p) if now < *p => -1,
        _ => 0,
    }
}

/// The live numbers a monitor snapshot exposes to tick-coloring.
pub(crate) fn monitor_nums(d: &MonitorData) -> BTreeMap<String, f64> {
    let mut out = BTreeMap::new();
    if let Some(a) = &d.account {
        if let Some(v) = a["equity"].as_str().and_then(|s| s.parse().ok()) {
            out.insert("equity".into(), v);
        }
    }
    for b in &d.bots {
        let name = b["name"].as_str().unwrap_or("?");
        if let Some(v) = b["position"].as_str().and_then(|s| s.parse().ok()) {
            out.insert(format!("bot.{name}.position"), v);
        }
        if let Some(v) = b["last_target"].as_f64() {
            out.insert(format!("bot.{name}.target"), v);
        }
    }
    if let Some(flow) = &d.flow {
        for needle in ["proposed", "approved", "fills", "rejected"] {
            let total: u64 = flow
                .iter()
                .filter(|(k, _)| k.contains(needle))
                .map(|(_, v)| v)
                .sum();
            out.insert(format!("flow.{needle}"), total as f64);
        }
    }
    out
}

pub(crate) struct App {
    pub client: Client,
    pub truth: Option<Truth>,
    /// Last refresh's live numbers + the direction each moved this refresh.
    pub prev_nums: BTreeMap<String, f64>,
    pub ticks: BTreeMap<String, i8>,
    pub command: Option<CmdBar>,
    pub keymap: Keymap,
    pub theme: Theme,
    pub nodes: Vec<Node>,
    pub types: Vec<TypeDef>,
    pub records: BTreeMap<String, Vec<Entity>>,
    pub sel: usize,
    pub in_pane: bool,
    pub pane: Pane,
    pub status: (String, Severity),
    pub dirty: bool,
    pub pending_cancel: bool,
    pub help: bool,
    pub quit: bool,
}

impl App {
    fn block<T>(&self, fut: impl std::future::Future<Output = T>) -> T {
        tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(fut))
    }

    fn status_ok(&mut self, msg: impl Into<String>) {
        self.status = (msg.into(), Severity::Ok);
    }
    fn status_err(&mut self, msg: impl Into<String>) {
        self.status = (msg.into(), Severity::Error);
    }

    /// The interaction mode — decides which binding table answers keys.
    pub(crate) fn mode(&self) -> Mode {
        if !self.in_pane {
            return Mode::Tree;
        }
        match &self.pane {
            Pane::Records { .. } => Mode::Records,
            Pane::Form(_) => Mode::Form,
            Pane::Relations { .. } => Mode::Relations,
            Pane::Deck(_) => Mode::Deck,
            _ => Mode::Sheet,
        }
    }

    fn type_def(&self, name: &str) -> Option<TypeDef> {
        self.types.iter().find(|t| t.name == name).cloned()
    }

    /// Apply one graph transformation — THE mutation funnel — then report.
    fn apply(&mut self, op: GraphOp) -> bool {
        match self.block(self.client.apply(&op)) {
            Ok(msg) => {
                self.status_ok(msg);
                true
            }
            Err(e) => {
                self.status_err(e.to_string());
                false
            }
        }
    }

    /// (Re)load the main panel for the current tree selection.
    pub(crate) fn load_pane(&mut self) {
        self.dirty = false;
        self.pending_cancel = false;
        let Some(node) = self.nodes.get(self.sel).cloned() else {
            self.pane = Pane::Message("nothing here yet".into());
            return;
        };
        let pane = match &node {
            Node::Monitor => Ok(self.fetch_monitor()),
            Node::User(name) => self
                .block(self.client.get(&format!("/users/{name}")))
                .map(|v| Pane::Sheet(detail_sheet(&format!("user {name}"), &v))),
            Node::Group(name) => self
                .block(self.client.get(&format!("/groups/{name}")))
                .map(|v| Pane::Sheet(detail_sheet(&format!("group {name}"), &v))),
            Node::Type(name) => Ok(match self.type_def(name) {
                Some(def) => Pane::Sheet(schema_sheet(&def)),
                None => Pane::Message(format!("unknown type '{name}'")),
            }),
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

    /// Fetch the dashboard snapshot and refresh the header truth-strip.
    fn fetch_monitor(&mut self) -> Pane {
        let data = self.block(self.client.monitor());
        self.truth = data.account.as_ref().map(|a| Truth {
            equity: a["equity"].as_str().unwrap_or("?").to_string(),
            kill_ok: !a["kill_switch"].as_bool().unwrap_or(false),
            paper: !data.brokers.iter().any(|b| {
                b["connected"].as_bool().unwrap_or(false) && !b["paper"].as_bool().unwrap_or(true)
            }),
        });
        let nums = monitor_nums(&data);
        self.ticks = nums
            .iter()
            .map(|(k, v)| (k.clone(), tick_of(self.prev_nums.get(k), *v)))
            .collect();
        self.prev_nums = nums;
        Pane::Monitor(data)
    }

    /// The dynamic half: re-poll the API on an idle tick so records created by
    /// the watcher, another operator, or the engine itself appear live —
    /// WITHOUT clobbering in-progress interaction (a dirty form, an open
    /// filter, a pending delete-confirm) and WITHOUT resetting the cursor.
    pub(crate) fn tick_refresh(&mut self) {
        if self.dirty || self.help {
            return;
        }
        match &self.pane {
            Pane::Records {
                filtering: false,
                confirm_delete: false,
                type_name,
                sel,
                filter,
                ..
            } => {
                let (type_name, keep_sel, keep_filter) = (type_name.clone(), *sel, filter.clone());
                let def = self.type_def(&type_name);
                let Ok(entities) = self.block(self.client.list_of(&type_name)) else {
                    return; // transient network blip — keep showing what we have
                };
                let list: Vec<(String, String)> = entities
                    .iter()
                    .map(|e| {
                        let label = def
                            .as_ref()
                            .map(|d| label_of(d, e))
                            .unwrap_or_else(|| e.id.clone());
                        (label, e.id.clone())
                    })
                    .collect();
                self.records.insert(type_name.clone(), entities);
                if let Pane::Records {
                    list: l, sel: s, ..
                } = &mut self.pane
                {
                    *s = keep_sel.min(apply_filter(&list, &keep_filter).len().saturating_sub(1));
                    *l = list;
                }
            }
            // The dashboard and detail sheets are cheap: re-fetch in place.
            Pane::Monitor(_) => self.pane = self.fetch_monitor(),
            Pane::Sheet(_) => self.load_pane(),
            _ => {}
        }
    }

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
            out.insert(
                target,
                list.iter()
                    .map(|e| {
                        let label = tdef
                            .as_ref()
                            .map(|d| label_of(d, e))
                            .unwrap_or_else(|| e.id.clone());
                        (label, e.id.clone())
                    })
                    .collect(),
            );
        }
        out
    }

    fn open_entity_form(&mut self, type_name: &str, record_id: Option<String>) {
        let Some(def) = self.type_def(type_name) else {
            return;
        };
        let pickers = self.pickers_for(&def);
        let current = record_id.as_ref().and_then(|id| {
            self.records
                .get(type_name)
                .and_then(|l| l.iter().find(|e| &e.id == id))
                .cloned()
        });
        self.pane = Pane::Form(Form::from_entity(&def, current.as_ref(), &pickers));
        self.in_pane = true;
        self.dirty = false;
    }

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
            edges.push(EdgeView {
                edge: rel.edge.clone(),
                target: rel.target_type.clone(),
                related: related
                    .iter()
                    .map(|e| {
                        let label = tdef
                            .as_ref()
                            .map(|d| label_of(d, e))
                            .unwrap_or_else(|| e.id.clone());
                        (label, e.id.clone())
                    })
                    .collect(),
                picker: None,
                sel: 0,
            });
        }
        if edges.is_empty() {
            self.status = ("this type declares no relations".into(), Severity::Info);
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

    /// Push the next column onto the deck: a record's detail from a list, or
    /// the related records behind the selected relation edge.
    fn deck_push(&mut self) {
        let Pane::Deck(cols) = &self.pane else {
            return;
        };
        match cols.last() {
            Some(DeckCol::List {
                type_name,
                items,
                sel,
                ..
            }) => {
                let Some((label, id)) = items.get(*sel).cloned() else {
                    return;
                };
                let tn = type_name.clone();
                let v = match self.block(self.client.get(&format!("/entity/record/{id}"))) {
                    Ok(v) => v,
                    Err(e) => {
                        self.status_err(e.to_string());
                        return;
                    }
                };
                let props: Vec<(String, String)> = v["props"]
                    .as_object()
                    .map(|m| {
                        m.iter()
                            .map(|(k, val)| {
                                let shown = val
                                    .as_str()
                                    .map(String::from)
                                    .unwrap_or_else(|| val.to_string());
                                (k.clone(), shown)
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let edges: Vec<(String, String)> = self
                    .type_def(&tn)
                    .map(|d| {
                        d.relations
                            .iter()
                            .map(|r| (r.edge.clone(), r.target_type.clone()))
                            .collect()
                    })
                    .unwrap_or_default();
                if let Pane::Deck(cols) = &mut self.pane {
                    cols.push(DeckCol::Entity {
                        title: label,
                        id,
                        props,
                        edges,
                        sel: 0,
                    });
                }
            }
            Some(DeckCol::Entity { id, edges, sel, .. }) => {
                let Some((edge, target)) = edges.get(*sel).cloned() else {
                    return;
                };
                let id = id.clone();
                let tdef = self.type_def(&target);
                let related = match self.block(self.client.related(&id, &edge)) {
                    Ok(r) => r,
                    Err(e) => {
                        self.status_err(e.to_string());
                        return;
                    }
                };
                let items: Vec<(String, String)> = related
                    .iter()
                    .map(|e| {
                        let label = tdef
                            .as_ref()
                            .map(|d| label_of(d, e))
                            .unwrap_or_else(|| e.id.clone());
                        (label, e.id.clone())
                    })
                    .collect();
                if let Pane::Deck(cols) = &mut self.pane {
                    cols.push(DeckCol::List {
                        title: format!("{edge} → {target}"),
                        type_name: target,
                        items,
                        sel: 0,
                    });
                }
            }
            None => {}
        }
    }

    fn save_form(&mut self) {
        let Pane::Form(form) = &self.pane else { return };
        let mut props = match form.collect() {
            Ok(p) => p,
            Err(msg) => {
                self.status = (msg, Severity::Warn);
                return;
            }
        };
        let op = match &form.kind {
            SaveKind::Entity {
                type_name,
                record_id,
            } => match record_id {
                Some(id) => GraphOp::UpdateRecord {
                    id: id.clone(),
                    props,
                },
                None => GraphOp::CreateRecord {
                    type_name: type_name.clone(),
                    props,
                },
            },
            SaveKind::Plugin { name } => {
                let enabled = props
                    .remove("enabled")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                GraphOp::PutPlugin {
                    name: name.clone(),
                    enabled,
                    config: props,
                }
            }
        };
        let was_entity = matches!(
            &op,
            GraphOp::CreateRecord { .. } | GraphOp::UpdateRecord { .. }
        );
        if self.apply(op) {
            self.dirty = false;
            if was_entity {
                // Back to the type's records.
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
            }
            self.load_pane();
        }
    }

    pub(crate) fn reload_all(&mut self) {
        let types = self.block(self.client.list_types()).unwrap_or_default();
        let users = self
            .block(self.client.names("/users", "users"))
            .unwrap_or_default();
        let groups = self
            .block(self.client.names("/groups", "groups"))
            .unwrap_or_default();
        self.types = types;
        self.nodes = build_nodes(&users, &groups, &self.types);
        self.sel = self.sel.min(self.nodes.len().saturating_sub(1));
        self.keymap.overrides = self.block(self.client.keybinding_overrides());
        let theme_props = self.block(self.client.theme_overrides());
        self.theme = Theme::dark().with_overrides(&theme_props);
        self.load_pane();
    }

    /// Route one key: raw text editing first (form buffers, the filter), then
    /// the keymap → intent → nav-or-transform.
    pub(crate) fn handle_key(&mut self, k: KeyEvent) {
        if self.help {
            self.help = false;
            return;
        }
        // The search bar owns the keyboard while open.
        if self.command.is_some() {
            self.command_key(k.code);
            return;
        }

        // Text capture: a typing filter or a focused text field consumes
        // printable keys before the keymap sees them.
        if let Pane::Records {
            filter, filtering, ..
        } = &mut self.pane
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
                return;
            }
        }
        if self.in_pane {
            if let Pane::Form(form) = &mut self.pane {
                if let Some(Row {
                    editor: Editor::Text(buf),
                    ..
                }) = form.rows.get_mut(form.focus)
                {
                    match k.code {
                        KeyCode::Char(ch) => {
                            buf.push(ch);
                            self.dirty = true;
                            self.pending_cancel = false;
                            return;
                        }
                        KeyCode::Backspace => {
                            buf.pop();
                            self.dirty = true;
                            return;
                        }
                        _ => {}
                    }
                }
            }
        }

        // The menu's number keys: 1..9 jumps straight to a section — the
        // whiteboard's numbered MENU. Structural, so not part of the keymap
        // tables; suppressed while a form has focus (digits are data there).
        if !(self.in_pane && matches!(self.pane, Pane::Form(_))) {
            if let KeyCode::Char(c @ '1'..='9') = k.code {
                let n = c as usize - '1' as usize;
                if let Some(i) = self.section_start(n) {
                    self.sel = i;
                    self.in_pane = false;
                    self.load_pane();
                }
                return;
            }
        }

        let Some(intent) = self.keymap.lookup(self.mode(), &k) else {
            return;
        };
        // The design invariant: every intent is exactly one of navigation
        // (pure) or transformation (a GraphOp) — never both, never neither.
        debug_assert!(intent.is_nav() != intent.is_transform());
        match intent {
            Intent::Quit => self.quit = true,
            Intent::Help => self.help = true,
            Intent::Reload => self.reload_all(),
            Intent::Command => {
                self.command = Some(CmdBar {
                    query: String::new(),
                    sel: 0,
                })
            }
            _ => self.route(intent),
        }
    }

    /// First node of the n-th menu section (0-based), in tree order.
    fn section_start(&self, n: usize) -> Option<usize> {
        let mut last = "";
        let mut seen = 0usize;
        for (i, node) in self.nodes.iter().enumerate() {
            if node.section() != last {
                last = node.section();
                if seen == n {
                    return Some(i);
                }
                seen += 1;
            }
        }
        None
    }

    /// Keys while the search bar is open: type to narrow, Tab/↓ ↑ cycle,
    /// Enter jumps to the selected match, Esc closes.
    fn command_key(&mut self, code: KeyCode) {
        let Some(mut bar) = self.command.take() else {
            return;
        };
        match code {
            KeyCode::Esc => return,
            KeyCode::Enter => {
                let matches = command_matches(&self.nodes, &bar.query);
                if let Some(&i) = matches.get(bar.sel) {
                    self.sel = i;
                    self.in_pane = false;
                    self.load_pane();
                }
                return;
            }
            KeyCode::Tab | KeyCode::Down => {
                let n = command_matches(&self.nodes, &bar.query).len();
                if n > 0 {
                    bar.sel = (bar.sel + 1) % n;
                }
            }
            KeyCode::Up => {
                let n = command_matches(&self.nodes, &bar.query).len();
                if n > 0 {
                    bar.sel = (bar.sel + n - 1) % n;
                }
            }
            KeyCode::Backspace => {
                bar.query.pop();
                bar.sel = 0;
            }
            KeyCode::Char(c) => {
                bar.query.push(c);
                bar.sel = 0;
            }
            _ => {}
        }
        self.command = Some(bar);
    }

    /// Navigation moves the cursor; transforms become GraphOps.
    fn route(&mut self, intent: Intent) {
        match self.mode() {
            Mode::Tree | Mode::Sheet => match intent {
                Intent::Up => {
                    if self.sel > 0 {
                        self.sel -= 1;
                        self.load_pane();
                    }
                }
                Intent::Down => {
                    if self.sel + 1 < self.nodes.len() {
                        self.sel += 1;
                        self.load_pane();
                    }
                }
                Intent::FocusPane | Intent::Enter => {
                    if matches!(self.pane, Pane::Records { .. } | Pane::Form(_)) {
                        self.in_pane = true;
                    }
                }
                Intent::Back => self.in_pane = false,
                _ => {}
            },

            Mode::Records => {
                let Pane::Records {
                    type_name,
                    list,
                    sel,
                    filter,
                    filtering,
                    confirm_delete,
                } = &mut self.pane
                else {
                    return;
                };
                let type_name = type_name.clone();
                let visible = apply_filter(list, filter);
                match intent {
                    Intent::Back => self.in_pane = false,
                    Intent::Up => {
                        *sel = sel.saturating_sub(1);
                        *confirm_delete = false;
                    }
                    Intent::Down => {
                        *sel = (*sel + 1).min(visible.len().saturating_sub(1));
                        *confirm_delete = false;
                    }
                    Intent::Filter => *filtering = true,
                    Intent::New => self.open_entity_form(&type_name, None),
                    Intent::Edit => {
                        if let Some((_, id)) = visible.get(*sel).cloned() {
                            self.open_entity_form(&type_name, Some(id));
                        }
                    }
                    Intent::Relations => {
                        if let Some((label, id)) = visible.get(*sel).cloned() {
                            self.open_relations(type_name, id, label);
                        }
                    }
                    Intent::Traverse => {
                        let at = (*sel).min(visible.len().saturating_sub(1));
                        self.pane = Pane::Deck(vec![DeckCol::List {
                            title: type_name.clone(),
                            type_name,
                            items: visible,
                            sel: at,
                        }]);
                        self.in_pane = true;
                    }
                    Intent::Delete => {
                        if let Some((_, id)) = visible.get(*sel).cloned() {
                            if *confirm_delete {
                                if self.apply(GraphOp::DeleteRecord { id }) {
                                    self.load_pane();
                                }
                            } else {
                                *confirm_delete = true;
                                self.status = ("press d again to delete".into(), Severity::Warn);
                            }
                        }
                    }
                    _ => {}
                }
            }

            Mode::Form => {
                let Pane::Form(form) = &mut self.pane else {
                    return;
                };
                match intent {
                    Intent::Back => {
                        if self.dirty && !self.pending_cancel {
                            self.pending_cancel = true;
                            self.status = (
                                "unsaved changes — Esc again to discard".into(),
                                Severity::Warn,
                            );
                        } else {
                            self.in_pane = false;
                            self.load_pane();
                        }
                    }
                    Intent::Up => form.focus = form.focus.saturating_sub(1),
                    Intent::Down => form.focus = (form.focus + 1).min(form.focus_count() - 1),
                    Intent::Enter => {
                        if form.focus == form.rows.len() {
                            self.in_pane = false;
                            self.load_pane();
                        } else if form.focus == form.rows.len() + 1 {
                            self.save_form();
                        } else {
                            form.focus = (form.focus + 1).min(form.focus_count() - 1);
                        }
                    }
                    Intent::Left | Intent::Right => {
                        let fwd = intent == Intent::Right;
                        if let Some(row) = form.rows.get_mut(form.focus) {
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
                                _ => {}
                            }
                            self.dirty = true;
                            self.pending_cancel = false;
                        }
                    }
                    _ => {}
                }
            }

            Mode::Deck => match intent {
                Intent::Enter => self.deck_push(),
                Intent::Left | Intent::Back => {
                    if let Pane::Deck(cols) = &mut self.pane {
                        if cols.len() > 1 {
                            cols.pop();
                            return;
                        }
                    }
                    self.in_pane = false;
                    self.load_pane();
                }
                Intent::Up | Intent::Down => {
                    let down = intent == Intent::Down;
                    if let Pane::Deck(cols) = &mut self.pane {
                        if let Some(col) = cols.last_mut() {
                            let (sel, n) = match col {
                                DeckCol::List { sel, items, .. } => (sel, items.len()),
                                DeckCol::Entity { sel, edges, .. } => (sel, edges.len()),
                            };
                            if down {
                                *sel = (*sel + 1).min(n.saturating_sub(1));
                            } else {
                                *sel = sel.saturating_sub(1);
                            }
                        }
                    }
                }
                _ => {}
            },

            Mode::Relations => {
                let Pane::Relations {
                    type_name,
                    record_id,
                    record_label,
                    edges,
                    sel,
                } = &mut self.pane
                else {
                    return;
                };
                let (type_name, record_id, record_label) =
                    (type_name.clone(), record_id.clone(), record_label.clone());
                // An open picker consumes navigation + Enter.
                if let Some(edge) = edges.get_mut(*sel) {
                    if let Some((options, psel)) = &mut edge.picker {
                        match intent {
                            Intent::Back => edge.picker = None,
                            Intent::Left => *psel = (*psel + options.len() - 1) % options.len(),
                            Intent::Right => *psel = (*psel + 1) % options.len(),
                            Intent::Enter => {
                                let (_, to) = options[*psel].clone();
                                let op = GraphOp::Link {
                                    from: record_id.clone(),
                                    edge: edge.edge.clone(),
                                    to,
                                };
                                if self.apply(op) {
                                    self.open_relations(type_name, record_id, record_label);
                                }
                            }
                            _ => {}
                        }
                        return;
                    }
                }
                match intent {
                    Intent::Back => self.load_pane(),
                    Intent::Up => *sel = sel.saturating_sub(1),
                    Intent::Down => *sel = (*sel + 1).min(edges.len().saturating_sub(1)),
                    Intent::Left | Intent::Right => {
                        if let Some(edge) = edges.get_mut(*sel) {
                            let n = edge.related.len();
                            if n > 0 {
                                edge.sel = if intent == Intent::Right {
                                    (edge.sel + 1) % n
                                } else {
                                    (edge.sel + n - 1) % n
                                };
                            }
                        }
                    }
                    Intent::Link => {
                        if let Some(edge) = edges.get(*sel) {
                            let target = edge.target.clone();
                            let tdef = self.type_def(&target);
                            let list = self.block(self.client.list_of(&target)).unwrap_or_default();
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
                            if let Pane::Relations { edges, sel, .. } = &mut self.pane {
                                if options.is_empty() {
                                    self.status =
                                        (format!("no '{target}' records to link"), Severity::Warn);
                                } else if let Some(edge) = edges.get_mut(*sel) {
                                    edge.picker = Some((options, 0));
                                }
                            }
                        }
                    }
                    Intent::Unlink => {
                        if let Some(edge) = edges.get(*sel) {
                            if let Some((_, to)) = edge.related.get(edge.sel).cloned() {
                                let op = GraphOp::Unlink {
                                    from: record_id.clone(),
                                    edge: edge.edge.clone(),
                                    to,
                                };
                                if self.apply(op) {
                                    self.open_relations(type_name, record_id, record_label);
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

// --- the table scheme -----------------------------------------------------------
//
// Compact single-line rows in content-fit columns — the trading-platform
// idiom with zero wasted padding: each column is exactly as wide as its
// longest cell (label included), single-space gutters. A table is DESCRIBED
// (columns + rows), not hand-drawn; this is the layout scheme `view` records
// will later express as data, with this renderer as its interpreter.

type Cell = (String, ratatui::style::Style);

/// A column spec: header label + right-align (for numerics).
pub(crate) struct Col {
    pub label: &'static str,
    pub right: bool,
}

impl Col {
    const fn new(label: &'static str) -> Self {
        Col {
            label,
            right: false,
        }
    }
    const fn num(label: &'static str) -> Self {
        Col { label, right: true }
    }
}

/// Measure content-fit widths: max of the label and every cell in the column.
pub(crate) fn fit_widths(cols: &[Col], rows: &[Vec<Cell>]) -> Vec<usize> {
    cols.iter()
        .enumerate()
        .map(|(i, c)| {
            rows.iter()
                .map(|r| r.get(i).map_or(0, |(t, _)| t.chars().count()))
                .chain(std::iter::once(c.label.chars().count()))
                .max()
                .unwrap_or(0)
        })
        .collect()
}

/// Render header + rows as compact lines, columns exactly content-wide.
fn table<'a>(th: &Theme, cols: &[Col], rows: Vec<Vec<Cell>>) -> Vec<Line<'a>> {
    let widths = fit_widths(cols, &rows);
    let pad = |t: &str, i: usize| {
        let w = widths[i];
        if cols[i].right {
            format!("{t:>w$}")
        } else {
            format!("{t:<w$}")
        }
    };
    let mut out = vec![Line::styled(
        cols.iter()
            .enumerate()
            .map(|(i, c)| pad(c.label, i))
            .collect::<Vec<_>>()
            .join(" "),
        th.header(),
    )];
    for row in rows {
        let mut spans = Vec::new();
        for (i, (text, style)) in row.into_iter().enumerate() {
            if i > 0 {
                spans.push(Span::raw(" "));
            }
            spans.push(Span::styled(pad(&text, i), style));
        }
        out.push(Line::from(spans));
    }
    out
}

// --- layouts and panels ---------------------------------------------------------
//
// The whiteboard scheme: a screen = a LAYOUT (a tree of row/column splits)
// with PANELS (components) placed in its regions, all inside the same
// chrome. Described as data — the shape `view` records will express — and
// interpreted recursively by `render_region`.

/// A dashboard component that can be placed in a layout region.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum PanelKind {
    Account,
    Bots,
    Brokers,
    Flow,
    Activity,
    Alerts,
}

/// A layout region: a panel, or a split into weighted children.
pub(crate) enum Region {
    Panel(PanelKind),
    Rows(Vec<(Constraint, Region)>),
    Cols(Vec<(Constraint, Region)>),
}

/// Interpret a layout tree into rendered panels.
fn render_region(
    f: &mut Frame,
    area: Rect,
    region: &Region,
    th: &Theme,
    d: &MonitorData,
    ticks: &BTreeMap<String, i8>,
) {
    match region {
        Region::Panel(kind) => {
            f.render_widget(Paragraph::new(panel_lines(th, d, *kind, ticks)), area);
        }
        Region::Rows(children) => {
            let rects = Layout::vertical(children.iter().map(|(c, _)| *c)).split(area);
            for (rect, (_, child)) in rects.iter().zip(children) {
                render_region(f, *rect, child, th, d, ticks);
            }
        }
        Region::Cols(children) => {
            // One-column gutters between siblings — no border soup.
            let rects = Layout::horizontal(children.iter().map(|(c, _)| *c))
                .spacing(1)
                .split(area);
            for (rect, (_, child)) in rects.iter().zip(children) {
                render_region(f, *rect, child, th, d, ticks);
            }
        }
    }
}

/// The MONITOR layout, per the operator's whiteboard: a main column of three
/// rows (the bottom row split in two) and a right sidebar stack. Narrow
/// terminals fall back to one stacked column.
fn monitor_layout(width: u16) -> Region {
    use Constraint::{Fill, Length};
    if width < 90 {
        return Region::Rows(vec![
            (Length(3), Region::Panel(PanelKind::Account)),
            (Fill(2), Region::Panel(PanelKind::Bots)),
            (Fill(2), Region::Panel(PanelKind::Brokers)),
            (Fill(2), Region::Panel(PanelKind::Flow)),
            (Fill(3), Region::Panel(PanelKind::Activity)),
            (Fill(1), Region::Panel(PanelKind::Alerts)),
        ]);
    }
    Region::Cols(vec![
        (
            Fill(3),
            Region::Rows(vec![
                (Length(3), Region::Panel(PanelKind::Account)),
                (Fill(2), Region::Panel(PanelKind::Bots)),
                (
                    Fill(2),
                    Region::Cols(vec![
                        (Fill(1), Region::Panel(PanelKind::Activity)),
                        (Fill(1), Region::Panel(PanelKind::Flow)),
                    ]),
                ),
            ]),
        ),
        (
            Fill(1),
            Region::Rows(vec![
                (Fill(1), Region::Panel(PanelKind::Brokers)),
                (Fill(1), Region::Panel(PanelKind::Alerts)),
            ]),
        ),
    ])
}

/// One panel's compact lines — header first, then a content-fit table.
fn panel_lines<'a>(
    th: &Theme,
    d: &MonitorData,
    kind: PanelKind,
    ticks: &BTreeMap<String, i8>,
) -> Vec<Line<'a>> {
    let plain = ratatui::style::Style::default();
    // Direction paints the number: up = ok, down = danger, hold = base.
    let tick = |key: String, base: ratatui::style::Style| match ticks.get(&key) {
        Some(1) => th.status(Severity::Ok),
        Some(-1) => th.status(Severity::Error),
        _ => base,
    };
    let sstr = |v: &Value, k: &str| v[k].as_str().unwrap_or("—").to_string();
    let mut lines = Vec::new();
    match kind {
        PanelKind::Account => {
            lines.push(Line::styled("ACCOUNT", th.header()));
            match &d.account {
                Some(a) => lines.push(Line::from(vec![
                    Span::styled("equity ", th.muted()),
                    Span::styled(sstr(a, "equity"), tick("equity".into(), th.title())),
                    Span::styled("  allocated ", th.muted()),
                    Span::raw(sstr(a, "allocated")),
                    Span::styled("  exposure ", th.muted()),
                    Span::raw(sstr(a, "exposure")),
                    Span::styled("  kill-switch ", th.muted()),
                    if a["kill_switch"].as_bool().unwrap_or(false) {
                        Span::styled("TRIPPED", th.status(Severity::Error))
                    } else {
                        Span::styled("ok", th.status(Severity::Ok))
                    },
                ])),
                None => lines.push(Line::styled("unavailable", th.muted())),
            }
        }
        PanelKind::Bots => {
            const BOTS: &[Col] = &[
                Col::new("NAME"),
                Col::new("INSTRUMENT"),
                Col::new("STATE"),
                Col::num("SLEEVE"),
                Col::num("POSITION"),
                Col::num("TARGET"),
            ];
            lines.push(Line::styled(
                format!("BOTS ({})", d.bots.len()),
                th.header(),
            ));
            if d.bots.is_empty() {
                lines.push(Line::styled("(none running)", th.muted()));
            } else {
                let rows = d
                    .bots
                    .iter()
                    .map(|b| {
                        let state = sstr(b, "state");
                        let state_style = if state == "RUNNING" {
                            th.status(Severity::Ok)
                        } else {
                            th.muted()
                        };
                        vec![
                            (sstr(b, "name"), plain),
                            (sstr(b, "instrument"), plain),
                            (state, state_style),
                            (sstr(b, "sleeve"), plain),
                            (
                                sstr(b, "position"),
                                tick(format!("bot.{}.position", sstr(b, "name")), plain),
                            ),
                            (
                                format!("{:.4}", b["last_target"].as_f64().unwrap_or(0.0)),
                                tick(format!("bot.{}.target", sstr(b, "name")), plain),
                            ),
                        ]
                    })
                    .collect();
                lines.extend(table(th, BOTS, rows));
            }
        }
        PanelKind::Brokers => {
            const BROKERS: &[Col] = &[
                Col::new("NAME"),
                Col::new("LINK"),
                Col::new("MODE"),
                Col::new("CREDS"),
            ];
            lines.push(Line::styled(
                format!("BROKERS ({})", d.brokers.len()),
                th.header(),
            ));
            if d.brokers.is_empty() {
                lines.push(Line::styled("(none)", th.muted()));
            } else {
                let rows = d
                    .brokers
                    .iter()
                    .map(|b| {
                        let connected = b["connected"].as_bool().unwrap_or(false);
                        let paper = b["paper"].as_bool().unwrap_or(true);
                        let creds = b["credentialsResolved"].as_bool().unwrap_or(false);
                        vec![
                            (sstr(b, "name"), plain),
                            (
                                if connected {
                                    "● connected".into()
                                } else {
                                    "○ standby".into()
                                },
                                if connected {
                                    th.status(Severity::Ok)
                                } else {
                                    th.muted()
                                },
                            ),
                            (
                                if paper { "paper".into() } else { "LIVE".into() },
                                if paper {
                                    th.muted()
                                } else {
                                    th.status(Severity::Warn)
                                },
                            ),
                            (
                                if creds { "ok".into() } else { "—".into() },
                                if creds {
                                    th.status(Severity::Ok)
                                } else {
                                    th.muted()
                                },
                            ),
                        ]
                    })
                    .collect();
                lines.extend(table(th, BROKERS, rows));
            }
        }
        PanelKind::Flow => {
            lines.push(Line::styled("ORDER FLOW", th.header()));
            match &d.flow {
                None => lines.push(Line::styled(
                    "metrics off — enable [observability].metrics",
                    th.muted(),
                )),
                Some(flow) => {
                    let total = |needle: &str| -> u64 {
                        flow.iter()
                            .filter(|(k, _)| k.contains(needle))
                            .map(|(_, v)| v)
                            .sum()
                    };
                    let rejected = total("rejected");
                    lines.push(Line::from(vec![
                        Span::styled("proposed ", th.muted()),
                        Span::raw(total("proposed").to_string()),
                        Span::styled(" → approved ", th.muted()),
                        Span::raw(total("approved").to_string()),
                        Span::styled(" → fills ", th.muted()),
                        Span::styled(total("fills").to_string(), tick("flow.fills".into(), plain)),
                    ]));
                    lines.push(Line::from(vec![
                        Span::styled("rejected ", th.muted()),
                        Span::styled(
                            rejected.to_string(),
                            if rejected > 0 {
                                th.status(Severity::Error)
                            } else {
                                th.status(Severity::Ok)
                            },
                        ),
                    ]));
                    for (k, v) in flow
                        .iter()
                        .filter(|(k, _)| k.contains("rejected") && k.contains("code="))
                    {
                        let code = k
                            .split("code=\"")
                            .nth(1)
                            .and_then(|r| r.split('"').next())
                            .unwrap_or(k);
                        lines.push(Line::styled(
                            format!(" {code} {v}"),
                            th.status(Severity::Error),
                        ));
                    }
                }
            }
        }
        PanelKind::Activity => {
            const RUNS: &[Col] = &[
                Col::new("RUN"),
                Col::new("KIND"),
                Col::new("SYMBOL"),
                Col::num("RETURN"),
            ];
            lines.push(Line::styled(
                format!("ACTIVITY ({} runs)", d.runs.len()),
                th.header(),
            ));
            if d.runs.is_empty() {
                lines.push(Line::styled("(no runs yet)", th.muted()));
            } else {
                let rows = d
                    .runs
                    .iter()
                    .take(8)
                    .map(|r| {
                        let ret = r["total_return"].as_f64().unwrap_or(0.0);
                        vec![
                            (sstr(r, "id"), plain),
                            (sstr(r, "kind"), th.muted()),
                            (sstr(r, "symbol"), plain),
                            (
                                format!("{:+.2}%", ret * 100.0),
                                if ret >= 0.0 {
                                    th.status(Severity::Ok)
                                } else {
                                    th.status(Severity::Error)
                                },
                            ),
                        ]
                    })
                    .collect();
                lines.extend(table(th, RUNS, rows));
            }
        }
        PanelKind::Alerts => {
            lines.push(Line::styled(
                format!("ALERTS ({})", d.alerts.len()),
                th.header(),
            ));
            if d.alerts.is_empty() {
                lines.push(Line::styled("(none armed)", th.muted()));
            }
            for a in &d.alerts {
                lines.push(Line::styled(
                    format!(
                        "{} {} {}",
                        sstr(a, "symbol"),
                        sstr(a, "op"),
                        a["price"].as_f64().unwrap_or(0.0)
                    ),
                    th.status(Severity::Warn),
                ));
            }
        }
    }
    lines
}

// --- pure view helpers ----------------------------------------------------------// --- pure view helpers ----------------------------------------------------------

pub(crate) fn apply_filter(list: &[(String, String)], filter: &str) -> Vec<(String, String)> {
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

pub(crate) fn schema_sheet(def: &TypeDef) -> Vec<String> {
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

pub(crate) fn detail_sheet(title: &str, v: &Value) -> Vec<String> {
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

// --- rendering ------------------------------------------------------------------

pub(crate) fn render(app: &App, f: &mut Frame) {
    let th = &app.theme;
    // The ground: deep navy under everything — never stock terminal black.
    f.render_widget(Block::default().style(th.base()), f.area());

    // The whiteboard chrome: numbered MENU on top, content, then the status
    // row and the bottom bar (Search left · Actions right). On very short
    // terminals the status row yields to content (`?` still has everything).
    let show_status = f.area().height >= 10;
    let [header, body, status, bottom] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Fill(1),
        Constraint::Length(u16::from(show_status)),
        Constraint::Length(1),
    ])
    .areas(f.area());

    render_header(app, f, header);

    // Responsive horizontal split: the nav rail scales with the terminal and
    // collapses entirely below ~48 columns — narrow screens show ONE pane
    // (tree or content, tracking focus) instead of two crushed ones.
    let nav_w = if body.width < 48 {
        if app.in_pane {
            0
        } else {
            body.width
        }
    } else {
        (body.width / 4).clamp(24, 32)
    };
    let [nav, main] =
        Layout::horizontal([Constraint::Length(nav_w), Constraint::Fill(1)]).areas(body);
    if nav_w > 0 {
        render_nav(app, f, nav);
    }
    if main.width > 0 {
        render_main(app, f, main);
    }

    // Bottom bar — the whiteboard's layout: Search (left) · Actions (right).
    let search_line = match &app.command {
        Some(bar) => {
            let matches = command_matches(&app.nodes, &bar.query);
            let preview = match matches.get(bar.sel).and_then(|&i| app.nodes.get(i)) {
                Some(node) => format!(
                    "  ▸ {} · {} ({}/{})",
                    node.section(),
                    node.label(),
                    bar.sel + 1,
                    matches.len()
                ),
                None if bar.query.is_empty() => "  type to jump anywhere".to_string(),
                None => "  no match".to_string(),
            };
            Line::from(vec![
                Span::styled(" ⌕ ", th.focus()),
                Span::styled(format!("{}▏", bar.query), th.focus()),
                Span::styled(preview, th.muted()),
            ])
        }
        None => Line::from(vec![
            Span::styled(" ⌕ ", th.muted()),
            Span::styled(": search · 1-9 menu", th.muted()),
        ]),
    };
    f.render_widget(Paragraph::new(search_line).style(th.panel()), bottom);
    let actions = format!("{} ", Keymap::action_hints(app.mode()));
    let aw = actions.chars().count() as u16;
    if bottom.width > aw + 24 {
        let right = Rect {
            x: bottom.right().saturating_sub(aw),
            y: bottom.y,
            width: aw,
            height: 1,
        };
        f.render_widget(
            Paragraph::new(actions).style(th.muted().bg(th.panel)),
            right,
        );
    }

    // Status row: the message left; the mode + position readout right.
    if show_status {
        let (msg, sev) = &app.status;
        f.render_widget(
            Paragraph::new(format!(" {msg}")).style(th.status(*sev)),
            status,
        );
        let where_am_i = {
            let mode = match app.mode() {
                Mode::Tree => "TREE",
                Mode::Records => "RECORDS",
                Mode::Form => "FORM",
                Mode::Relations => "RELATIONS",
                Mode::Sheet => "SHEET",
                Mode::Deck => "DECK",
            };
            match &app.pane {
                Pane::Monitor(_) => "MONITOR ".to_string(),
                Pane::Deck(cols) => format!("DECK depth {} ", cols.len()),
                Pane::Records {
                    list, sel, filter, ..
                } => {
                    let n = apply_filter(list, filter).len();
                    format!("{mode} {}/{} ", (*sel + 1).min(n), n)
                }
                Pane::Form(form) => format!("{mode} {}/{} ", form.focus + 1, form.focus_count()),
                _ => format!("{mode} "),
            }
        };
        let w = where_am_i.chars().count() as u16;
        if status.width > w + 10 {
            let right = Rect {
                x: status.right().saturating_sub(w),
                y: status.y,
                width: w,
                height: 1,
            };
            f.render_widget(
                Paragraph::new(where_am_i).style(th.status(Severity::Info)),
                right,
            );
        }
    }

    if app.help {
        render_help(app, f);
    }
}

/// The top bar: wordmark + the section tabs (active = the tree selection's
/// section), in the trading-terminal idiom. Tabs hide on narrow terminals.
fn render_header(app: &App, f: &mut Frame, area: Rect) {
    let th = &app.theme;
    let mut spans = vec![
        Span::styled(" ◆ quant ", th.focus()),
        Span::styled("console", th.muted()),
    ];
    if area.width >= 48 {
        let active = app.nodes.get(app.sel).map(Node::section).unwrap_or("");
        for (i, section) in ["MONITOR", "SETTINGS", "TYPES", "OBJECTS", "PLUGINS"]
            .into_iter()
            .enumerate()
        {
            spans.push(Span::raw(" "));
            spans.push(Span::styled(
                format!(" {} {section} ", i + 1),
                if section == active {
                    th.active_tab()
                } else {
                    th.muted()
                },
            ));
        }
    }
    f.render_widget(Paragraph::new(Line::from(spans)).style(th.panel()), area);
    // Right edge: the truth-strip — mode, kill-switch, equity (facts that must
    // never be off-screen) — falling back to the server target before the
    // first /account fetch lands.
    let right_line = match &app.truth {
        Some(t) => Line::from(vec![
            Span::styled(
                if t.paper { "PAPER" } else { "LIVE" },
                if t.paper {
                    th.status(Severity::Ok)
                } else {
                    th.status(Severity::Warn)
                },
            ),
            Span::styled(" · ", th.muted()),
            Span::styled(
                if t.kill_ok { "kill:ok" } else { "KILL TRIPPED" },
                if t.kill_ok {
                    th.status(Severity::Ok)
                } else {
                    th.status(Severity::Error)
                },
            ),
            Span::styled(" · $", th.muted()),
            Span::styled(t.equity.clone(), th.title()),
            Span::raw(" "),
        ]),
        None => Line::styled(format!("{} ", app.client.base()), th.muted()),
    };
    let w = right_line.width() as u16;
    if area.width > w + 40 {
        let right = Rect {
            x: area.right().saturating_sub(w),
            y: area.y,
            width: w,
            height: 1,
        };
        f.render_widget(Paragraph::new(right_line).style(th.panel()), right);
    }
}

fn render_nav(app: &App, f: &mut Frame, area: Rect) {
    let th = &app.theme;
    // No frame: just the separator rule on the right edge (accent = tree has
    // focus). Every other cell is content.
    let block = Block::default()
        .style(th.panel())
        .borders(Borders::RIGHT)
        .border_style(th.border(!app.in_pane));
    let inner = block.inner(area);
    f.render_widget(block, area);

    let mut lines: Vec<Line> = Vec::new();
    let mut sel_line = 0usize;
    let mut last_section = "";
    for (i, node) in app.nodes.iter().enumerate() {
        if node.section() != last_section {
            last_section = node.section();
            lines.push(Line::styled(last_section.to_string(), th.header()));
        }
        if i == app.sel {
            sel_line = lines.len();
        }
        let style = if i == app.sel {
            th.focus()
        } else {
            ratatui::style::Style::default()
        };
        let marker = if i == app.sel { "▸ " } else { "  " };
        lines.push(Line::styled(format!("{marker}{}", node.label()), style));
    }
    let top = sel_line.saturating_sub(inner.height.saturating_sub(1) as usize);
    let visible: Vec<Line> = lines.into_iter().skip(top).collect();
    f.render_widget(Paragraph::new(visible), inner);
}

fn render_main(app: &App, f: &mut Frame, area: Rect) {
    let th = &app.theme;
    let title = match &app.pane {
        // Titles carry live context: counts, the filter, unsaved state.
        Pane::Monitor(d) => format!(
            "monitor · {} bots · {} brokers · {} runs",
            d.bots.len(),
            d.brokers.len(),
            d.runs.len()
        ),
        Pane::Records {
            type_name,
            list,
            filter,
            ..
        } => {
            let shown = apply_filter(list, filter).len();
            if shown == list.len() {
                format!("objects ▸ {type_name} ({shown})")
            } else {
                format!("objects ▸ {type_name} ({shown}/{})", list.len())
            }
        }
        Pane::Form(form) => {
            let dot = if app.dirty { "● " } else { "" };
            format!("{dot}{}", form.title)
        }
        Pane::Relations {
            record_label,
            edges,
            ..
        } => {
            format!("relations ▸ {record_label} ({} edges)", edges.len())
        }
        Pane::Deck(cols) => {
            let names: Vec<&str> = cols
                .iter()
                .map(|c| match c {
                    DeckCol::List { title, .. } | DeckCol::Entity { title, .. } => title.as_str(),
                })
                .collect();
            format!("traverse ▸ {}", names.join(" ▸ "))
        }
        Pane::Sheet(_) => "details".into(),
        Pane::Message(_) => "—".into(),
    };
    // Frameless: the title is the pane's first line (accent = focused), and
    // every remaining cell is content — no border rows/columns spent.
    f.render_widget(Block::default().style(th.panel()), area);
    let inner = Rect {
        x: area.x + 1,
        y: area.y,
        width: area.width.saturating_sub(1),
        height: area.height,
    };
    if let Pane::Deck(cols) = &app.pane {
        let title_style = if app.in_pane { th.focus() } else { th.title() };
        f.render_widget(
            Paragraph::new(Line::styled(title, title_style)).style(th.panel()),
            Rect { height: 1, ..inner },
        );
        let body = Rect {
            y: inner.y + 1,
            height: inner.height.saturating_sub(1),
            ..inner
        };
        // Show the rightmost columns that fit (≥26 cols each), like yazi;
        // earlier columns slide off the left, still reachable by popping.
        let max_cols = ((body.width / 27).max(1) as usize).min(cols.len());
        let start = cols.len() - max_cols;
        let visible = &cols[start..];
        let rects = Layout::horizontal(visible.iter().map(|_| Constraint::Fill(1)))
            .spacing(1)
            .split(body);
        for (i, (rect, col)) in rects.iter().zip(visible).enumerate() {
            let focused = start + i == cols.len() - 1;
            let mut lines: Vec<Line> = Vec::new();
            match col {
                DeckCol::List {
                    title, items, sel, ..
                } => {
                    lines.push(Line::styled(
                        format!("{title} ({})", items.len()),
                        if focused { th.focus() } else { th.header() },
                    ));
                    if items.is_empty() {
                        lines.push(Line::styled("(empty)", th.muted()));
                    }
                    for (j, (label, _)) in items.iter().enumerate() {
                        let here = focused && j == *sel;
                        let style = if here {
                            th.focus()
                        } else {
                            ratatui::style::Style::default()
                        };
                        lines.push(Line::styled(
                            format!("{}{label}", if here { "▸ " } else { "  " }),
                            style,
                        ));
                    }
                }
                DeckCol::Entity {
                    title,
                    props,
                    edges,
                    sel,
                    ..
                } => {
                    lines.push(Line::styled(
                        title.clone(),
                        if focused { th.focus() } else { th.header() },
                    ));
                    for (k, v) in props {
                        lines.push(Line::from(vec![
                            Span::styled(format!("{k} "), th.muted()),
                            Span::raw(v.clone()),
                        ]));
                    }
                    lines.push(Line::styled("RELATIONS", th.header()));
                    if edges.is_empty() {
                        lines.push(Line::styled("(none)", th.muted()));
                    }
                    for (j, (edge, target)) in edges.iter().enumerate() {
                        let here = focused && j == *sel;
                        let style = if here {
                            th.focus()
                        } else {
                            ratatui::style::Style::default()
                        };
                        lines.push(Line::styled(
                            format!("{}{edge} → {target}", if here { "▸ " } else { "  " }),
                            style,
                        ));
                    }
                }
            }
            f.render_widget(Paragraph::new(lines), *rect);
        }
        return;
    }

    if let Pane::Monitor(d) = &app.pane {
        let title_style = if app.in_pane { th.focus() } else { th.title() };
        f.render_widget(
            Paragraph::new(Line::styled(title, title_style)).style(th.panel()),
            Rect { height: 1, ..inner },
        );
        let body = Rect {
            y: inner.y + 1,
            height: inner.height.saturating_sub(1),
            ..inner
        };
        render_region(f, body, &monitor_layout(body.width), th, d, &app.ticks);
        return;
    }

    let mut lines: Vec<Line> = Vec::new();
    match &app.pane {
        Pane::Monitor(_) | Pane::Deck(_) => unreachable!("rendered above"),
        Pane::Sheet(sheet) => {
            for (i, l) in sheet.iter().enumerate() {
                lines.push(if i == 0 {
                    Line::styled(l.clone(), th.title())
                } else if l.chars().all(|c| c.is_uppercase() || c.is_whitespace()) && !l.is_empty()
                {
                    // Section headers (PROPERTIES, RELATIONS) get the quiet
                    // column-header treatment, distinct from the title.
                    Line::styled(l.clone(), th.header())
                } else {
                    Line::raw(l.clone())
                });
            }
        }
        Pane::Message(m) => lines.push(Line::styled(m.clone(), th.muted())),
        Pane::Records {
            list,
            sel,
            filter,
            filtering,
            ..
        } => {
            let visible = apply_filter(list, filter);
            if *filtering || !filter.is_empty() {
                lines.push(Line::styled(format!("/{filter}"), th.focus()));
            }
            // A quiet column-header row, the data-table idiom.
            lines.push(Line::from(vec![
                Span::styled(format!("  {:<24}", "NAME"), th.header()),
                Span::styled("ID", th.header()),
            ]));
            if visible.is_empty() {
                lines.push(Line::styled(
                    "no records yet — press n to create one".to_string(),
                    th.muted(),
                ));
            }
            for (i, (label, id)) in visible.iter().enumerate() {
                let focused = i == *sel && app.in_pane;
                let style = if focused {
                    th.focus()
                } else {
                    ratatui::style::Style::default()
                };
                lines.push(Line::from(vec![
                    Span::styled(if focused { "▸ " } else { "  " }.to_string(), style),
                    Span::styled(format!("{label:<24}"), style),
                    Span::styled(id.clone(), th.muted()),
                ]));
            }
        }
        Pane::Form(form) => {
            for (i, row) in form.rows.iter().enumerate() {
                let shown = match &row.editor {
                    Editor::Text(buf) => {
                        if i == form.focus && app.in_pane {
                            format!("{buf}▏")
                        } else {
                            buf.clone()
                        }
                    }
                    Editor::Bool(b) => {
                        if *b {
                            "[✓]".into()
                        } else {
                            "[ ]".into()
                        }
                    }
                    Editor::Choice { options, sel } => format!("◂ {} ▸", options[*sel]),
                    Editor::Picker { options, sel } => format!("◂ {} ▸", options[*sel].0),
                    Editor::ReadOnly(s) => s.clone(),
                };
                let focused = i == form.focus && app.in_pane;
                let style = if focused {
                    th.focus()
                } else {
                    ratatui::style::Style::default()
                };
                let req = if row.required { "*" } else { " " };
                lines.push(Line::from(vec![
                    Span::styled(format!("{req}{:<18} ", row.label), style),
                    Span::styled(
                        shown,
                        if matches!(row.editor, Editor::ReadOnly(_)) {
                            th.muted()
                        } else {
                            style
                        },
                    ),
                ]));
            }
            lines.push(Line::raw(""));
            let cancel = app.in_pane && form.focus == form.rows.len();
            let save = app.in_pane && form.focus == form.rows.len() + 1;
            lines.push(Line::from(vec![
                Span::styled(
                    if cancel { "[ Cancel ]" } else { "  Cancel  " }.to_string(),
                    if cancel { th.focus() } else { th.muted() },
                ),
                Span::raw("  "),
                Span::styled(
                    if save { "[  Save  ]" } else { "   Save   " }.to_string(),
                    if save { th.focus() } else { th.muted() },
                ),
            ]));
        }
        Pane::Relations { edges, sel, .. } => {
            for (i, edge) in edges.iter().enumerate() {
                let focused = i == *sel;
                let style = if focused {
                    th.focus()
                } else {
                    ratatui::style::Style::default()
                };
                let text = if let Some((options, psel)) = &edge.picker {
                    format!("{} → add: ◂ {} ▸ (Enter)", edge.edge, options[*psel].0)
                } else {
                    let items: Vec<String> = edge
                        .related
                        .iter()
                        .enumerate()
                        .map(|(j, (label, _))| {
                            if focused && j == edge.sel {
                                format!("[{label}]")
                            } else {
                                label.clone()
                            }
                        })
                        .collect();
                    format!(
                        "{} → {}  ({})",
                        edge.edge,
                        if items.is_empty() {
                            "—".into()
                        } else {
                            items.join(", ")
                        },
                        edge.target
                    )
                };
                lines.push(Line::styled(text, style));
            }
        }
    }
    let title_style = if app.in_pane { th.focus() } else { th.title() };
    lines.insert(0, Line::styled(title, title_style));
    f.render_widget(Paragraph::new(lines).style(th.panel()), inner);
}

fn render_help(app: &App, f: &mut Frame) {
    let th = &app.theme;
    let area = f.area();
    let w = area.width.clamp(20, 64);
    let h = (Keymap::help_lines().len() as u16 + 2).min(area.height.saturating_sub(2));
    let rect = Rect {
        x: area.width.saturating_sub(w) / 2,
        y: area.height.saturating_sub(h) / 2,
        width: w,
        height: h,
    };
    f.render_widget(Clear, rect);
    let block = Block::default()
        .title(" keys — any key closes ")
        .borders(Borders::ALL)
        .border_style(th.border(true));
    let lines: Vec<Line> = Keymap::help_lines().into_iter().map(Line::raw).collect();
    f.render_widget(Paragraph::new(lines).block(block), rect);
}

#[cfg(test)]
mod tests {
    use super::*;
    use quant::store::entity::{Cardinality, EntityKind, PropDef, RelationDef};
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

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
        assert_eq!(
            seen,
            vec!["MONITOR", "SETTINGS", "TYPES", "OBJECTS", "PLUGINS"]
        );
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

    fn test_app(pane: Pane, in_pane: bool) -> App {
        App {
            client: Client::resolve(Some("http://127.0.0.1:1")),
            truth: None,
            prev_nums: BTreeMap::new(),
            ticks: BTreeMap::new(),
            command: None,
            keymap: super::super::keymap::Keymap::default(),
            theme: Theme::dark(),
            nodes: build_nodes(&["ada".to_string()], &[], &[def()]),
            types: vec![def()],
            records: BTreeMap::new(),
            sel: 0,
            in_pane,
            pane,
            status: ("ready".into(), Severity::Info),
            dirty: false,
            pending_cancel: false,
            help: false,
            quit: false,
        }
    }

    fn draw(app: &App, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|f| render(app, f)).unwrap();
        let buf = terminal.backend().buffer().clone();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    /// A full frame renders every region: tree sections, records, hint bar
    /// (from the keymap tables), and the status line.
    #[test]
    fn a_frame_renders_tree_records_hints_and_status() {
        let app = test_app(
            Pane::Records {
                type_name: "trader".into(),
                list: vec![("Ada".into(), "entity:a1".into())],
                sel: 0,
                filter: String::new(),
                filtering: false,
                confirm_delete: false,
            },
            true,
        );
        let frame = draw(&app, 100, 24);
        assert!(frame.contains("SETTINGS"), "{frame}");
        assert!(frame.contains("PLUGINS"), "{frame}");
        assert!(frame.contains("Ada"), "{frame}");
        assert!(frame.contains("n new"), "hint bar from keymap: {frame}");
        assert!(frame.contains("ready"), "{frame}");
    }

    /// Responsive: below ~48 columns only ONE pane renders — content when the
    /// pane has focus, the tree otherwise — and short frames drop the hint bar.
    #[test]
    fn narrow_frames_collapse_to_a_single_pane() {
        let records = || Pane::Records {
            type_name: "trader".into(),
            list: vec![("Ada".into(), "entity:a1".into())],
            sel: 0,
            filter: String::new(),
            filtering: false,
            confirm_delete: false,
        };
        let focused = draw(&test_app(records(), true), 40, 20);
        assert!(focused.contains("Ada"), "{focused}");
        assert!(!focused.contains("SETTINGS"), "nav collapses: {focused}");
        let tree = draw(&test_app(records(), false), 40, 20);
        assert!(tree.contains("SETTINGS"), "{tree}");
        assert!(!tree.contains("entity:a1"), "main collapses: {tree}");
        let short = draw(&test_app(records(), true), 100, 8);
        assert!(
            !short.contains("ready"),
            "status row yields to content: {short}"
        );
        assert!(
            short.contains("n new"),
            "the Actions slot persists: {short}"
        );
    }

    /// The `?` overlay renders the generated help with transforms marked.
    #[test]
    fn the_help_overlay_marks_transforms() {
        let mut app = test_app(Pane::Message("hi".into()), false);
        app.help = true;
        let frame = draw(&app, 100, 30);
        assert!(frame.contains("⟳"), "{frame}");
    }

    /// Content-fit columns: exactly as wide as the longest cell, no padding.
    #[test]
    fn table_columns_fit_content_exactly() {
        let cols = [Col::new("NAME"), Col::num("RETURN")];
        let rows = vec![vec![
            (
                "band-strategy-1".to_string(),
                ratatui::style::Style::default(),
            ),
            ("+2.1%".to_string(), ratatui::style::Style::default()),
        ]];
        assert_eq!(fit_widths(&cols, &rows), vec![15, 6]);
        // The header pads to the same widths, single-space gutter.
        let lines = super::table(&Theme::dark(), &cols, rows);
        let header: String = lines[0].spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(header, "NAME            RETURN");
    }

    /// The MONITOR frame renders every section as compact rows.
    #[test]
    fn a_monitor_frame_renders_all_sections() {
        use serde_json::json;
        let data = MonitorData {
            account: Some(json!({
                "equity": "10412.50", "kill_switch": false,
                "allocated": "6200.00", "exposure": "3120.00"
            })),
            bots: vec![json!({
                "name": "band1", "instrument": "BTC-USD", "state": "RUNNING",
                "sleeve": "5000.00", "position": "0.0210", "last_target": 0.021
            })],
            brokers: vec![json!({
                "name": "paper", "kind": "paper", "connected": true,
                "paper": true, "credentialsResolved": true, "active": true
            })],
            flow: Some(vec![
                ("quant_orders_proposed".into(), 41),
                ("quant_orders_approved".into(), 38),
                ("quant_fills".into(), 36),
                ("quant_orders_rejected{code=\"RISK.MAX\"}".into(), 3),
            ]),
            runs: vec![json!({
                "id": "7f2a", "kind": "live", "symbol": "BTC-USD", "timeframe": "1m",
                "ending_equity": 10412.5, "total_return": 0.021
            })],
            alerts: vec![json!({"symbol": "BTC-USD", "op": "above", "price": 90000.0})],
        };
        let mut app = test_app(Pane::Monitor(data), false);
        app.truth = Some(Truth {
            equity: "10412.50".into(),
            kill_ok: true,
            paper: true,
        });
        let frame = draw(&app, 110, 34);
        for needle in [
            "ACCOUNT",
            "kill-switch",
            "BOTS (1)",
            "band1",
            "RUNNING",
            "BROKERS (1)",
            "● connected",
            "ORDER FLOW",
            "RISK.MAX",
            "ACTIVITY",
            "+2.10%",
            "ALERTS (1)",
            "BTC-USD above 90000",
            "PAPER · kill:ok · $10412.50",
        ] {
            assert!(frame.contains(needle), "missing {needle:?} in:\n{frame}");
        }
    }

    /// The search bar's matcher: prefix > contains > subsequence, tree-stable.
    #[test]
    fn command_matches_rank_prefix_contains_subsequence() {
        let nodes = build_nodes(&["ada".to_string()], &[], &[def()]);
        // "tra" prefixes the trader type/objects nodes.
        let m = command_matches(&nodes, "tra");
        assert!(!m.is_empty());
        assert!(matches!(nodes[m[0]], Node::Type(ref n) if n == "trader"));
        // Section names match too ("plug" → the plugin nodes).
        let m = command_matches(&nodes, "plug");
        assert!(matches!(nodes[m[0]], Node::Plugin(_)));
        // Subsequence still lands ("tdr" ⊆ "trader").
        assert!(!command_matches(&nodes, "tdr").is_empty());
        assert!(command_matches(&nodes, "").is_empty());
        assert!(command_matches(&nodes, "zzzzq").is_empty());
    }

    /// ':' opens the bar, typing narrows, Enter jumps, digits jump sections.
    /// (A real runtime because the jump reloads the pane; the unreachable
    /// test server just renders an error Message pane, which is fine here.)
    #[tokio::test(flavor = "multi_thread")]
    async fn search_and_number_keys_navigate() {
        use crossterm::event::{KeyEventKind, KeyEventState, KeyModifiers};
        let key = |code: KeyCode| KeyEvent {
            code,
            modifiers: KeyModifiers::NONE,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        };
        let mut app = test_app(Pane::Message("hi".into()), false);
        // ':' opens the search bar; typing + Enter jumps to the match.
        app.handle_key(key(KeyCode::Char(':')));
        assert!(app.command.is_some());
        for c in "trader".chars() {
            app.handle_key(key(KeyCode::Char(c)));
        }
        app.handle_key(key(KeyCode::Enter));
        assert!(app.command.is_none());
        assert!(matches!(app.nodes[app.sel], Node::Type(ref n) if n == "trader"));
        // '1' jumps to the first section (MONITOR).
        app.handle_key(key(KeyCode::Char('1')));
        assert!(matches!(app.nodes[app.sel], Node::Monitor));
        // Esc closes without moving.
        app.handle_key(key(KeyCode::Char(':')));
        app.handle_key(key(KeyCode::Esc));
        assert!(app.command.is_none());
    }

    /// F1 opens the help overlay in EVERY mode — including Form, where
    /// printable keys (like '?') are captured as text.
    #[test]
    fn f1_opens_help_everywhere() {
        use super::super::keymap::{Intent, Keymap, Mode};
        let km = Keymap::default();
        for mode in [
            Mode::Tree,
            Mode::Records,
            Mode::Form,
            Mode::Relations,
            Mode::Sheet,
            Mode::Deck,
        ] {
            use crossterm::event::{KeyEventKind, KeyEventState, KeyModifiers};
            let k = KeyEvent {
                code: KeyCode::F(1),
                modifiers: KeyModifiers::NONE,
                kind: KeyEventKind::Press,
                state: KeyEventState::NONE,
            };
            assert_eq!(km.lookup(mode, &k), Some(Intent::Help), "{mode:?}");
        }
    }

    /// The bottom bar renders Search left and the mode's Actions right;
    /// the menu tabs are numbered.
    #[test]
    fn the_bottom_bar_shows_search_and_actions() {
        let mut app = test_app(
            Pane::Records {
                type_name: "trader".into(),
                list: vec![("Ada".into(), "entity:a1".into())],
                sel: 0,
                filter: String::new(),
                filtering: false,
                confirm_delete: false,
            },
            true,
        );
        let frame = draw(&app, 110, 24);
        assert!(frame.contains("⌕"), "{frame}");
        assert!(frame.contains("1 MONITOR"), "numbered menu: {frame}");
        assert!(frame.contains("n new"), "actions right: {frame}");
        assert!(frame.contains("? help"), "{frame}");
        // Open the bar: the query + live preview render.
        app.command = Some(CmdBar {
            query: "trad".into(),
            sel: 0,
        });
        let frame = draw(&app, 110, 24);
        assert!(frame.contains("trad▏"), "{frame}");
        assert!(frame.contains("TYPES · trader"), "match preview: {frame}");
    }

    /// 't' opens the deck on the selected record; Esc at depth 1 exits back
    /// to the records pane; ↑↓ move; pop never underflows.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_deck_opens_pops_and_exits() {
        use crossterm::event::{KeyEventKind, KeyEventState, KeyModifiers};
        let key = |code: KeyCode| KeyEvent {
            code,
            modifiers: KeyModifiers::NONE,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        };
        let mut app = test_app(
            Pane::Records {
                type_name: "trader".into(),
                list: vec![
                    ("Ada".into(), "entity:a1".into()),
                    ("Grace".into(), "entity:g1".into()),
                ],
                sel: 1,
                filter: String::new(),
                filtering: false,
                confirm_delete: false,
            },
            true,
        );
        app.handle_key(key(KeyCode::Char('t')));
        let Pane::Deck(cols) = &app.pane else {
            panic!("t opens the deck");
        };
        assert_eq!(cols.len(), 1);
        assert!(
            matches!(&cols[0], DeckCol::List { sel: 1, .. }),
            "keeps the selection"
        );
        // ↑ moves within the focused column.
        app.handle_key(key(KeyCode::Up));
        let Pane::Deck(cols) = &app.pane else {
            panic!()
        };
        assert!(matches!(&cols[0], DeckCol::List { sel: 0, .. }));
        // Push against a dead server: status error, deck unchanged.
        app.handle_key(key(KeyCode::Enter));
        let Pane::Deck(cols) = &app.pane else {
            panic!()
        };
        assert_eq!(cols.len(), 1);
        assert_eq!(app.status.1 as u8, Severity::Error as u8);
        // Esc at depth 1 exits the deck entirely.
        app.handle_key(key(KeyCode::Esc));
        assert!(!matches!(app.pane, Pane::Deck(_)));
        assert!(!app.in_pane);
    }

    /// A deck frame renders columns side by side — detail + pushed list —
    /// with the rightmost column focused.
    #[test]
    fn a_deck_frame_renders_columns_side_by_side() {
        let deck = Pane::Deck(vec![
            DeckCol::List {
                title: "trader".into(),
                type_name: "trader".into(),
                items: vec![("Ada".into(), "entity:a1".into())],
                sel: 0,
            },
            DeckCol::Entity {
                title: "Ada".into(),
                id: "entity:a1".into(),
                props: vec![
                    ("name".into(), "Ada".into()),
                    ("tier".into(), "gold".into()),
                ],
                edges: vec![("mentors".into(), "trader".into())],
                sel: 0,
            },
            DeckCol::List {
                title: "mentors → trader".into(),
                type_name: "trader".into(),
                items: vec![("Grace".into(), "entity:g1".into())],
                sel: 0,
            },
        ]);
        let app = test_app(deck, true);
        let frame = draw(&app, 120, 26);
        assert!(
            frame.contains("traverse ▸ trader ▸ Ada ▸ mentors → trader"),
            "{frame}"
        );
        assert!(frame.contains("tier gold"), "{frame}");
        assert!(frame.contains("mentors → trader"), "{frame}");
        assert!(
            frame.contains("▸ Grace"),
            "rightmost column focused: {frame}"
        );
        assert!(frame.contains("DECK depth 3"), "{frame}");
        // Deck keys are pure navigation — the Actions slot offers only help.
        assert!(frame.contains("? help"), "{frame}");
    }

    /// Live numbers carry direction: up=1, down=-1, hold/new=0.
    #[test]
    fn tick_direction_tracks_value_changes() {
        assert_eq!(tick_of(None, 5.0), 0, "first sighting is neutral");
        assert_eq!(tick_of(Some(&4.0), 5.0), 1);
        assert_eq!(tick_of(Some(&6.0), 5.0), -1);
        assert_eq!(tick_of(Some(&5.0), 5.0), 0);
        use serde_json::json;
        let d = MonitorData {
            account: Some(json!({"equity": "101.5"})),
            bots: vec![json!({"name": "b1", "position": "2.0", "last_target": 3.0})],
            brokers: vec![],
            flow: Some(vec![("quant_fills".into(), 7)]),
            runs: vec![],
            alerts: vec![],
        };
        let nums = monitor_nums(&d);
        assert_eq!(nums["equity"], 101.5);
        assert_eq!(nums["bot.b1.position"], 2.0);
        assert_eq!(nums["bot.b1.target"], 3.0);
        assert_eq!(nums["flow.fills"], 7.0);
    }
}
