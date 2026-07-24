//! The console app: state, the intent router, and immediate-mode rendering.
//!
//! Every frame is re-rendered from state (ratatui); every key resolves through
//! the [`Keymap`] to an [`Intent`]; navigation intents move the cursor, and
//! transform intents materialize into a [`GraphOp`] the client applies — the
//! architecture the design rule demands: *navigation is pure; keys apply
//! graph transformations*.

use std::collections::BTreeMap;

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph};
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

/// The main panel's content — all generated from schema/data.
pub(crate) enum Pane {
    Monitor(MonitorData),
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

pub(crate) struct App {
    pub client: Client,
    pub truth: Option<Truth>,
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
            _ => self.route(intent),
        }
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

/// The MONITOR dashboard: every section a compact live table, every panel fed
/// by the route named in the design doc (account/bots/brokers/metrics/runs/alerts).
fn monitor_lines<'a>(th: &Theme, d: &MonitorData) -> Vec<Line<'a>> {
    let plain = ratatui::style::Style::default();
    let sstr = |v: &Value, k: &str| v[k].as_str().unwrap_or("—").to_string();
    let mut lines = Vec::new();

    // ACCOUNT — one line of the numbers that matter.
    lines.push(Line::styled("ACCOUNT", th.header()));
    match &d.account {
        Some(a) => lines.push(Line::from(vec![
            Span::styled("equity ", th.muted()),
            Span::styled(sstr(a, "equity"), th.title()),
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

    // BOTS — the fleet, one row each.
    const BOTS: &[Col] = &[
        Col::new("NAME"),
        Col::new("INSTRUMENT"),
        Col::new("STATE"),
        Col::num("SLEEVE"),
        Col::num("POSITION"),
        Col::num("TARGET"),
    ];
    lines.push(Line::raw(""));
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
                    (sstr(b, "position"), plain),
                    (
                        format!("{:.4}", b["last_target"].as_f64().unwrap_or(0.0)),
                        plain,
                    ),
                ]
            })
            .collect();
        lines.extend(table(th, BOTS, rows));
    }

    // BROKERS — connectivity and readiness at a glance.
    const BROKERS: &[Col] = &[
        Col::new("NAME"),
        Col::new("KIND"),
        Col::new("LINK"),
        Col::new("MODE"),
        Col::new("CREDS"),
        Col::new("ACTIVE"),
    ];
    lines.push(Line::raw(""));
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
                    (sstr(b, "kind"), th.muted()),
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
                    (
                        if b["active"].as_bool().unwrap_or(false) {
                            "yes".into()
                        } else {
                            String::new()
                        },
                        plain,
                    ),
                ]
            })
            .collect();
        lines.extend(table(th, BROKERS, rows));
    }

    // ORDER FLOW — the risk gate's counters from /metrics.
    lines.push(Line::raw(""));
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
                Span::raw(total("fills").to_string()),
                Span::styled("  rejected ", th.muted()),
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

    // ACTIVITY — recent runs + armed alerts.
    const RUNS: &[Col] = &[
        Col::new("RUN"),
        Col::new("KIND"),
        Col::new("SYMBOL"),
        Col::new("TF"),
        Col::num("EQUITY"),
        Col::num("RETURN"),
    ];
    lines.push(Line::raw(""));
    lines.push(Line::styled(
        format!(
            "ACTIVITY ({} runs · {} alerts)",
            d.runs.len(),
            d.alerts.len()
        ),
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
                    (sstr(r, "timeframe"), th.muted()),
                    (
                        format!("{:.2}", r["ending_equity"].as_f64().unwrap_or(0.0)),
                        plain,
                    ),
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
    for a in &d.alerts {
        lines.push(Line::styled(
            format!(
                "alert: {} {} {}",
                sstr(a, "symbol"),
                sstr(a, "op"),
                a["price"].as_f64().unwrap_or(0.0)
            ),
            th.status(Severity::Warn),
        ));
    }
    lines
}

// --- pure view helpers ----------------------------------------------------------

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

    // Responsive vertical chrome: on very short terminals the hint bar yields
    // its row to content (the `?` overlay still has everything).
    let show_hints = f.area().height >= 10;
    let [header, body, hints, status] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Fill(1),
        Constraint::Length(u16::from(show_hints)),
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

    // Hint bar: generated from the active keymap table.
    if show_hints {
        f.render_widget(
            Paragraph::new(Keymap::hints(app.mode())).style(th.muted()),
            hints,
        );
    }
    // Status bar: the message left; the mode + list position right — the
    // constant "where am I" readout.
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
        };
        match &app.pane {
            Pane::Monitor(_) => "MONITOR ".to_string(),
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
        for section in ["MONITOR", "SETTINGS", "TYPES", "OBJECTS", "PLUGINS"] {
            spans.push(Span::raw("  "));
            spans.push(Span::styled(
                format!(" {section} "),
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
    let mut lines: Vec<Line> = Vec::new();
    match &app.pane {
        Pane::Monitor(d) => lines = monitor_lines(th, d),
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
        .border_type(BorderType::Rounded)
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
        assert!(!short.contains("n new"), "hint bar yields its row: {short}");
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
            "alert: BTC-USD above 90000",
            "PAPER · kill:ok · $10412.50",
        ] {
            assert!(frame.contains(needle), "missing {needle:?} in:\n{frame}");
        }
    }
}
