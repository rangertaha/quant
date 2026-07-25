//! The tiling console app (build stage 3d) — owns the Tile tree and turns key
//! events into tree mutations, then renders. Pure logic here (dispatch +
//! render); the async fetch layer and the live event loop wrap it in a later
//! step. The current `quant console` is unchanged until the final cutover.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use crossterm::event::{self, Event, KeyEvent, KeyEventKind};
use ratatui::layout::{Constraint, Layout};
use ratatui::text::Line;
use ratatui::widgets::Paragraph;
use ratatui::Frame;

use super::data::Client;
use super::fetch::{visible_routes, Fetcher};
use super::persist;
use super::render::render_tree;
use super::theme::{Severity, Theme};
use super::tile::{Dir, SplitLayout, Tile, WidgetSpec};
use super::trie::{Chord, Keymap, Pending, Resolve};
use super::widget::{self, Snapshot};
use quant::core::Result;

/// The layout file: `<config>/console/tree.json`.
/// The layout file for a `profile`: `<config>/console/tree.json` for the default
/// (unnamed) profile, or `<config>/console/profiles/<name>/tree.json` for a
/// named one. Keybindings, theme, and widget scripts stay shared at the console
/// root — only the layout (and its single-instance lock) is per-profile, so
/// several consoles can run at once, one per profile.
fn layout_path(profile: Option<&str>) -> PathBuf {
    let base = quant::paths::config_dir().join("console");
    match profile {
        None => base.join("tree.json"),
        Some(name) => base
            .join("profiles")
            .join(sanitize_profile(name))
            .join("tree.json"),
    }
}

/// The layout a fresh profile opens with — a sample workspace so a new console
/// (or `--profile <new>`) has something to look at and test against instead of a
/// blank screen. Three tabs of built-in monitors.
fn default_layout() -> Tile {
    use SplitLayout::{Cols, Rows, Tabbed};
    Tile::split(
        Tabbed,
        vec![
            Tile::split(
                Cols,
                vec![
                    Tile::leaf("account"),
                    Tile::split(Rows, vec![Tile::leaf("bots"), Tile::leaf("brokers")]),
                ],
            )
            .named("monitor"),
            Tile::split(
                Cols,
                vec![
                    Tile::leaf("runs"),
                    Tile::split(Rows, vec![Tile::leaf("flow"), Tile::leaf("alerts")]),
                ],
            )
            .named("activity"),
            Tile::leaf("notices").named("notices"),
        ],
    )
}

/// Reduce a profile name to a single safe path segment; empty → `default`.
fn sanitize_profile(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let s = s.trim_matches('_').to_string();
    if s.is_empty() {
        "default".to_string()
    } else {
        s
    }
}

/// Turn a picker choice into a widget spec. `records:<type>` becomes a records
/// widget configured for that entity type; anything else is a plain kind.
/// The record options for a reference field: "— none —" plus one entry per
/// record of `target` currently in the snapshot, `(id, label)`.
fn ref_options(snap: &Snapshot, target: &str) -> Vec<(String, String)> {
    let mut opts = vec![(String::new(), "— none —".to_string())];
    if let Some(entities) = snap
        .get(&format!("/entity/of/{target}"))
        .and_then(|v| v.get("entities"))
        .and_then(|v| v.as_array())
    {
        for e in entities {
            if let Some(id) = e.get("id").and_then(|v| v.as_str()) {
                opts.push((id.to_string(), widget::entity_label(e)));
            }
        }
    }
    opts
}

/// A one-line summary of an entity props object for a confirm prompt.
fn compact_props(props: &serde_json::Value) -> String {
    match props.as_object() {
        Some(o) if !o.is_empty() => o
            .iter()
            .map(|(k, v)| {
                let val = match v {
                    serde_json::Value::String(s) => s.clone(),
                    other => other.to_string(),
                };
                format!("{k}={val}")
            })
            .collect::<Vec<_>>()
            .join("   "),
        _ => "(no properties)".to_string(),
    }
}

/// Does the rect contain the cell at `(col, row)`?
fn rect_contains(r: ratatui::layout::Rect, col: u16, row: u16) -> bool {
    col >= r.x && col < r.right() && row >= r.y && row < r.bottom()
}

/// Map an alert severity (`low`/`mid`/`high`/`critical`) to a status tone.
fn alert_severity(sev: &str) -> Severity {
    match sev.to_ascii_lowercase().as_str() {
        "low" => Severity::Info,
        "mid" => Severity::Warn,
        "high" | "critical" => Severity::Error,
        _ => Severity::Info,
    }
}

fn spec_from_pick(pick: &str) -> WidgetSpec {
    for kind in ["table", "records"] {
        if let Some(type_name) = pick.strip_prefix(&format!("{kind}:")) {
            let mut spec = WidgetSpec::new(kind);
            spec.config
                .insert("type".into(), serde_json::Value::String(type_name.into()));
            return spec;
        }
    }
    WidgetSpec::new(pick)
}

/// How long the input poll waits before an idle tick.
const POLL: Duration = Duration::from_millis(200);
/// Two clicks on the same row within this window count as a double-click.
const DOUBLE_CLICK: Duration = Duration::from_millis(400);
/// How often visible widgets are re-fetched.
const REFRESH: Duration = Duration::from_secs(3);
/// No successful fetch within this long → the truth is stale (server not
/// responding). Safety truth going quiet must be visible.
const STALE: Duration = Duration::from_secs(9);
/// While unreachable, how often to re-resolve the client (a restarted server
/// republishes a fresh session token) and re-fetch.
const RECONNECT: Duration = Duration::from_secs(5);
/// Startup grace before "no data yet" reads as unreachable rather than
/// connecting.
const GRACE: Duration = Duration::from_secs(4);
/// Safety data is fetched ALWAYS, regardless of which widgets are placed
/// (tiling.md §10 — safety visibility is not optional).
const SAFETY_ROUTES: [&str; 3] = ["/account", "/brokers", "/entity/types"];

/// Server reachability, for the safety indicator.
#[derive(Clone, Copy, PartialEq)]
enum Reach {
    Connecting,
    Ok,
    Stale,
    Unreachable,
}

/// The minimum safety signal — derived from /account + /brokers, never
/// optional, never pausable.
struct Safety {
    reach: Reach,
    kill_ok: bool,
    live: bool,
}

/// What a pending pick will do once a widget kind is chosen.
#[derive(Clone, Copy)]
enum Place {
    Add,
    SplitRows,
    SplitCols,
}

/// One thing the find palette can take you to.
#[derive(Debug, Clone, PartialEq, Eq)]
enum FindItem {
    /// An open pane — selecting it moves focus there.
    Pane { id: u64, label: String },
    /// A placeable widget kind — selecting it adds one.
    Widget { kind: String },
}

impl FindItem {
    /// What is matched against, and shown.
    fn label(&self) -> &str {
        match self {
            FindItem::Pane { label, .. } => label,
            FindItem::Widget { kind } => kind,
        }
    }

    /// A one-word category, so a list mixing panes and widgets is readable.
    fn kind_str(&self) -> &'static str {
        match self {
            FindItem::Pane { .. } => "pane",
            FindItem::Widget { .. } => "widget",
        }
    }
}

/// The find palette's state.
struct Find {
    query: String,
    /// Index into the FILTERED list, not the full one — the selection follows
    /// what is on screen, which is the only thing the operator can see.
    sel: usize,
}

/// The `Ctrl-w n` widget picker (modal): choose a kind to place.
struct Picker {
    items: Vec<String>,
    sel: usize,
    place: Place,
}

/// A yes/no confirm modal — currently a script's gated entity write. `on_yes`
/// is the request applied if the operator approves.
struct Confirm {
    message: String,
    on_yes: super::widget::Request,
}

/// One editable field, its widget decided by the schema property type.
enum FieldInput {
    Text(String),
    Bool(bool),
    Choice {
        options: Vec<String>,
        sel: usize,
    },
    /// A pointer to another entity: pick a record of `target` by its label; the
    /// stored value is the chosen record's id. Option 0 is always "— none —".
    Ref {
        target: String,
        options: Vec<(String, String)>,
        sel: usize,
    },
}

struct Field {
    key: String,
    label: String,
    required: bool,
    input: FieldInput,
    /// Display-only (a secret shown by name) — skipped on collect.
    readonly: bool,
}

/// What a form saves to.
enum FormTarget {
    Entity {
        type_name: String,
        /// None = create; Some = edit that record.
        record_id: Option<String>,
    },
    Plugin {
        name: String,
    },
}

/// A schema-generated create/edit form (modal, transient — never persisted).
struct Form {
    target: FormTarget,
    fields: Vec<Field>,
    /// 0..fields = a field; fields.len() = the Save action.
    focus: usize,
    error: Option<String>,
}

impl Form {
    /// A text/bool/enum field from a schema property description. `kind` is the
    /// property/field type name; `options` is used for Enum.
    fn field_from(
        key: String,
        label: String,
        required: bool,
        kind: &str,
        options: Vec<String>,
        cur: Option<&serde_json::Value>,
    ) -> Field {
        let input = match kind {
            "Bool" | "boolean" => FieldInput::Bool(cur.and_then(|v| v.as_bool()).unwrap_or(false)),
            "Enum" | "enum" => {
                let sel = cur
                    .and_then(|v| v.as_str())
                    .and_then(|s| options.iter().position(|o| o == s))
                    .unwrap_or(0);
                FieldInput::Choice { options, sel }
            }
            _ => FieldInput::Text(
                cur.map(|v| {
                    v.as_str()
                        .map(String::from)
                        .unwrap_or_else(|| v.to_string())
                })
                .unwrap_or_default(),
            ),
        };
        Field {
            key,
            label,
            required,
            input,
            readonly: false,
        }
    }

    /// Build from an entity type's schema, seeding values from `current` props.
    fn build(
        snap: &Snapshot,
        type_name: &str,
        record_id: Option<String>,
        current: &serde_json::Map<String, serde_json::Value>,
    ) -> Form {
        let props = snap
            .get("/entity/types")
            .and_then(|v| v.get("types"))
            .and_then(|v| v.as_array())
            .and_then(|ts| {
                ts.iter()
                    .find(|t| t.get("name").and_then(|n| n.as_str()) == Some(type_name))
            })
            .and_then(|t| t.get("properties"))
            .and_then(|p| p.as_array())
            .cloned()
            .unwrap_or_default();
        let fields = props
            .iter()
            .map(|p| {
                let key = p
                    .get("key")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let label = p
                    .get("label")
                    .and_then(|v| v.as_str())
                    .unwrap_or(&key)
                    .to_string();
                let required = p.get("required").and_then(|v| v.as_bool()).unwrap_or(false);
                let kind = p
                    .get("type")
                    .and_then(|t| t.get("kind"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("Text");
                // A reference property is a relation picker over the target
                // type's records; its value is the chosen record's id.
                if kind.eq_ignore_ascii_case("reference") {
                    let target = p
                        .get("type")
                        .and_then(|t| t.get("target"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let options = ref_options(snap, &target);
                    let cur = current.get(&key).and_then(|v| v.as_str());
                    let sel = cur
                        .and_then(|id| options.iter().position(|(oid, _)| oid == id))
                        .unwrap_or(0);
                    return Field {
                        key,
                        label,
                        required,
                        input: FieldInput::Ref {
                            target,
                            options,
                            sel,
                        },
                        readonly: false,
                    };
                }
                let options = p
                    .get("type")
                    .and_then(|t| t.get("options"))
                    .and_then(|o| o.as_array())
                    .map(|a| {
                        a.iter()
                            .filter_map(|v| v.as_str().map(String::from))
                            .collect()
                    })
                    .unwrap_or_default();
                Form::field_from(
                    key.clone(),
                    label,
                    required,
                    kind,
                    options,
                    current.get(&key),
                )
            })
            .collect();
        Form {
            target: FormTarget::Entity {
                type_name: type_name.to_string(),
                record_id,
            },
            fields,
            focus: 0,
            error: None,
        }
    }

    /// Build a plugin-config form from its descriptor + effective override. The
    /// first field is the synthetic `enabled` toggle; secret fields are shown
    /// read-only by their ref name (never their value).
    fn build_plugin(name: &str, descriptor: &serde_json::Value, over: &serde_json::Value) -> Form {
        let cfg = over.get("config").cloned().unwrap_or_default();
        let enabled = over
            .get("enabled")
            .or_else(|| descriptor.get("enabled"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let mut fields = vec![Field {
            key: "enabled".into(),
            label: "enabled".into(),
            required: false,
            input: FieldInput::Bool(enabled),
            readonly: false,
        }];
        if let Some(specs) = descriptor.get("fields").and_then(|v| v.as_array()) {
            for spec in specs {
                let key = spec
                    .get("key")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let ty = spec
                    .get("type")
                    .and_then(|v| v.as_str())
                    .unwrap_or("string");
                let required = spec
                    .get("required")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                if ty == "secret" {
                    let refname = spec.get("secretRef").and_then(|v| v.as_str());
                    let shown = match refname {
                        Some(r) => format!("(secret: {r})"),
                        None => "(secret unset)".into(),
                    };
                    fields.push(Field {
                        key: key.clone(),
                        label: key,
                        required,
                        input: FieldInput::Text(shown),
                        readonly: true,
                    });
                    continue;
                }
                let options = spec
                    .get("options")
                    .and_then(|o| o.as_array())
                    .map(|a| {
                        a.iter()
                            .filter_map(|v| v.as_str().map(String::from))
                            .collect()
                    })
                    .unwrap_or_default();
                let cur = cfg
                    .get(&key)
                    .or_else(|| spec.get("value"))
                    .or_else(|| spec.get("default"));
                fields.push(Form::field_from(
                    key.clone(),
                    key,
                    required,
                    ty,
                    options,
                    cur,
                ));
            }
        }
        Form {
            target: FormTarget::Plugin {
                name: name.to_string(),
            },
            fields,
            focus: 0,
            error: None,
        }
    }

    /// Collect the editable fields into a props object, or an error message.
    fn collect(&self) -> std::result::Result<serde_json::Value, String> {
        let mut obj = serde_json::Map::new();
        for f in &self.fields {
            if f.readonly {
                continue;
            }
            match &f.input {
                FieldInput::Text(t) => {
                    let t = t.trim();
                    if t.is_empty() {
                        if f.required {
                            return Err(format!("'{}' is required", f.key));
                        }
                    } else {
                        obj.insert(f.key.clone(), serde_json::Value::String(t.to_string()));
                    }
                }
                FieldInput::Bool(b) => {
                    obj.insert(f.key.clone(), serde_json::Value::Bool(*b));
                }
                FieldInput::Choice { options, sel } => {
                    if let Some(o) = options.get(*sel) {
                        obj.insert(f.key.clone(), serde_json::Value::String(o.clone()));
                    }
                }
                FieldInput::Ref { options, sel, .. } => {
                    match options.get(*sel).map(|(id, _)| id.as_str()) {
                        Some(id) if !id.is_empty() => {
                            obj.insert(f.key.clone(), serde_json::Value::String(id.to_string()));
                        }
                        // "— none —" selected: required references are rejected.
                        _ if f.required => return Err(format!("'{}' is required", f.key)),
                        _ => {}
                    }
                }
            }
        }
        Ok(serde_json::Value::Object(obj))
    }

    /// The entity types this form's reference fields point at (so the app can
    /// fetch their records to populate the pickers).
    fn ref_targets(&self) -> Vec<String> {
        self.fields
            .iter()
            .filter_map(|f| match &f.input {
                FieldInput::Ref { target, .. } if !target.is_empty() => Some(target.clone()),
                _ => None,
            })
            .collect()
    }
}

/// One relation edge and the records currently linked on it.
struct EdgeRow {
    edge: String,
    target_type: String,
    related: Vec<(String, String)>,
}

/// The relations view for a record (modal): its edges, their linked records,
/// with link (`a`) and unlink (`x`).
struct RelationsView {
    record_id: String,
    record_label: String,
    edges: Vec<EdgeRow>,
    edge_sel: usize,
    rel_sel: usize,
    /// The link sub-picker: candidate target records + selection.
    picker: Option<(Vec<(String, String)>, usize)>,
}

/// The console application state.
pub struct App {
    pub tree: Tile,
    pub keymap: Keymap,
    pub pending: Pending,
    pub theme: Theme,
    pub snapshot: Snapshot,
    pub status: (String, Severity),
    pub help: bool,
    pub dirty: bool,
    pub quit: bool,
    /// Layout edits don't persist in read-only mode (another console owns the
    /// file, or the file is newer than this build).
    pub read_only: bool,
    /// The current key mode (i3/neovim-style): `normal`, `resize`, or any mode
    /// the operator's keybindings define. Resolves which binding table answers.
    mode: String,
    /// The modal widget picker, when open.
    picker: Option<Picker>,
    /// The modal create/edit form, when open.
    form: Option<Form>,
    /// The modal relations view, when open.
    relations: Option<RelationsView>,
    /// A modal yes/no confirm (a script's gated write), when open.
    confirm: Option<Confirm>,
    /// Which tab the widget config modal shows. Kept on the App (not the grid)
    /// because it is pure presentation — switching tabs must never touch what
    /// would be saved.
    config_tab: super::config_modal::Tab,
    /// Where the widget config editor is drawn. Inline by default — config
    /// belongs where the thing being configured is — and floated on demand
    /// (`E`) when the pane is too cramped to work in.
    config_host: super::config_modal::Host,
    /// When the key overlay was opened, for the slide-up. `None` while closed.
    /// Kept as an instant rather than a row count so the animation is
    /// wall-clock paced and looks the same however fast events arrive.
    keys_since: Option<Instant>,
    /// The find palette, when open: a live query over the tile tree and the
    /// widget catalog, shown in the same sliding drawer as the key overlay.
    find: Option<Find>,
    /// How long a panel takes to slide in, from `console/settings.json`.
    /// Zero disables the animation — a setting, not a hard-coded taste.
    slide_ms: u128,
    /// How much of the space above the input bar the key overlay may occupy.
    keys_height_pct: u16,
    /// Script writes raised while a confirm is already open — shown one at a
    /// time (never overwriting the confirm the operator is deciding on, never
    /// silently dropped) as each is resolved. Bounded to shed a runaway.
    confirm_queue: std::collections::VecDeque<Confirm>,
    /// Per-leaf widget instances (cursor state survives refresh).
    store: super::widget::Store,
    /// Effect requests a widget's `on_key` emitted, for the run loop to run.
    effects: Vec<super::widget::Request>,
    /// When the app started (staleness grace) and the last successful fetch.
    started: Instant,
    pub last_ok: Option<Instant>,
    /// The `:` command line buffer while open (leader typed, text after it).
    cmdline: Option<String>,
    /// Directory the scripted (`.rhai`) widget plugins load from.
    widgets_dir: PathBuf,
    /// The trust ledger gating which scripts may load.
    trust: super::script::Trust,
    /// The loaded, trusted scripted widgets (kind `script:<name>`).
    scripts: super::script::Registry,
    /// The layout file this console reads/writes (per profile).
    layout_path: PathBuf,
    /// Clickable root-tab hitboxes from the last render: `(x0, x1, y, index)`.
    tab_hits: Vec<(u16, u16, u16, usize)>,
    /// Where the CONFIG MODAL's tabs were last drawn, so they can be clicked.
    /// Refreshed every frame — a stale hit map after a resize would send clicks
    /// to the wrong tab.
    config_tab_hits: Vec<super::config_modal::TabHit>,
    /// Clickable leaf hitboxes (box + content area + id) from the last render.
    leaf_hits: Vec<super::render::LeafHit>,
    /// The previous content click `(leaf, dy, when)`, for double-click detection.
    last_click: Option<(u64, u16, Instant)>,
    /// Alerts this console has fired from grid rules, newest first (bounded).
    /// Mirrored into the snapshot as `/console/alerts` for the Notices widget.
    alert_log: std::collections::VecDeque<serde_json::Value>,
    /// Monotonic id for fired alerts (a stable row key for the Notices grid).
    alert_seq: u64,
}

/// Cap on the console's fired-alert log (bounds memory; newest are kept).
const ALERT_LOG_CAP: usize = 200;

/// Cap on queued script-write confirms — a runaway listener can't grow the
/// queue without bound; beyond this, the newest is dropped (with a log).
const CONFIRM_QUEUE_CAP: usize = 32;

impl App {
    pub fn new(tree: Tile) -> App {
        App {
            tree,
            keymap: Keymap::default(),
            pending: Pending::default(),
            theme: Theme::dark(),
            snapshot: Snapshot::default(),
            status: ("Ctrl-w n add · : search · F1 help".into(), Severity::Info),
            help: false,
            dirty: true,
            quit: false,
            read_only: false,
            mode: "normal".into(),
            picker: None,
            form: None,
            relations: None,
            confirm: None,
            confirm_queue: std::collections::VecDeque::new(),
            config_tab: super::config_modal::Tab::default(),
            config_host: super::config_modal::Host::Inline,
            keys_since: None,
            find: None,
            slide_ms: super::ui::SLIDE_MS,
            keys_height_pct: 75,
            store: super::widget::Store::new(),
            effects: Vec::new(),
            started: Instant::now(),
            last_ok: None,
            cmdline: None,
            widgets_dir: quant::paths::config_dir().join("console").join("widgets"),
            trust: super::script::Trust::default(),
            scripts: super::script::Registry::empty(),
            layout_path: layout_path(None),
            tab_hits: Vec::new(),
            config_tab_hits: Vec::new(),
            leaf_hits: Vec::new(),
            last_click: None,
            alert_log: std::collections::VecDeque::new(),
            alert_seq: 0,
        }
    }

    /// Poll every widget for self-raised effects (grid alert rules). Disjoint
    /// borrows: the store (mut) and the snapshot (read).
    /// The shortest cadence any VISIBLE widget asked for, or `None` when none
    /// animates — in which case the loop does no extra work at all.
    fn tick_due(&self) -> Option<std::time::Duration> {
        self.store.values().filter_map(|w| w.tick_interval()).min()
    }

    /// Advance every self-updating widget and mark the frame dirty.
    fn tick_widgets(&mut self) {
        for w in self.store.values_mut() {
            if w.tick_interval().is_some() {
                w.on_tick();
            }
        }
        self.dirty = true;
    }

    fn poll_widgets(&mut self) -> Vec<super::widget::Request> {
        // Keep each widget's leaf id with its requests: `SetConfig` carries no
        // id, and the store key is the only place it exists. Without this a
        // poll-raised reshape (a listener's `on_alert`/`on_cursor` hiding a
        // column) applied to the live grid but was dropped by `run_effect`, so
        // it silently vanished on restart. Collected first so the snapshot
        // borrow ends before the tree is written.
        let snap = &self.snapshot;
        let raised: Vec<(u64, Vec<super::widget::Request>)> = self
            .store
            .iter_mut()
            .map(|(id, w)| (*id, w.poll(snap)))
            .collect();
        let mut out = Vec::new();
        for (id, reqs) in raised {
            for req in reqs {
                match req {
                    super::widget::Request::SetConfig { config } => {
                        self.set_leaf_config(id, &config)
                    }
                    other => out.push(other),
                }
            }
        }
        out
    }

    /// Record a fired alert: prepend to the log (bounded), mirror it into the
    /// snapshot for the Notices widget, and flash the status line.
    fn push_alert(&mut self, source: &str, severity: &str, message: &str) {
        self.alert_seq += 1;
        self.alert_log.push_front(serde_json::json!({
            "seq": self.alert_seq.to_string(),
            "severity": severity,
            "source": source,
            "message": message,
        }));
        while self.alert_log.len() > ALERT_LOG_CAP {
            self.alert_log.pop_back();
        }
        let mirror: Vec<serde_json::Value> = self.alert_log.iter().cloned().collect();
        self.snapshot
            .insert("/console/alerts", serde_json::json!({ "alerts": mirror }));
        self.status = (
            format!("⚑ {severity}: {source} — {message}"),
            alert_severity(severity),
        );
        self.dirty = true;
    }

    /// Reload the scripted-widget registry from disk under the current trust
    /// ledger (after a `:widgets trust`/`reload`).
    fn reload_scripts(&mut self) {
        self.scripts = super::script::Registry::load(&self.widgets_dir, &self.trust);
        self.dirty = true;
    }

    /// Build/drop widget instances so the store mirrors the tree's leaves.
    fn sync_store(&mut self) {
        let mut live = std::collections::HashSet::new();
        let mut leaves = Vec::new();
        fn walk(
            t: &Tile,
            out: &mut Vec<(
                u64,
                String,
                std::collections::BTreeMap<String, serde_json::Value>,
            )>,
        ) {
            match t {
                Tile::Leaf { id, widget, .. } => {
                    out.push((*id, widget.kind.clone(), widget.config.clone()));
                }
                Tile::Split { children, .. } => children.iter().for_each(|c| walk(c, out)),
            }
        }
        walk(&self.tree, &mut leaves);
        // Disjoint field borrows: the registry (read) and the store (mutated).
        let scripts = &self.scripts;
        for (id, kind, config) in leaves {
            live.insert(id);
            if let std::collections::hash_map::Entry::Vacant(e) = self.store.entry(id) {
                let built = match kind.strip_prefix("script:") {
                    Some(name) => scripts.build(name),
                    None => super::widget::build(&kind, &config),
                };
                if let Some(w) = built {
                    e.insert(w);
                }
            }
        }
        self.store.retain(|id, _| live.contains(id));
        // Attach listener scripts (config `script`) — cheap no-op for widgets
        // without one; re-run each sync so `:widgets reload` takes effect.
        let scripts = &self.scripts;
        for w in self.store.values_mut() {
            w.attach_scripts(scripts);
        }
    }

    /// Mirror the focused widget's selected record into the snapshot as
    /// `/console/selection`, so a Detail pane can follow it (in-instance
    /// master-detail). Widgets without a selection leave the last one in place.
    fn update_selection(&mut self) {
        let sel = self
            .tree
            .focused_leaf()
            .map(Tile::id)
            .and_then(|id| self.store.get(&id))
            .and_then(|w| w.selection(&self.snapshot));
        if let Some(v) = sel {
            self.snapshot.insert("/console/selection", v);
        }
    }

    /// Effect requests to run since the last check (the run loop drains these).
    pub fn take_effects(&mut self) -> Vec<super::widget::Request> {
        std::mem::take(&mut self.effects)
    }

    /// Derive the minimum safety signal from the snapshot + reachability.
    fn safety(&self) -> Safety {
        let acct = self.snapshot.get("/account");
        let reach = match acct {
            Some(_) => match self.last_ok {
                Some(t) if t.elapsed() > STALE => Reach::Stale,
                _ => Reach::Ok,
            },
            None => {
                if self.started.elapsed() < GRACE {
                    Reach::Connecting
                } else {
                    Reach::Unreachable
                }
            }
        };
        let kill_ok = match acct {
            Some(a) => !a
                .get("kill_switch")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            None => true,
        };
        let live = self
            .snapshot
            .get("/brokers")
            .and_then(|v| v.get("brokers"))
            .and_then(|v| v.as_array())
            .map(|bs| {
                bs.iter().any(|b| {
                    b.get("connected")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false)
                        && !b.get("paper").and_then(|v| v.as_bool()).unwrap_or(true)
                })
            })
            .unwrap_or(false);
        Safety {
            reach,
            kill_ok,
            live,
        }
    }

    /// Route one key: an open help overlay eats the next key; otherwise resolve
    /// through the trie — an Action drives a tree verb, Pending waits (which-key
    /// shows), None falls through (to the focused widget, once widgets are
    /// stateful).
    /// Whether any modal overlay owns input right now. While one is open the
    /// background tree is inert to keyboard AND mouse — otherwise a click could
    /// drive the tree behind a modal (e.g. open a second modal on top of the
    /// safety-critical script-write confirm, stranding its y/n keys).
    /// Whether the widget config modal is showing — i.e. the focused widget is
    /// in edit mode. Derived, never stored.
    /// Slide up the key-bindings overlay. The single entry point for BOTH
    /// triggers — a key binding and a script request — so the two can never
    /// open it into different states.
    pub(crate) fn show_keys(&mut self) {
        self.help = true;
        self.keys_since = Some(Instant::now());
        self.dirty = true;
    }

    /// Whether an animation is still in progress, so the run loop knows to keep
    /// redrawing instead of blocking on the next input event.
    pub(crate) fn animating(&self) -> bool {
        self.slide_ms > 0
            && self
                .keys_since
                .is_some_and(|t| t.elapsed().as_millis() < self.slide_ms)
    }

    /// Everything the palette can find: the open panes first (you are more
    /// often going somewhere than adding something), then the placeable widget
    /// kinds.
    fn find_items(&self) -> Vec<FindItem> {
        let mut out = Vec::new();
        // One walk, here rather than a new Tile method: the label is a console
        // presentation concern (a pane's given name, falling back to its widget
        // kind), not something the tile tree should have an opinion about.
        fn walk(t: &Tile, out: &mut Vec<FindItem>) {
            match t {
                Tile::Leaf {
                    id, name, widget, ..
                } => out.push(FindItem::Pane {
                    id: *id,
                    label: name.clone().unwrap_or_else(|| widget.kind.clone()),
                }),
                Tile::Split { children, .. } => {
                    for c in children {
                        walk(c, out);
                    }
                }
            }
        }
        walk(&self.tree, &mut out);
        for kind in widget::catalog() {
            out.push(FindItem::Widget {
                kind: kind.to_string(),
            });
        }
        for t in widget::entity_types(&self.snapshot) {
            out.push(FindItem::Widget {
                kind: format!("table:{t}"),
            });
            out.push(FindItem::Widget {
                kind: format!("records:{t}"),
            });
        }
        for name in self.scripts.names() {
            out.push(FindItem::Widget {
                kind: format!("script:{name}"),
            });
        }
        out
    }

    /// The items matching the current query. Case-insensitive substring, not
    /// fuzzy: a predictable match is easier to aim at than a clever one, and an
    /// empty query lists everything so the palette doubles as a directory.
    fn find_matches(&self) -> Vec<FindItem> {
        let Some(f) = &self.find else {
            return Vec::new();
        };
        let q = f.query.to_ascii_lowercase();
        self.find_items()
            .into_iter()
            .filter(|i| q.is_empty() || i.label().to_ascii_lowercase().contains(&q))
            .collect()
    }

    /// Open the find palette, reusing the drawer's slide.
    pub(crate) fn open_find(&mut self, query: &str) {
        self.find = Some(Find {
            query: query.to_string(),
            sel: 0,
        });
        self.help = false;
        self.keys_since = Some(Instant::now());
        self.dirty = true;
    }

    /// Route a key while the palette is open. Returns false if it is not open.
    fn find_key(&mut self, code: crossterm::event::KeyCode) -> bool {
        use crossterm::event::KeyCode;
        if self.find.is_none() {
            return false;
        }
        let n = self.find_matches().len();
        let f = self.find.as_mut().expect("open");
        match code {
            KeyCode::Esc => {
                self.find = None;
                self.keys_since = None;
            }
            KeyCode::Backspace => {
                f.query.pop();
                f.sel = 0;
            }
            KeyCode::Down => f.sel = if n == 0 { 0 } else { (f.sel + 1) % n },
            KeyCode::Up => f.sel = if n == 0 { 0 } else { (f.sel + n - 1) % n },
            KeyCode::Enter => self.find_confirm(),
            KeyCode::Char(c) => {
                f.query.push(c);
                // The selection is an index into the FILTERED list, so it has
                // to reset when the filter changes or it would point at
                // whatever now happens to sit at that position.
                f.sel = 0;
            }
            _ => {}
        }
        self.dirty = true;
        true
    }

    /// Act on the selected item and close.
    fn find_confirm(&mut self) {
        let matches = self.find_matches();
        let sel = self.find.as_ref().map(|f| f.sel).unwrap_or(0);
        let Some(item) = matches.get(sel).cloned() else {
            self.status = ("nothing matched".into(), Severity::Warn);
            self.find = None;
            self.keys_since = None;
            return;
        };
        self.find = None;
        self.keys_since = None;
        match item {
            FindItem::Pane { id, label } => {
                if self.tree.focus_leaf(id) {
                    self.status = (format!("focused {label}"), Severity::Info);
                }
            }
            FindItem::Widget { kind } => {
                // Selecting always NAVIGATES to the thing selected: an existing
                // pane is focused, and a new one is focused after being placed.
                // Adding a widget and leaving the operator somewhere else would
                // make the palette feel like it had ignored them.
                let before: Vec<u64> = self
                    .find_items()
                    .into_iter()
                    .filter_map(|i| match i {
                        FindItem::Pane { id, .. } => Some(id),
                        _ => None,
                    })
                    .collect();
                self.tree.add_widget(spec_from_pick(&kind));
                // Focus whichever pane is new — found by diffing, so it does
                // not depend on where `add_widget` chose to put it.
                let new_id = self
                    .find_items()
                    .into_iter()
                    .filter_map(|i| match i {
                        FindItem::Pane { id, .. } => Some(id),
                        _ => None,
                    })
                    .find(|id| !before.contains(id));
                if let Some(id) = new_id {
                    self.tree.focus_leaf(id);
                }
                self.status = (format!("added {kind}"), Severity::Info);
            }
        }
    }

    fn config_modal_open(&self) -> bool {
        self.tree
            .focused_leaf()
            .map(Tile::id)
            .and_then(|id| self.store.get(&id))
            .is_some_and(|w| super::grid::Grid::chrome_means_editing(w.mode()))
    }

    fn modal_open(&self) -> bool {
        // `help` is intentionally excluded — it's a lightweight overlay
        // dismissed by any interaction (see handle_mouse/handle_scroll), not an
        // input-owning modal like the confirm/form/picker/relations/cmdline.
        self.cmdline.is_some()
            || self.form.is_some()
            || self.relations.is_some()
            || self.picker.is_some()
            || self.confirm.is_some()
            // The find palette owns KEYS (see `handle_key`), so it must own the
            // mouse too. Without this a click passed through the drawer and
            // drove the pane underneath — and a double-click could open a form
            // BEHIND the palette, unreachable while the palette ate every key.
            || self.find.is_some()
    }

    pub fn handle_key(&mut self, k: KeyEvent) {
        self.dirty = true;
        // Ctrl-C quits, from ANY state — modal, text prompt, or normal.
        //
        // In raw mode the terminal does not deliver SIGINT: Ctrl-C arrives as
        // an ordinary key event, so an app that does not handle it simply
        // ignores the one keystroke every operator reaches for. Handled first,
        // before the modal guards and before a widget can capture it as raw
        // text, so it can never be swallowed. The layout still saves on the way
        // out (the run loop's normal exit path).
        if k.code == crossterm::event::KeyCode::Char('c')
            && k.modifiers
                .contains(crossterm::event::KeyModifiers::CONTROL)
        {
            self.quit = true;
            return;
        }
        // `E` moves the widget config editor between its two hosts: over the
        // pane (where the thing being configured is) and floating (room to
        // work). Handled here rather than in the grid because the HOST is a
        // property of the layout, not of the widget — the widget only knows it
        // is being edited, not where the form is drawn.
        // Not while the grid is capturing text: `chrome_means_editing` now
        // reports true during a rule prompt (so the editor stays open), which
        // brought this toggle live during typing — swallowing the `E` of
        // "Exchange=NYSE" and silently committing a rule naming a column that
        // does not exist.
        if k.code == crossterm::event::KeyCode::Char('E')
            && self.config_modal_open()
            && !self.focused_wants_raw()
        {
            self.config_host = match self.config_host {
                super::config_modal::Host::Inline => super::config_modal::Host::Float,
                super::config_modal::Host::Float => super::config_modal::Host::Inline,
            };
            return;
        }
        if self.help {
            self.help = false;
            self.keys_since = None;
            return;
        }
        // The palette owns every key while it is open: it is a text prompt, so
        // a stray binding must not fire from what the operator is typing.
        if self.find_key(k.code) {
            return;
        }
        if self.cmdline.is_some() {
            self.cmdline_key(k.code);
            return;
        }
        if self.form.is_some() {
            self.form_key(k.code);
            return;
        }
        if self.relations.is_some() {
            self.relations_key(k.code);
            return;
        }
        if self.picker.is_some() {
            self.picker_key(k.code);
            return;
        }
        if self.confirm.is_some() {
            self.confirm_key(k.code);
            return;
        }
        // While the config modal is open (the focused widget is in edit mode),
        // ←/→ switch its tabs. Taken before the widget sees the key so the two
        // cannot fight over the arrows; every other key still reaches the grid,
        // so the existing edit bindings keep working.
        if self.config_modal_open()
            && matches!(
                k.code,
                crossterm::event::KeyCode::Left | crossterm::event::KeyCode::Right
            )
        {
            let dir = if k.code == crossterm::event::KeyCode::Right {
                1
            } else {
                -1
            };
            self.config_tab = self.config_tab.cycle(dir);
            return;
        }
        // In a non-normal mode, Esc returns to normal (i3/vim convention),
        // unless a key sequence is mid-build (then it cancels the sequence).
        if self.mode != "normal"
            && k.code == crossterm::event::KeyCode::Esc
            && !self.pending.is_active()
        {
            self.mode = "normal".into();
            return;
        }
        let chord = Chord::from_event(&k);
        // A focused widget capturing text (grid search / rule prompt) gets the
        // raw key — the app's `:`/`g`/digit leaders must not steal characters
        // meant for its buffer.
        if !self.pending.is_active() && self.focused_wants_raw() {
            self.route_to_widget(chord);
            return;
        }
        // The `:` command-line leader (fixed, i3/vim-style) when idle in a
        // normal mode and no key sequence is mid-build.
        if self.mode == "normal"
            && !self.pending.is_active()
            && chord
                == (Chord {
                    code: crossterm::event::KeyCode::Char(':'),
                    ctrl: false,
                    alt: false,
                })
        {
            self.cmdline = Some(String::new());
            return;
        }
        match self.keymap.resolve(&self.mode, &mut self.pending, chord) {
            Resolve::Action { name, count } => self.do_action(&name, count),
            Resolve::Pending => {}
            // A key the tile layer didn't claim goes to the focused widget.
            Resolve::None => self.route_to_widget(chord),
        }
    }

    /// Keys while the `:` command line is open: type to build, Enter runs it,
    /// Esc cancels, Backspace on an empty line closes it (vim convention).
    fn cmdline_key(&mut self, code: crossterm::event::KeyCode) {
        use crossterm::event::KeyCode;
        let Some(buf) = &mut self.cmdline else { return };
        match code {
            KeyCode::Esc => self.cmdline = None,
            KeyCode::Enter => {
                let cmd = self.cmdline.take().unwrap_or_default();
                self.run_command(cmd.trim());
            }
            KeyCode::Backspace => {
                // Deleting past the leader (empty line) closes it (vim); a
                // non-empty line just loses its last char and stays open.
                if buf.pop().is_none() {
                    self.cmdline = None;
                }
            }
            KeyCode::Char(c) => buf.push(c),
            _ => {}
        }
        self.dirty = true;
    }

    /// Parse and run a `:` command. Unknown verbs report to the status line.
    ///
    /// Aliases resolve through [`command::resolve`] BEFORE dispatch, so the
    /// match below only ever sees canonical names and an alias is never a
    /// second thing to keep in step.
    fn run_command(&mut self, cmd: &str) {
        let mut parts = cmd.split_whitespace();
        let Some(verb) = parts.next() else { return };
        let rest: Vec<&str> = parts.collect();
        let Some(c) = super::command::resolve(verb) else {
            self.status = (
                format!("unknown command: {verb} (`:commands` lists them)"),
                Severity::Warn,
            );
            return;
        };
        self.run_action(c, &rest);
    }

    /// Run a resolved command. Reached from `:` and from a key binding, so the
    /// two can never diverge.
    fn run_action(&mut self, c: &'static super::command::Command, rest: &[&str]) {
        match c.name {
            "quit" => self.quit = true,
            "write" => self.save_layout_now(),
            "wq" => {
                self.save_layout_now();
                self.quit = true;
            }
            "close" => drop(self.tree.close_focused()),
            "tab" => self.cmd_tab(rest),
            "new" => match rest.first() {
                Some(t) => self.dispatch_request(super::widget::Request::New {
                    type_name: (*t).to_string(),
                }),
                None => self.status = (format!("usage: {}", c.usage()), Severity::Warn),
            },
            "widgets" => self.cmd_widgets(rest),
            "search" => self.cmd_search(rest),
            "find" => self.open_find(&rest.join(" ")),
            "commands" => self.cmd_commands(),
            "help" => self.show_keys(),
            // Unreachable while the table and this match agree; reported rather
            // than ignored so a command added to one and not the other is
            // visible instead of silently doing nothing.
            other => {
                self.status = (
                    format!("command '{other}' is registered but not implemented"),
                    Severity::Warn,
                )
            }
        }
    }

    /// `:search [term]` — set the focused widget's row search; no term clears
    /// it. Global: it works on whatever is focused, via the one grid accessor
    /// on the widget trait rather than a per-widget command.
    fn cmd_search(&mut self, rest: &[&str]) {
        let term = rest.join(" ");
        let Some(id) = self.tree.focused_leaf().map(Tile::id) else {
            self.status = ("nothing focused".into(), Severity::Warn);
            return;
        };
        match self.store.get_mut(&id).and_then(|w| w.grid_mut()) {
            Some(g) => {
                g.set_query(&term);
                // Report what the GRID holds, not what was typed — if the two
                // ever differ, the status line should show the truth.
                self.status = if g.query().is_empty() {
                    ("search cleared".into(), Severity::Info)
                } else {
                    (format!("search: {}", g.query()), Severity::Info)
                };
            }
            None => {
                self.status = (
                    "the focused widget has nothing to search".into(),
                    Severity::Warn,
                )
            }
        }
    }

    /// `:commands` — every command and what it does, from the registry, so the
    /// list cannot fall behind what dispatch accepts.
    fn cmd_commands(&mut self) {
        let list = super::command::listing()
            .into_iter()
            .map(|(usage, help)| format!("{usage} — {help}"))
            .collect::<Vec<_>>()
            .join(" · ");
        self.status = (list, Severity::Info);
    }

    /// `:tab <n|name>` — focus a root tab by 1-based index or by leaf name.
    fn cmd_tab(&mut self, rest: &[&str]) {
        let Some(arg) = rest.first().copied() else {
            self.status = ("usage: tab <n|name>".into(), Severity::Warn);
            return;
        };
        let target = if let Tile::Split { children, .. } = &self.tree {
            if let Ok(n) = arg.parse::<usize>() {
                (n >= 1 && n <= children.len()).then_some(n - 1)
            } else {
                // Match a named leaf OR a named split — the default layout's
                // tabs are named splits (monitor/activity), and the tab strip
                // shows those names, so `:tab <name>` must resolve them too.
                children.iter().position(|c| {
                    matches!(c,
                        Tile::Leaf { name: Some(nm), .. } | Tile::Split { name: Some(nm), .. }
                        if nm == arg)
                })
            }
        } else {
            None
        };
        match target {
            Some(i) => {
                if let Tile::Split { focused, .. } = &mut self.tree {
                    *focused = i;
                }
            }
            None => self.status = (format!("no tab: {arg}"), Severity::Warn),
        }
    }

    /// `:widgets trust <name>` / `:widgets reload` / `:widgets list` — manage
    /// the scripted (`.rhai`) widget plugins.
    fn cmd_widgets(&mut self, rest: &[&str]) {
        match rest.first().copied() {
            Some("trust") => {
                let Some(name) = rest.get(1).copied() else {
                    self.status = ("usage: widgets trust <name>".into(), Severity::Warn);
                    return;
                };
                let file = self.widgets_dir.join(format!("{name}.rhai"));
                match std::fs::read(&file) {
                    Ok(bytes) => {
                        self.trust.trust(name, &bytes);
                        self.trust.save();
                        self.reload_scripts();
                        self.status = (format!("trusted widget {name}"), Severity::Ok);
                    }
                    Err(e) => self.status = (format!("no widget {name}: {e}"), Severity::Error),
                }
            }
            Some("reload") => {
                self.reload_scripts();
                self.status = ("widgets reloaded".into(), Severity::Ok);
            }
            Some("list") | None => {
                let loaded = self.scripts.names().join(", ");
                let skipped = self.scripts.skipped().join("; ");
                self.status = (
                    format!("loaded: [{loaded}]  skipped: [{skipped}]"),
                    Severity::Info,
                );
            }
            Some(other) => self.status = (format!("widgets: unknown '{other}'"), Severity::Warn),
        }
    }

    /// Persist the layout now (`:w`), honoring read-only mode.
    fn save_layout_now(&mut self) {
        if self.read_only {
            self.status = ("layout is read-only".into(), Severity::Warn);
            return;
        }
        match persist::save(&self.layout_path, &self.tree) {
            Ok(()) => self.status = ("layout saved".into(), Severity::Ok),
            Err(e) => self.status = (e.to_string(), Severity::Error),
        }
    }

    /// A left-click at `(col, row)`: a root tab selects it; a click on a leaf
    /// focuses that pane and, inside its content, moves the widget's cursor.
    pub fn handle_mouse(&mut self, col: u16, row: u16) {
        // The help overlay is dismissed by any interaction (as with a key).
        if self.help {
            self.help = false;
            self.keys_since = None;
            self.dirty = true;
            return;
        }
        // The widget config modal is floating: its tab strip is clickable, so a
        // tab is reachable with the mouse alone. Checked BEFORE the modal guard
        // because the config modal is derived from the widget's edit mode and
        // is deliberately not one of the input-owning overlays.
        if self.config_modal_open() {
            if let Some(&(.., tab)) = self
                .config_tab_hits
                .iter()
                .find(|&&(x0, x1, y, _)| row == y && col >= x0 && col <= x1)
            {
                if self.config_tab != tab {
                    self.config_tab = tab;
                    self.dirty = true;
                }
            }
            // Everything else under an open config modal is inert — a click
            // must not drive the pane the operator is configuring.
            return;
        }
        // A modal overlay owns all input — the tree behind it is inert (mirrors
        // `handle_key`'s modal guard), so a stray click can't drive it.
        if self.modal_open() {
            return;
        }
        // 1. The root tab strip.
        if let Some(&(.., idx)) = self
            .tab_hits
            .iter()
            .find(|&&(x0, x1, y, _)| row == y && col >= x0 && col <= x1)
        {
            if let Tile::Split { focused, .. } = &mut self.tree {
                if *focused != idx {
                    *focused = idx;
                    self.dirty = true;
                }
            }
            return;
        }
        // 2. A leaf: focus the pane; a content click also reaches the widget.
        let Some(hit) = self
            .leaf_hits
            .iter()
            .copied()
            .find(|h| rect_contains(h.outer, col, row))
        else {
            return;
        };
        // Was this pane already focused? (focus_leaf returns true whenever it
        // *finds* the leaf, not only when focus changes — so compare explicitly.)
        let was_focused = self.tree.focused_leaf().map(Tile::id) == Some(hit.id);
        if self.tree.focus_leaf(hit.id) {
            self.dirty = true;
        }
        if !was_focused {
            // Focus moved to this pane — a click here is a fresh first click,
            // not the tail of a double-click begun on the previously-focused one.
            self.last_click = None;
        }
        if rect_contains(hit.inner, col, row) {
            self.sync_store();
            let (dx, dy) = (col - hit.inner.x, row - hit.inner.y);
            let outcome = self
                .store
                .get_mut(&hit.id)
                .map(|w| w.on_click(dx, dy, &self.snapshot));
            self.apply_widget_effects(hit.id, outcome);
            // A second click on the same row within the window activates it
            // (Enter) — e.g. records opens the edit form.
            let now = Instant::now();
            let double = self.last_click.is_some_and(|(lid, ldy, t)| {
                lid == hit.id && ldy == dy && now.duration_since(t) < DOUBLE_CLICK
            });
            if double {
                let enter = Chord {
                    code: crossterm::event::KeyCode::Enter,
                    ctrl: false,
                    alt: false,
                };
                let outcome = self
                    .store
                    .get_mut(&hit.id)
                    .map(|w| w.on_key(enter, &self.snapshot));
                self.apply_widget_effects(hit.id, outcome);
                self.last_click = None;
            } else {
                self.last_click = Some((hit.id, dy, now));
            }
            self.dirty = true;
        }
    }

    /// A mouse wheel notch at `(col, row)`. Over the tab strip it cycles tabs;
    /// over a widget it scrolls that widget.
    pub fn handle_scroll(&mut self, col: u16, row: u16, up: bool) {
        if self.help {
            self.help = false;
            self.keys_since = None;
            self.dirty = true;
            return;
        }
        if self.modal_open() {
            return;
        }
        if self
            .tab_hits
            .iter()
            .any(|&(x0, x1, y, _)| row == y && col >= x0 && col <= x1)
        {
            self.cycle_root_tab(if up { -1 } else { 1 });
            self.dirty = true;
            return;
        }
        if let Some(hit) = self
            .leaf_hits
            .iter()
            .copied()
            .find(|h| rect_contains(h.inner, col, row))
        {
            self.sync_store();
            let outcome = self
                .store
                .get_mut(&hit.id)
                .map(|w| w.on_scroll(up, &self.snapshot));
            if matches!(outcome, Some(super::widget::KeyOutcome::Consumed)) {
                self.dirty = true;
            }
        }
    }

    /// Is the focused widget capturing free text (so it should get raw keys)?
    fn focused_wants_raw(&self) -> bool {
        self.tree
            .focused_leaf()
            .map(Tile::id)
            .and_then(|id| self.store.get(&id))
            .is_some_and(|w| w.wants_raw_keys())
    }

    /// Hand a key to the focused widget; queue any effect it requests.
    fn route_to_widget(&mut self, chord: Chord) {
        self.sync_store();
        let Some(id) = self.tree.focused_leaf().map(Tile::id) else {
            return;
        };
        // Disjoint field borrows: the widget (store) and the data (snapshot).
        let outcome = self
            .store
            .get_mut(&id)
            .map(|w| w.on_key(chord, &self.snapshot));
        self.apply_widget_effects(id, outcome);
    }

    /// Apply a widget's requested effects: a `SetConfig` writes the leaf `id`'s
    /// config; everything else routes through `dispatch_request`.
    fn apply_widget_effects(&mut self, id: u64, outcome: Option<super::widget::KeyOutcome>) {
        if let Some(super::widget::KeyOutcome::Effect(reqs)) = outcome {
            for req in reqs {
                if let super::widget::Request::SetConfig { config } = req {
                    self.set_leaf_config(id, &config);
                } else {
                    self.dispatch_request(req);
                }
            }
        }
    }

    /// Merge `config`'s keys into the leaf's widget config and persist the tree.
    /// The live widget instance already reflects the change (it mutated itself);
    /// this writes it through so it survives a reload.
    fn set_leaf_config(&mut self, id: u64, config: &serde_json::Value) {
        fn walk(t: &mut Tile, id: u64, config: &serde_json::Value) -> bool {
            match t {
                Tile::Leaf {
                    id: lid, widget, ..
                } if *lid == id => {
                    if let Some(obj) = config.as_object() {
                        for (k, v) in obj {
                            widget.config.insert(k.clone(), v.clone());
                        }
                    }
                    true
                }
                Tile::Split { children, .. } => children.iter_mut().any(|c| walk(c, id, config)),
                Tile::Leaf { .. } => false,
            }
        }
        if walk(&mut self.tree, id, config) {
            self.dirty = true;
        }
    }

    /// Route a widget request: UI requests act now (open the form); I/O
    /// requests (delete/save) queue for the run loop.
    fn dispatch_request(&mut self, req: super::widget::Request) {
        use super::widget::Request;
        match req {
            Request::New { type_name } => {
                self.form = Some(Form::build(
                    &self.snapshot,
                    &type_name,
                    None,
                    &serde_json::Map::new(),
                ));
            }
            Request::Edit { type_name, id } => {
                let props = self
                    .snapshot
                    .get(&format!("/entity/of/{type_name}"))
                    .and_then(|v| v.get("entities"))
                    .and_then(|v| v.as_array())
                    .and_then(|es| {
                        es.iter()
                            .find(|e| e.get("id").and_then(|i| i.as_str()) == Some(id.as_str()))
                    })
                    .and_then(|e| e.get("props"))
                    .and_then(|p| p.as_object())
                    .cloned()
                    .unwrap_or_default();
                self.form = Some(Form::build(&self.snapshot, &type_name, Some(id), &props));
            }
            // Visual-mode submit: no destination action is defined yet, so
            // surface the selection. (The custom-function wiring comes later.)
            Request::Submit { source, keys } => {
                self.status = (
                    format!("submitted {} record(s) from {source}", keys.len()),
                    Severity::Ok,
                );
            }
            // A script's write is never silent: confirm with the operator first.
            Request::ScriptWrite {
                source,
                type_name,
                id,
                props,
            } => {
                let verb = if id.is_some() { "UPDATE" } else { "CREATE" };
                let target = id.clone().map(|i| format!(" {i}")).unwrap_or_default();
                let message = format!(
                    "script '{source}' wants to {verb} {type_name}{target}\n{}\n\napply?  y / n",
                    compact_props(&props)
                );
                let confirm = Confirm {
                    message,
                    on_yes: Request::Save {
                        type_name,
                        record_id: id,
                        props,
                    },
                };
                // Never overwrite a confirm the operator is mid-decision on, and
                // never drop one silently: queue it (bounded) and show it when
                // the current one is resolved.
                if self.confirm.is_some() {
                    if self.confirm_queue.len() < CONFIRM_QUEUE_CAP {
                        self.confirm_queue.push_back(confirm);
                    } else {
                        self.push_alert("script", "mid", "write dropped (confirm queue full)");
                    }
                } else {
                    self.confirm = Some(confirm);
                }
            }
            other => self.effects.push(other),
        }
    }

    /// Keys while a confirm modal is open: `y`/Enter applies, `n`/Esc denies.
    /// Either way the decision is logged (Notices + status).
    fn confirm_key(&mut self, code: crossterm::event::KeyCode) {
        use crossterm::event::KeyCode;
        self.dirty = true;
        match code {
            KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => {
                if let Some(c) = self.confirm.take() {
                    self.push_alert("script", "mid", "write approved");
                    self.effects.push(c.on_yes);
                }
            }
            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                self.confirm = None;
                self.push_alert("script", "low", "write denied");
            }
            _ => return, // an unrelated key doesn't resolve the confirm
        }
        // The confirm was resolved (y/n) — show the next queued write, if any.
        if self.confirm.is_none() {
            self.confirm = self.confirm_queue.pop_front();
        }
    }

    /// Keys while the form is open: navigate fields, edit the focused one,
    /// Enter on Save collects + submits, Esc cancels.
    fn form_key(&mut self, code: crossterm::event::KeyCode) {
        use crossterm::event::KeyCode;
        let Some(form) = &mut self.form else { return };
        let n = form.fields.len();
        match code {
            KeyCode::Esc => {
                self.form = None;
                return;
            }
            KeyCode::Up => form.focus = form.focus.saturating_sub(1),
            KeyCode::Down | KeyCode::Tab => form.focus = (form.focus + 1).min(n),
            KeyCode::Enter => {
                if form.focus == n {
                    // Save — route by the form's target.
                    match form.collect() {
                        Ok(mut props) => {
                            let req = match &form.target {
                                FormTarget::Entity {
                                    type_name,
                                    record_id,
                                } => super::widget::Request::Save {
                                    type_name: type_name.clone(),
                                    record_id: record_id.clone(),
                                    props,
                                },
                                FormTarget::Plugin { name } => {
                                    // Split the synthetic `enabled` from the config.
                                    let enabled = props
                                        .as_object_mut()
                                        .and_then(|o| o.remove("enabled"))
                                        .and_then(|v| v.as_bool())
                                        .unwrap_or(false);
                                    super::widget::Request::SavePlugin {
                                        name: name.clone(),
                                        enabled,
                                        config: props,
                                    }
                                }
                            };
                            self.form = None;
                            self.effects.push(req);
                        }
                        Err(e) => form.error = Some(e),
                    }
                    return;
                }
                form.focus = (form.focus + 1).min(n);
            }
            _ => {
                if let Some(field) = form.fields.get_mut(form.focus) {
                    match &mut field.input {
                        FieldInput::Text(t) => match code {
                            KeyCode::Char(c) => t.push(c),
                            KeyCode::Backspace => {
                                t.pop();
                            }
                            _ => {}
                        },
                        FieldInput::Bool(b) => {
                            if matches!(code, KeyCode::Char(' ') | KeyCode::Left | KeyCode::Right) {
                                *b = !*b;
                            }
                        }
                        FieldInput::Choice { options, sel } => {
                            if !options.is_empty() {
                                match code {
                                    KeyCode::Right => *sel = (*sel + 1) % options.len(),
                                    KeyCode::Left => {
                                        *sel = (*sel + options.len() - 1) % options.len()
                                    }
                                    _ => {}
                                }
                            }
                        }
                        FieldInput::Ref { options, sel, .. } => {
                            if !options.is_empty() {
                                match code {
                                    KeyCode::Right => *sel = (*sel + 1) % options.len(),
                                    KeyCode::Left => {
                                        *sel = (*sel + options.len() - 1) % options.len()
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                }
            }
        }
        self.dirty = true;
    }

    /// Open the widget picker for a pending placement. Offers the built-in
    /// catalog plus a `records:<type>` entry per entity type known to the
    /// snapshot (so new schema types are instantly placeable).
    fn open_picker(&mut self, place: Place) {
        let mut items: Vec<String> = widget::catalog().iter().map(|s| s.to_string()).collect();
        for t in widget::entity_types(&self.snapshot) {
            items.push(format!("table:{t}"));
            items.push(format!("records:{t}"));
        }
        // Trusted scripted (`.rhai`) widget plugins, placeable like any built-in.
        for name in self.scripts.names() {
            items.push(format!("script:{name}"));
        }
        self.picker = Some(Picker {
            items,
            sel: 0,
            place,
        });
    }

    /// Keys while the picker is open: j/k move, Enter places, Esc cancels.
    fn picker_key(&mut self, code: crossterm::event::KeyCode) {
        use crossterm::event::KeyCode;
        let Some(picker) = &mut self.picker else {
            return;
        };
        match code {
            KeyCode::Esc => self.picker = None,
            KeyCode::Char('j') | KeyCode::Down => {
                picker.sel = (picker.sel + 1).min(picker.items.len().saturating_sub(1));
            }
            KeyCode::Char('k') | KeyCode::Up => {
                picker.sel = picker.sel.saturating_sub(1);
            }
            KeyCode::Enter => {
                let Some(kind) = picker.items.get(picker.sel).cloned() else {
                    self.picker = None;
                    return;
                };
                let place = picker.place;
                self.picker = None;
                let spec = spec_from_pick(&kind);
                match place {
                    Place::Add => self.tree.add_widget(spec),
                    Place::SplitRows => self.tree.wrap_split(SplitLayout::Rows, spec),
                    Place::SplitCols => self.tree.wrap_split(SplitLayout::Cols, spec),
                }
            }
            _ => {}
        }
    }

    fn do_action(&mut self, name: &str, count: Option<u32>) {
        // `mode:<name>` switches the active key mode (i3/neovim modes).
        if let Some(m) = name.strip_prefix("mode:") {
            self.mode = m.to_string();
            return;
        }
        let n = i16::try_from(count.unwrap_or(1)).unwrap_or(1).max(1);
        let step = 50_i16.saturating_mul(n);
        match name {
            "grow-width" => drop(self.tree.resize_focused(Dir::Right, step)),
            "shrink-width" => drop(self.tree.resize_focused(Dir::Right, -step)),
            "grow-height" => drop(self.tree.resize_focused(Dir::Down, step)),
            "shrink-height" => drop(self.tree.resize_focused(Dir::Down, -step)),
            "focus-left" => drop(self.tree.focus_dir(Dir::Left)),
            "focus-right" => drop(self.tree.focus_dir(Dir::Right)),
            "focus-up" => drop(self.tree.focus_dir(Dir::Up)),
            "focus-down" => drop(self.tree.focus_dir(Dir::Down)),
            "move-left" => drop(self.tree.move_focused(Dir::Left)),
            "move-right" => drop(self.tree.move_focused(Dir::Right)),
            "move-up" => drop(self.tree.move_focused(Dir::Up)),
            "move-down" => drop(self.tree.move_focused(Dir::Down)),
            // split/add open the widget picker; the chosen kind is placed.
            "split-rows" => self.open_picker(Place::SplitRows),
            "split-cols" => self.open_picker(Place::SplitCols),
            "add" => self.open_picker(Place::Add),
            "close" => drop(self.tree.close_focused()),
            "equalize" => drop(self.tree.equalize_focused()),
            "resize-grow" => drop(self.tree.resize_focused(Dir::Right, step)),
            "resize-shrink" => drop(self.tree.resize_focused(Dir::Right, -step)),
            "layout-tabbed" => drop(self.tree.set_parent_layout(SplitLayout::Tabbed)),
            "layout-stacked" => drop(self.tree.set_parent_layout(SplitLayout::Stacked)),
            "tab-next" => self.cycle_root_tab(1),
            "tab-prev" => self.cycle_root_tab(-1),
            // Anything not a tree verb falls through to the COMMAND registry,
            // so `{"keys": "/", "action": "search"}` binds a key to exactly the
            // code path `:search` runs. One behaviour, two ways to reach it.
            // An action naming nothing at all is reported rather than ignored,
            // or a typo in keybindings.json would be a key that silently does
            // nothing.
            other => match super::command::resolve(other) {
                Some(c) => self.run_action(c, &[]),
                None => {
                    self.status = (
                        format!("binding '{other}' names no action or command"),
                        Severity::Warn,
                    )
                }
            },
        }
    }

    /// The routes to fetch: the visible widgets' needs PLUS the always-on
    /// safety routes (safety data is never optional).
    pub fn data_needs(&self) -> Vec<String> {
        let mut routes = visible_routes(&self.tree);
        for r in SAFETY_ROUTES {
            if !routes.iter().any(|x| x == r) {
                routes.push(r.to_string());
            }
        }
        // While a form with reference fields is open, fetch the target types'
        // records so the pickers can populate.
        if let Some(form) = &self.form {
            for t in form.ref_targets() {
                let route = format!("/entity/of/{t}");
                if !routes.contains(&route) {
                    routes.push(route);
                }
            }
        }
        routes
    }

    /// Populate an open form's reference pickers from the latest snapshot. Only
    /// fills pickers still empty (just "— none —"), so a user's selection is
    /// never clobbered by a later refetch.
    fn refresh_form_refs(&mut self) {
        let Some(form) = &mut self.form else { return };
        for field in &mut form.fields {
            if let FieldInput::Ref {
                target,
                options,
                sel,
            } = &mut field.input
            {
                if options.len() <= 1 {
                    let fresh = ref_options(&self.snapshot, target);
                    if fresh.len() > 1 {
                        *options = fresh;
                        *sel = 0;
                    }
                }
            }
        }
    }

    /// Cycle the root Tabbed container's active tab (gt / gT).
    fn cycle_root_tab(&mut self, delta: i32) {
        if let Tile::Split {
            children, focused, ..
        } = &mut self.tree
        {
            let n = children.len();
            if n > 0 {
                *focused = ((*focused as i32 + delta).rem_euclid(n as i32)) as usize;
            }
        }
    }

    pub fn render(&mut self, f: &mut Frame) {
        f.render_widget(
            ratatui::widgets::Block::default().style(self.theme.base()),
            f.area(),
        );
        let safety = self.safety();
        let danger = !safety.kill_ok
            || safety.live
            || matches!(safety.reach, Reach::Unreachable | Reach::Stale);
        // No permanent top chrome — the danger banner is the only forced safety
        // signal, and it shows only when something is actually wrong.
        let [banner, body, bar] = Layout::vertical([
            Constraint::Length(u16::from(danger)),
            Constraint::Fill(1),
            Constraint::Length(1),
        ])
        .areas(f.area());

        // --- danger banner: forced, un-dismissable while the condition holds ---
        if danger {
            let reason = if !safety.kill_ok {
                "KILL SWITCH TRIPPED"
            } else if safety.live {
                "LIVE BROKER ARMED"
            } else if safety.reach == Reach::Unreachable {
                "SERVER UNREACHABLE"
            } else {
                "DATA STALE — server not responding"
            };
            f.render_widget(
                Paragraph::new(format!(" ⚠ {reason} ")).style(self.theme.status(Severity::Error)),
                banner,
            );
        }

        // Record the root tab strip's clickable hitboxes (mirrors render_tabbed:
        // ` label ` segments with a one-space gutter, at the top of `body`).
        self.tab_hits.clear();
        if let Tile::Split {
            layout: SplitLayout::Tabbed | SplitLayout::Stacked,
            children,
            ..
        } = &self.tree
        {
            let mut x = body.x;
            for (i, child) in children.iter().enumerate() {
                let w = super::render::tab_label(child, i).chars().count() as u16 + 2;
                self.tab_hits.push((x, x + w.saturating_sub(1), body.y, i));
                x += w + 1;
            }
        }

        self.leaf_hits.clear();
        let mut cx = super::render::Ctx::new(
            &self.theme,
            &self.snapshot,
            &mut self.store,
            &mut self.leaf_hits,
        );
        render_tree(f, body, &self.tree, true, &mut cx);

        // Bottom line, by priority: the `:` command line; a non-normal key mode
        // (resize etc.); a building key sequence (which-key); an error/warning
        // (incl. alert flashes). It stays BLANK for routine info ("saved") so the
        // chrome is quiet unless something needs the operator's eye.
        if let Some(cmd) = &self.cmdline {
            f.render_widget(
                Paragraph::new(Line::styled(format!(":{cmd}"), self.theme.focus())),
                bar,
            );
        } else if self.mode != "normal" {
            f.render_widget(
                Paragraph::new(format!(" -- {} -- ", self.mode.to_uppercase()))
                    .style(self.theme.status(Severity::Warn)),
                bar,
            );
        } else if self.pending.is_active() {
            let hints = self.keymap.which_key(&self.mode, &self.pending);
            let text: String = hints
                .iter()
                .take(8)
                .map(|(k, h)| format!("{k}:{h}"))
                .collect::<Vec<_>>()
                .join("  ");
            f.render_widget(
                Paragraph::new(Line::styled(format!(" … {text}"), self.theme.focus())),
                bar,
            );
        } else {
            let (msg, sev) = &self.status;
            if matches!(sev, Severity::Warn | Severity::Error) {
                f.render_widget(
                    Paragraph::new(format!(" {msg}")).style(self.theme.status(*sev)),
                    bar,
                );
            }
        }

        if let Some(picker) = &self.picker {
            self.render_picker(f, picker);
        }
        if let Some(form) = &self.form {
            self.render_form(f, form);
        }
        if let Some(rel) = &self.relations {
            self.render_relations(f, rel);
        }
        // The widget config modal: shown exactly when the FOCUSED widget is in
        // edit mode, so entering edit opens it and leaving closes it. Derived
        // from the widget's own mode — there is no second flag that could
        // disagree with the widget about whether it is being edited.
        if let Some(leaf) = self.tree.focused_leaf() {
            let id = leaf.id();
            let title = match leaf {
                Tile::Leaf { widget, .. } => widget
                    .config
                    .get("type")
                    .and_then(|v| v.as_str())
                    .unwrap_or(widget.kind.as_str())
                    .to_string(),
                _ => String::new(),
            };
            if let Some(w) = self.store.get(&id) {
                if super::grid::Grid::chrome_means_editing(w.mode()) {
                    if let Some(cfg) = w.config_json() {
                        // The LEAF's persisted config carries `type` and
                        // `script`; the grid's live config carries the rules it
                        // owns. The modal needs BOTH — passing only the grid's
                        // half made the DATA and SCRIPTS tabs permanently read
                        // "(this widget's own feed)" / "no script attached",
                        // even when a source and a listener were configured.
                        let mut merged = match leaf {
                            Tile::Leaf { widget, .. } => serde_json::Value::Object(
                                widget.config.clone().into_iter().collect(),
                            ),
                            _ => serde_json::json!({}),
                        };
                        if let (Some(m), Some(live)) = (merged.as_object_mut(), cfg.as_object()) {
                            for (k, v) in live {
                                m.insert(k.clone(), v.clone());
                            }
                        }
                        let pane = self
                            .leaf_hits
                            .iter()
                            .find(|h| h.id == id)
                            .map(|h| h.outer)
                            .unwrap_or(body);
                        let rect = super::config_modal::host_rect(self.config_host, f.area(), pane);
                        self.config_tab_hits = super::config_modal::render(
                            f,
                            &self.theme,
                            self.config_tab,
                            &title,
                            &merged,
                            rect,
                        );
                    }
                }
            }
        }
        if let Some(c) = &self.confirm {
            self.render_confirm(f, c);
        }
        if self.find.is_some() {
            self.render_find(f, body);
        }
        if self.help {
            // `body`, not the whole frame: the overlay rises from the TOP of
            // the input bar and must never cover it (the operator has to see
            // what they are typing) nor the danger banner above it (a forced
            // safety signal that nothing may obscure).
            self.render_help(f, body);
        }
    }

    /// The find palette, in the same sliding drawer as the key overlay — same
    /// geometry, same cap, same anchor above the input bar.
    fn render_find(&self, f: &mut Frame, area: ratatui::layout::Rect) {
        use ratatui::text::{Line, Span};
        use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph};
        let Some(find) = &self.find else { return };
        let matches = self.find_matches();

        let w = 60u16.min(area.width.saturating_sub(2));
        let cap = (area.height as u32 * self.keys_height_pct as u32 / 100) as u16;
        // query line + matches, inside a border.
        let want = matches.len() as u16 + 3;
        let h = want.min(cap.max(3)).min(area.height);
        let elapsed = self
            .keys_since
            .map(|t| t.elapsed().as_millis())
            .unwrap_or(self.slide_ms);
        let revealed = super::ui::slide_reveal(h, elapsed, self.slide_ms);
        let rect = super::ui::slide_up_rect(area, w, h, revealed);

        f.render_widget(Clear, rect);
        let block = Block::default()
            .title(format!(" find · {} match(es) ", matches.len()))
            .title_style(self.theme.title())
            .borders(Borders::ALL)
            .border_type(BorderType::Plain)
            .border_style(self.theme.border(true))
            .style(self.theme.panel());
        let inner = block.inner(rect);
        f.render_widget(block, rect);
        if inner.height == 0 {
            return;
        }

        let mut lines: Vec<Line> = Vec::new();
        lines.push(Line::from(vec![
            Span::styled("/ ", self.theme.title()),
            Span::raw(find.query.clone()),
            Span::styled("▏", self.theme.focus()),
        ]));
        // Window the list so the selection is always on screen — a selection
        // scrolled out of view is indistinguishable from no selection at all.
        let rows = inner.height.saturating_sub(1) as usize;
        let top = find.sel.saturating_sub(rows.saturating_sub(1));
        for (i, item) in matches.iter().enumerate().skip(top).take(rows) {
            let style = if i == find.sel {
                self.theme.focus()
            } else {
                self.theme.base()
            };
            lines.push(Line::from(vec![
                Span::styled(format!("{:<7} ", item.kind_str()), self.theme.title()),
                Span::styled(item.label().to_string(), style),
            ]));
        }
        f.render_widget(Paragraph::new(lines), inner);
    }

    /// The gated-write confirm modal — a bordered box with the message + y/n.
    fn render_confirm(&self, f: &mut Frame, c: &Confirm) {
        use ratatui::layout::Rect;
        use ratatui::widgets::{Block, BorderType, Borders, Clear};
        let area = f.area();
        let w = 60u16.min(area.width.saturating_sub(4));
        let lines: Vec<&str> = c.message.lines().collect();
        let h = (lines.len() as u16 + 2).min(area.height.saturating_sub(2));
        let rect = Rect {
            x: (area.width.saturating_sub(w)) / 2,
            y: (area.height.saturating_sub(h)) / 2,
            width: w,
            height: h,
        };
        f.render_widget(Clear, rect);
        let block = Block::default()
            .title(" confirm · script write ")
            .title_style(self.theme.status(Severity::Warn))
            .borders(Borders::ALL)
            .border_type(BorderType::Plain)
            .border_style(self.theme.status(Severity::Warn))
            .style(self.theme.panel());
        let inner = block.inner(rect);
        f.render_widget(block, rect);
        let body: Vec<Line> = lines
            .iter()
            .map(|l| Line::styled((*l).to_string(), self.theme.title()))
            .collect();
        f.render_widget(Paragraph::new(body), inner);
    }

    /// The help overlay: the keybindings active in the current mode, plus the
    /// fixed `:` command line. Any key dismisses it.
    fn render_help(&self, f: &mut Frame, area: ratatui::layout::Rect) {
        use ratatui::widgets::{Block, BorderType, Borders, Clear};
        let mut rows: Vec<(String, String)> = self.keymap.help(&self.mode);
        // The command line is a fixed affordance, not a keymap binding — list it
        // first so it stays visible even if the binding list overflows.
        rows.insert(0, (":".to_string(), "command line".to_string()));
        let key_w = rows.iter().map(|(k, _)| k.len()).max().unwrap_or(6).max(6) as u16;
        let w = (key_w + 26).min(area.width.saturating_sub(4));
        // At most a fraction of the space above the bar, so the app it is
        // drawn over is never entirely hidden.
        let cap = (area.height as u32 * self.keys_height_pct as u32 / 100) as u16;
        let h = (rows.len() as u16 + 2).min(cap.max(3)).min(area.height);
        // Slides up from the bottom edge: the panel rises out of the frame
        // rather than appearing whole in the middle, so it reads as a drawer
        // over the app instead of a modal interrupting it.
        let elapsed = self
            .keys_since
            .map(|t| t.elapsed().as_millis())
            .unwrap_or(self.slide_ms);
        let revealed = super::ui::slide_reveal(h, elapsed, self.slide_ms);
        let rect = super::ui::slide_up_rect(area, w, h, revealed);
        f.render_widget(Clear, rect);
        let block = Block::default()
            .title(format!(" help · {} mode ", self.mode))
            .title_style(self.theme.title())
            .borders(Borders::ALL)
            .border_type(BorderType::Plain)
            .border_style(self.theme.border(true))
            .style(self.theme.panel());
        let inner = block.inner(rect);
        f.render_widget(block, rect);
        let lines: Vec<Line> = rows
            .iter()
            .map(|(k, help)| {
                Line::from(vec![
                    ratatui::text::Span::styled(
                        format!("{k:<kw$}  ", kw = key_w as usize),
                        self.theme.focus(),
                    ),
                    ratatui::text::Span::styled(help.clone(), self.theme.title()),
                ])
            })
            .collect();
        f.render_widget(Paragraph::new(lines), inner);
    }

    /// Keys in the relations modal: j/k pick edge, h/l pick a linked record,
    /// a link (opens the target picker), x unlink, Esc close. An open picker
    /// consumes navigation + Enter to link.
    fn relations_key(&mut self, code: crossterm::event::KeyCode) {
        use crossterm::event::KeyCode;
        let Some(rel) = &mut self.relations else {
            return;
        };
        self.dirty = true;
        // Link sub-picker active?
        if let Some((options, psel)) = &mut rel.picker {
            match code {
                KeyCode::Esc => rel.picker = None,
                KeyCode::Char('j') | KeyCode::Down => {
                    *psel = (*psel + 1).min(options.len().saturating_sub(1));
                }
                KeyCode::Char('k') | KeyCode::Up => *psel = psel.saturating_sub(1),
                KeyCode::Enter => {
                    if let (Some(edge), Some((to, _))) =
                        (rel.edges.get(rel.edge_sel), options.get(*psel).cloned())
                    {
                        self.effects.push(super::widget::Request::Link {
                            from: rel.record_id.clone(),
                            edge: edge.edge.clone(),
                            to,
                        });
                    }
                    rel.picker = None;
                }
                _ => {}
            }
            return;
        }
        match code {
            KeyCode::Esc => self.relations = None,
            KeyCode::Char('j') | KeyCode::Down => {
                rel.edge_sel = (rel.edge_sel + 1).min(rel.edges.len().saturating_sub(1));
                rel.rel_sel = 0;
            }
            KeyCode::Char('k') | KeyCode::Up => {
                rel.edge_sel = rel.edge_sel.saturating_sub(1);
                rel.rel_sel = 0;
            }
            KeyCode::Char('l') | KeyCode::Right => {
                if let Some(e) = rel.edges.get(rel.edge_sel) {
                    rel.rel_sel = (rel.rel_sel + 1).min(e.related.len().saturating_sub(1));
                }
            }
            KeyCode::Char('h') | KeyCode::Left => rel.rel_sel = rel.rel_sel.saturating_sub(1),
            KeyCode::Char('x') => {
                if let Some(e) = rel.edges.get(rel.edge_sel) {
                    if let Some((to, _)) = e.related.get(rel.rel_sel).cloned() {
                        self.effects.push(super::widget::Request::Unlink {
                            from: rel.record_id.clone(),
                            edge: e.edge.clone(),
                            to,
                        });
                    }
                }
            }
            KeyCode::Char('a') => {
                // Open the link picker for the focused edge's target type.
                if let Some(e) = rel.edges.get(rel.edge_sel) {
                    let target = e.target_type.clone();
                    let already: std::collections::HashSet<String> =
                        e.related.iter().map(|(id, _)| id.clone()).collect();
                    let options: Vec<(String, String)> = self
                        .snapshot
                        .get(&format!("/entity/of/{target}"))
                        .and_then(|v| v.get("entities"))
                        .and_then(|v| v.as_array())
                        .map(|es| {
                            es.iter()
                                .filter_map(|ent| {
                                    let id = ent.get("id").and_then(|v| v.as_str())?.to_string();
                                    if already.contains(&id) {
                                        return None;
                                    }
                                    Some((id, super::widget::entity_label(ent)))
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    if let Some(rel) = &mut self.relations {
                        if options.is_empty() {
                            self.status =
                                (format!("no '{target}' records to link"), Severity::Warn);
                        } else {
                            rel.picker = Some((options, 0));
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn render_relations(&self, f: &mut Frame, rel: &RelationsView) {
        use ratatui::layout::Rect;
        use ratatui::widgets::{Block, BorderType, Borders, Clear};
        let area = f.area();
        let w = 56u16.min(area.width.saturating_sub(4));
        let h = (rel.edges.len() as u16 + 6).min(area.height.saturating_sub(2));
        let rect = Rect {
            x: (area.width.saturating_sub(w)) / 2,
            y: (area.height.saturating_sub(h)) / 2,
            width: w,
            height: h,
        };
        f.render_widget(Clear, rect);
        let block = Block::default()
            .title(format!(" relations · {} ", rel.record_label))
            .title_style(self.theme.title())
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(self.theme.border(true))
            .style(self.theme.panel());
        let inner = block.inner(rect);
        f.render_widget(block, rect);

        let mut lines: Vec<Line> = Vec::new();
        if rel.edges.is_empty() {
            lines.push(Line::styled(
                "this type declares no relations",
                self.theme.muted(),
            ));
        }
        for (i, e) in rel.edges.iter().enumerate() {
            let focused = i == rel.edge_sel;
            let items: Vec<String> = e
                .related
                .iter()
                .enumerate()
                .map(|(j, (_, label))| {
                    if focused && j == rel.rel_sel {
                        format!("[{label}]")
                    } else {
                        label.clone()
                    }
                })
                .collect();
            let text = format!(
                "{}{} → {} ({})",
                if focused { "▸ " } else { "  " },
                e.edge,
                if items.is_empty() {
                    "—".into()
                } else {
                    items.join(", ")
                },
                e.target_type
            );
            lines.push(Line::styled(
                text,
                if focused {
                    self.theme.focus()
                } else {
                    ratatui::style::Style::default()
                },
            ));
        }
        lines.push(Line::raw(""));
        lines.push(Line::styled(
            "a link · x unlink · j/k edge · h/l record · Esc",
            self.theme.muted(),
        ));
        if let Some((options, psel)) = &rel.picker {
            lines.push(Line::styled(
                format!(
                    "link → ◂ {} ▸ (Enter)",
                    options.get(*psel).map(|(_, l)| l.as_str()).unwrap_or("—")
                ),
                self.theme.focus(),
            ));
        }
        f.render_widget(Paragraph::new(lines), inner);
    }

    fn render_form(&self, f: &mut Frame, form: &Form) {
        use ratatui::layout::Rect;
        use ratatui::text::Span;
        use ratatui::widgets::{Block, BorderType, Borders, Clear};
        let area = f.area();
        let w = 48u16.min(area.width.saturating_sub(4));
        let h = (form.fields.len() as u16 + 5).min(area.height.saturating_sub(2));
        let rect = Rect {
            x: (area.width.saturating_sub(w)) / 2,
            y: (area.height.saturating_sub(h)) / 2,
            width: w,
            height: h,
        };
        f.render_widget(Clear, rect);
        let title = match &form.target {
            FormTarget::Entity {
                type_name,
                record_id: Some(_),
            } => format!(" edit {type_name} "),
            FormTarget::Entity {
                type_name,
                record_id: None,
            } => format!(" new {type_name} "),
            FormTarget::Plugin { name } => format!(" plugin {name} "),
        };
        let block = Block::default()
            .title(title)
            .title_style(self.theme.title())
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(self.theme.border(true))
            .style(self.theme.panel());
        let inner = block.inner(rect);
        f.render_widget(block, rect);

        let mut lines: Vec<Line> = Vec::new();
        for (i, field) in form.fields.iter().enumerate() {
            let focused = i == form.focus;
            let value = match &field.input {
                FieldInput::Text(t) => {
                    if focused {
                        format!("{t}▏")
                    } else {
                        t.clone()
                    }
                }
                FieldInput::Bool(b) => (if *b { "[x]" } else { "[ ]" }).to_string(),
                FieldInput::Choice { options, sel } => {
                    format!(
                        "◂ {} ▸",
                        options.get(*sel).map(String::as_str).unwrap_or("—")
                    )
                }
                FieldInput::Ref { options, sel, .. } => {
                    format!(
                        "◂ {} ▸",
                        options.get(*sel).map(|(_, l)| l.as_str()).unwrap_or("—")
                    )
                }
            };
            let req = if field.required { "*" } else { " " };
            let style = if focused {
                self.theme.focus()
            } else {
                ratatui::style::Style::default()
            };
            lines.push(Line::from(vec![
                Span::styled(format!("{req}{:<14} ", field.label), style),
                Span::styled(value, style),
            ]));
        }
        lines.push(Line::raw(""));
        let save_focus = form.focus == form.fields.len();
        lines.push(Line::styled(
            if save_focus {
                "[ Save ]  (Enter)"
            } else {
                "  Save    (↓ then Enter)"
            },
            if save_focus {
                self.theme.focus()
            } else {
                self.theme.muted()
            },
        ));
        if let Some(e) = &form.error {
            lines.push(Line::styled(
                format!("⚠ {e}"),
                self.theme.status(Severity::Error),
            ));
        }
        f.render_widget(Paragraph::new(lines), inner);
    }

    fn render_picker(&self, f: &mut Frame, picker: &Picker) {
        use ratatui::layout::Rect;
        use ratatui::widgets::{Block, BorderType, Borders, Clear};
        let area = f.area();
        let w = 34u16.min(area.width.saturating_sub(4));
        let h = (picker.items.len() as u16 + 2).min(area.height.saturating_sub(2));
        let rect = Rect {
            x: (area.width.saturating_sub(w)) / 2,
            y: (area.height.saturating_sub(h)) / 2,
            width: w,
            height: h,
        };
        f.render_widget(Clear, rect);
        let block = Block::default()
            .title(" add widget ")
            .title_style(self.theme.title())
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(self.theme.border(true))
            .style(self.theme.panel());
        let inner = block.inner(rect);
        f.render_widget(block, rect);
        let lines: Vec<Line> = picker
            .items
            .iter()
            .enumerate()
            .map(|(i, kind)| {
                if i == picker.sel {
                    Line::styled(format!("▸ {kind}"), self.theme.focus())
                } else {
                    Line::raw(format!("  {kind}"))
                }
            })
            .collect();
        f.render_widget(Paragraph::new(lines), inner);
    }
}

/// Run the console against the resolved server, on the given layout `profile`
/// (`None` = the default workspace). Loads the profile's saved layout (blank on
/// first run), drives the event loop with the async fetch layer, and saves the
/// layout on exit. Each profile has its own file + single-instance lock, so
/// several consoles can run side by side.
pub async fn run(url: Option<&str>, profile: Option<&str>) -> Result<()> {
    let client = Client::resolve(url);
    let path = layout_path(profile);
    // A named profile's directory may not exist yet — create it so the first
    // save succeeds.
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    // A brand-new profile (no layout file yet) opens the sample workspace.
    let first_run = !path.exists();
    let lock = persist::lock_path(&path);
    // Single-instance write-lock PER PROFILE: a second console on the SAME
    // profile runs read-only rather than clobbering its layout; different
    // profiles are independent and both writable (tiling.md §6).
    let have_write = persist::try_acquire(&lock);
    let loaded = persist::load(&path);
    // The sample workspace opens on a brand-new profile OR when a corrupt file
    // was set aside — a one-time corruption must not erase the layout forever
    // (the bad file is preserved as `tree.json.bad-N`; the note explains it).
    let tree = if first_run || loaded.recovered {
        default_layout()
    } else {
        loaded.tree
    };
    let mut app = App::new(tree);
    app.layout_path = path.clone();
    // Console behaviour settings, alongside the keybindings overlay. Absent is
    // not an error — the defaults stand, and nothing is ever scaffolded.
    {
        let s = super::settings::load(&quant::paths::config_dir());
        app.slide_ms = s.slide_ms;
        app.keys_height_pct = s.keys_height_pct;
    }
    // Overlay the operator's local keybindings (tiling.md §9a).
    let kb_path = quant::paths::config_dir()
        .join("console")
        .join("keybindings.json");
    if let Ok(text) = std::fs::read_to_string(&kb_path) {
        app.keymap.overlay(super::trie::load_bindings(&text));
    }
    // Load the trusted scripted (`.rhai`) widget plugins.
    app.trust = super::script::Trust::load();
    app.reload_scripts();
    app.read_only = loaded.read_only || !have_write;
    if let Some(note) = loaded.note {
        app.status = (note, Severity::Warn);
    } else if !have_write {
        app.status = (
            "layout read-only — another console owns it".into(),
            Severity::Warn,
        );
    }
    let mut fetcher = Fetcher::new(client.clone());

    // A panic in the draw/update path would otherwise leave the terminal in raw
    // mode on the alternate screen — no echo, no prompt, and the panic message
    // invisible. Restore first, then print.
    let prev_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = crossterm::execute!(std::io::stdout(), event::DisableMouseCapture);
        ratatui::restore();
        prev_hook(info);
    }));

    let mut terminal = ratatui::init();
    // Capture mouse events (tab clicks); disabled again on restore.
    let _ = crossterm::execute!(std::io::stdout(), event::EnableMouseCapture);
    let result = event_loop(&mut terminal, &mut app, &mut fetcher, client, url);
    let _ = crossterm::execute!(std::io::stdout(), event::DisableMouseCapture);
    ratatui::restore();

    // Persist the layout on exit unless read-only; release the lock if held.
    if !app.read_only {
        let _ = persist::save(&path, &app.tree);
    }
    if have_write {
        persist::release(&lock);
    }
    result
}

fn event_loop(
    terminal: &mut ratatui::DefaultTerminal,
    app: &mut App,
    fetcher: &mut Fetcher,
    mut client: Client,
    url: Option<&str>,
) -> Result<()> {
    let oops = crate::tui_plugin::oops;
    let mut last_refresh = Instant::now() - REFRESH; // fetch immediately
    let mut last_reconnect = Instant::now();
    let mut reconnecting = false; // showing the "reconnecting…" status
    let mut last_tick = Instant::now();
    loop {
        if app.dirty {
            app.refresh_form_refs(); // fill reference pickers from fresh data
            app.sync_store(); // widget instances mirror the tree before drawing
            app.update_selection(); // publish the focused record for Detail panes
            terminal.draw(|f| app.render(f)).map_err(oops)?;
            app.dirty = false;
        }
        // Advance self-updating widgets (the mock stream) on the shortest
        // cadence any of them asked for. Costs nothing when none animates.
        if let Some(every) = app.tick_due() {
            if last_tick.elapsed() >= every {
                app.tick_widgets();
                last_tick = Instant::now();
            }
        }
        // Schedule fetches for the visible widgets on the idle cadence.
        if last_refresh.elapsed() >= REFRESH {
            fetcher.request(&app.data_needs());
            last_refresh = Instant::now();
        }
        // Fold any completed fetches — a success proves reachability and
        // re-renders.
        if fetcher.drain(&mut app.snapshot) {
            app.dirty = true;
            app.last_ok = Some(Instant::now());
            // Fresh data proves we're back — clear the sticky "reconnecting…"
            // banner (it otherwise lingers after the server returns), but don't
            // bury an error the operator raised during the window.
            if reconnecting {
                if app.status.1 != Severity::Error {
                    app.status = ("reconnected".into(), Severity::Ok);
                }
                reconnecting = false;
            }
            // Fresh data: let widgets raise effects (grid alert rules, listener
            // actions). Route each through `dispatch_request` so an alert
            // becomes a log/notifier effect while a listener `write` opens the
            // operator confirm — never a silent apply and never a silent drop.
            let raised = app.poll_widgets();
            for req in raised {
                app.dispatch_request(req);
            }
        }
        // Reconnect: while unreachable, periodically re-resolve the client so a
        // restarted server (with a fresh session token) is picked up, then
        // re-fetch immediately with it.
        let unreachable = match app.last_ok {
            Some(t) => t.elapsed() > STALE,
            None => app.started.elapsed() > GRACE,
        };
        if unreachable && last_reconnect.elapsed() >= RECONNECT {
            client = Client::resolve(url);
            fetcher.set_client(client.clone());
            last_refresh = Instant::now() - REFRESH; // fetch now with the fresh client
            last_reconnect = Instant::now();
            // Banner only a genuine RECONNECT (we were connected before) — a
            // slow first-ever connect isn't a reconnection. The client is still
            // re-resolved either way so an initially-down server is retried.
            if app.last_ok.is_some() {
                app.status = ("reconnecting…".into(), Severity::Warn);
                reconnecting = true;
            }
            app.dirty = true;
        }
        // While a panel is sliding, poll briefly so the animation advances on
        // its own; otherwise wait the full interval and stay idle.
        let wait = if app.animating() {
            // A sliding panel needs a frame per step. Without this the loop
            // spun at 62Hz drawing NOTHING: `dirty` was set once when the panel
            // opened, so it appeared as a one-row sliver and only reached full
            // height when an unrelated redraw happened to land.
            app.dirty = true;
            Duration::from_millis(16)
        } else {
            POLL
        };
        if event::poll(wait).map_err(oops)? {
            match event::read().map_err(oops)? {
                Event::Key(k) if k.kind != KeyEventKind::Release => app.handle_key(k),
                Event::Mouse(m) => match m.kind {
                    event::MouseEventKind::Down(event::MouseButton::Left) => {
                        app.handle_mouse(m.column, m.row);
                    }
                    event::MouseEventKind::ScrollUp => app.handle_scroll(m.column, m.row, true),
                    event::MouseEventKind::ScrollDown => app.handle_scroll(m.column, m.row, false),
                    _ => {}
                },
                Event::Resize(..) => app.dirty = true,
                _ => {}
            }
        }
        // Execute the effects widgets requested (the write path). A mutation
        // forces an immediate refetch so the change shows.
        for req in app.take_effects() {
            run_effect(app, &client, req, &mut last_refresh, &mut *fetcher);
        }
        if app.quit {
            return Ok(());
        }
    }
}

/// Perform one widget effect request (I/O lives here, not in widgets).
fn run_effect(
    app: &mut App,
    client: &Client,
    req: super::widget::Request,
    last_refresh: &mut Instant,
    fetcher: &mut super::fetch::Fetcher,
) {
    use super::widget::Request;
    app.dirty = true;
    match req {
        // New/Edit open the form, Submit sets status, SetConfig writes the tree
        // — all handled in the app, never reaching here.
        Request::New { .. }
        | Request::Edit { .. }
        | Request::Submit { .. }
        | Request::SetConfig { .. }
        | Request::ScriptWrite { .. } => {}
        // A script asking to show the bindings. Read-only, so it applies
        // directly — there is nothing here for an operator to approve.
        Request::ShowKeys => app.show_keys(),
        // A fired alert routes to BOTH the console log (Notices widget) and the
        // server notifier.
        Request::Alert {
            source,
            severity,
            message,
        } => {
            app.push_alert(&source, &severity, &message);
            let _ = block_on(client.notify(&severity, &source, &message));
        }
        Request::Delete { id, .. } => match block_on(client.delete_record(&id)) {
            Ok(()) => {
                app.status = (format!("deleted {id}"), Severity::Ok);
                *last_refresh = Instant::now() - REFRESH;
                fetcher.invalidate();
            }
            Err(e) => app.status = (e.to_string(), Severity::Error),
        },
        Request::Save {
            type_name,
            record_id,
            props,
        } => {
            let result = match &record_id {
                Some(id) => block_on(client.update_record(id, &props)),
                None => block_on(client.create_record(&type_name, &props)),
            };
            match result {
                Ok(_) => {
                    app.status = (
                        if record_id.is_some() {
                            "saved"
                        } else {
                            "created"
                        }
                        .to_string(),
                        Severity::Ok,
                    );
                    *last_refresh = Instant::now() - REFRESH;
                    fetcher.invalidate();
                }
                Err(e) => app.status = (e.to_string(), Severity::Error),
            }
        }
        Request::EditPlugin { name } => {
            // Fetch the effective override, find the descriptor, open the form.
            let over = block_on(client.fetch_route(&format!("/plugins/{name}/override")))
                .unwrap_or(serde_json::Value::Null);
            let descriptor = app
                .snapshot
                .get("/plugins")
                .and_then(|v| v.get("plugins"))
                .and_then(|v| v.as_array())
                .and_then(|ps| {
                    ps.iter()
                        .find(|p| p.get("name").and_then(|n| n.as_str()) == Some(name.as_str()))
                })
                .cloned()
                .unwrap_or(serde_json::Value::Null);
            app.form = Some(Form::build_plugin(&name, &descriptor, &over));
        }
        Request::SavePlugin {
            name,
            enabled,
            config,
        } => {
            let body = serde_json::json!({ "enabled": enabled, "config": config, "secrets": {} });
            match block_on(client.put_plugin_override(&name, &body)) {
                Ok(_) => {
                    app.status = (format!("saved plugin {name}"), Severity::Ok);
                    *last_refresh = Instant::now() - REFRESH;
                    fetcher.invalidate();
                }
                Err(e) => app.status = (e.to_string(), Severity::Error),
            }
        }
        Request::Relations { type_name, id } => {
            app.relations = Some(build_relations(app, client, &type_name, &id));
        }
        Request::Link { from, edge, to } => {
            match block_on(client.relate(&from, &edge, &to, true)) {
                Ok(()) => {
                    app.status = ("linked".into(), Severity::Ok);
                    refresh_relations(app, client);
                }
                Err(e) => app.status = (e.to_string(), Severity::Error),
            }
        }
        Request::Unlink { from, edge, to } => {
            match block_on(client.relate(&from, &edge, &to, false)) {
                Ok(()) => {
                    app.status = ("unlinked".into(), Severity::Ok);
                    refresh_relations(app, client);
                }
                Err(e) => app.status = (e.to_string(), Severity::Error),
            }
        }
    }
}

/// Re-fetch the related records for the open relations view (after a
/// link/unlink), preserving the cursor.
fn refresh_relations(app: &mut App, client: &Client) {
    let Some(rel) = &app.relations else { return };
    let id = rel.record_id.clone();
    let meta: Vec<(String, String)> = rel
        .edges
        .iter()
        .map(|e| (e.edge.clone(), e.target_type.clone()))
        .collect();
    let new_edges: Vec<EdgeRow> = meta
        .into_iter()
        .map(|(edge, target_type)| {
            let related = block_on(client.related(&id, &edge))
                .ok()
                .and_then(|v| v.get("related").and_then(|a| a.as_array()).cloned())
                .unwrap_or_default()
                .iter()
                .map(|e| {
                    (
                        e.get("id")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string(),
                        super::widget::entity_label(e),
                    )
                })
                .collect();
            EdgeRow {
                edge,
                target_type,
                related,
            }
        })
        .collect();
    if let Some(rel) = &mut app.relations {
        let n = rel
            .edges
            .get(rel.edge_sel)
            .map(|e| e.related.len())
            .unwrap_or(0);
        rel.edges = new_edges;
        rel.rel_sel = rel.rel_sel.min(n.saturating_sub(1));
    }
}

/// Build the relations view: the type's relation edges (from the schema in the
/// snapshot) + the records linked on each (fetched now). Also pre-fetches each
/// edge's target-type records into the snapshot so the link picker can offer
/// them.
fn build_relations(app: &mut App, client: &Client, type_name: &str, id: &str) -> RelationsView {
    let defs = app
        .snapshot
        .get("/entity/types")
        .and_then(|v| v.get("types"))
        .and_then(|v| v.as_array())
        .and_then(|ts| {
            ts.iter()
                .find(|t| t.get("name").and_then(|n| n.as_str()) == Some(type_name))
        })
        .and_then(|t| t.get("relations"))
        .and_then(|r| r.as_array())
        .cloned()
        .unwrap_or_default();
    let mut edges = Vec::new();
    for d in &defs {
        let edge = d
            .get("edge")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let target_type = d
            .get("target_type")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let related = block_on(client.related(id, &edge))
            .ok()
            .and_then(|v| v.get("related").and_then(|a| a.as_array()).cloned())
            .unwrap_or_default()
            .iter()
            .map(|e| {
                (
                    e.get("id")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string(),
                    super::widget::entity_label(e),
                )
            })
            .collect();
        // Pre-fetch the target type's records for the link picker.
        if let Ok(v) = block_on(client.fetch_route(&format!("/entity/of/{target_type}"))) {
            app.snapshot.insert(format!("/entity/of/{target_type}"), v);
        }
        edges.push(EdgeRow {
            edge,
            target_type,
            related,
        });
    }
    let record_label = app
        .snapshot
        .get(&format!("/entity/of/{type_name}"))
        .and_then(|v| v.get("entities"))
        .and_then(|v| v.as_array())
        .and_then(|es| {
            es.iter()
                .find(|e| e.get("id").and_then(|i| i.as_str()) == Some(id))
        })
        .map(super::widget::entity_label)
        .unwrap_or_else(|| id.to_string());
    RelationsView {
        record_id: id.to_string(),
        record_label,
        edges,
        edge_sel: 0,
        rel_sel: 0,
        picker: None,
    }
}

/// Run a future to completion on the current runtime without blocking it (the
/// UI thread briefly parks; writes are infrequent).
fn block_on<F: std::future::Future>(fut: F) -> F::Output {
    tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(fut))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEventKind, KeyEventState, KeyModifiers};
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    fn key(code: KeyCode, ctrl: bool) -> KeyEvent {
        KeyEvent {
            code,
            modifiers: if ctrl {
                KeyModifiers::CONTROL
            } else {
                KeyModifiers::NONE
            },
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        }
    }

    fn sample_app() -> App {
        let tree = Tile::split(
            SplitLayout::Tabbed,
            vec![Tile::leaf("bots").named("monitor")],
        );
        let mut app = App::new(tree);
        app.snapshot.insert(
            "/bots",
            serde_json::json!({"bots":[{"name":"band1","instrument":"BTC-USD","state":"RUNNING","position":"0.02"}]}),
        );
        app
    }

    fn frame(app: &mut App, w: u16, h: u16) -> String {
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| app.render(f)).unwrap();
        let buf = term.backend().buffer().clone();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn renders_tab_and_widget_rows() {
        let mut app = sample_app();
        let f = frame(&mut app, 100, 16);
        assert!(f.contains("MONITOR"), "tab strip (uppercase): {f}");
        assert!(
            f.contains("band1") && f.contains("RUNNING"),
            "widget rows: {f}"
        );
    }

    #[test]
    fn ctrl_w_v_splits_via_picker_and_focus_moves() {
        let mut app = sample_app();
        app.handle_key(key(KeyCode::Char('w'), true));
        assert!(app.pending.is_active(), "Ctrl-w pending");
        app.handle_key(key(KeyCode::Char('v'), false)); // split cols -> picker
        assert!(app.picker.is_some(), "split opens the picker");
        let first = widget::catalog()[0].to_string();
        app.handle_key(key(KeyCode::Enter, false)); // pick the first catalog item
                                                    // the tab now holds a Cols split; focus on the newly placed widget
        assert!(matches!(app.tree.focused_leaf(),
            Some(Tile::Leaf { widget, .. }) if widget.kind == first));
        // Ctrl-w h focuses left -> a different node
        let before = app.tree.focused_leaf().map(Tile::id);
        app.handle_key(key(KeyCode::Char('w'), true));
        app.handle_key(key(KeyCode::Char('h'), false));
        assert_ne!(app.tree.focused_leaf().map(Tile::id), before, "focus moved");
    }

    #[test]
    fn plugin_form_builds_from_descriptor_and_splits_enabled_on_save() {
        // descriptor with an enabled flag, a string field, an enum, a secret
        let descriptor = serde_json::json!({
            "name":"coinbase","enabled":true,
            "fields":[
                {"key":"base_url","type":"string","required":true},
                {"key":"tier","type":"enum","options":["a","b"]},
                {"key":"api_key","type":"secret","secretRef":"cb.key"}
            ]
        });
        let over = serde_json::json!({"enabled":true,"config":{"base_url":"https://x","tier":"b"}});
        let form = Form::build_plugin("coinbase", &descriptor, &over);
        // enabled synthetic + 3 fields
        assert_eq!(form.fields.len(), 4);
        assert!(matches!(form.fields[0].input, FieldInput::Bool(true)));
        assert!(matches!(&form.fields[1].input, FieldInput::Text(t) if t == "https://x"));
        assert!(matches!(
            &form.fields[2].input,
            FieldInput::Choice { sel: 1, .. }
        ));
        assert!(form.fields[3].readonly, "secret is read-only");
        // collect skips the secret; enabled stays in props (save splits it out)
        let props = form.collect().unwrap();
        assert_eq!(props["enabled"], serde_json::json!(true));
        assert_eq!(props["base_url"], serde_json::json!("https://x"));
        assert!(props.get("api_key").is_none(), "secret not collected");
    }

    #[test]
    fn plugins_widget_lists_and_edits() {
        use super::widget::{PluginsWidget, Widget};
        let mut snap = Snapshot::default();
        snap.insert(
            "/plugins",
            serde_json::json!({"plugins":[
                {"name":"coinbase","kind":"DataSource","enabled":true},
                {"name":"kraken","kind":"DataSource","enabled":false}
            ]}),
        );
        let mut w = PluginsWidget::new();
        let rows = w.view(&snap);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].cells[2].text, "on");
        assert_eq!(rows[1].cells[2].text, "off");
        // Enter → EditPlugin for the first
        use crossterm::event::KeyCode;
        let ch = |c| Chord {
            code: c,
            ctrl: false,
            alt: false,
        };
        assert_eq!(
            w.on_key(ch(KeyCode::Enter), &snap),
            super::widget::KeyOutcome::Effect(vec![super::widget::Request::EditPlugin {
                name: "coinbase".into()
            }])
        );
    }

    #[test]
    fn resize_mode_enters_resizes_and_esc_exits() {
        let mut app = App::new(Tile::split(
            SplitLayout::Cols,
            vec![Tile::leaf("bots"), Tile::leaf("runs")],
        ));
        assert_eq!(app.mode, "normal");
        // Ctrl-w r → resize mode
        app.handle_key(key(KeyCode::Char('w'), true));
        app.handle_key(key(KeyCode::Char('r'), false));
        assert_eq!(app.mode, "resize");
        let f = frame(&mut app, 100, 16);
        assert!(f.contains("-- RESIZE --"), "mode indicator: {f}");
        // 'l' grows width in resize mode (not a normal-mode binding)
        let before = if let Tile::Split { weights, .. } = &app.tree {
            weights[0]
        } else {
            0
        };
        app.handle_key(key(KeyCode::Char('l'), false));
        let after = if let Tile::Split { weights, .. } = &app.tree {
            weights[0]
        } else {
            0
        };
        assert!(after > before, "resize grew width: {before} -> {after}");
        // Esc returns to normal
        app.handle_key(key(KeyCode::Esc, false));
        assert_eq!(app.mode, "normal");
    }

    #[test]
    fn ctrl_w_n_opens_picker_and_places_chosen_widget() {
        let mut app = sample_app();
        app.handle_key(key(KeyCode::Char('w'), true));
        app.handle_key(key(KeyCode::Char('n'), false)); // add → picker opens
        assert!(app.picker.is_some());
        let f = frame(&mut app, 100, 16);
        assert!(f.contains("add widget"), "picker overlay: {f}");
        // walk down to the "runs" catalog entry, then place it
        let target = "runs";
        let idx = widget::catalog().iter().position(|k| *k == target).unwrap();
        for _ in 0..idx {
            app.handle_key(key(KeyCode::Char('j'), false));
        }
        app.handle_key(key(KeyCode::Enter, false));
        assert!(app.picker.is_none(), "picker closed");
        // a 'runs' leaf was added beside the original 'bots'
        let mut kinds = Vec::new();
        fn walk(t: &Tile, out: &mut Vec<String>) {
            match t {
                Tile::Leaf { widget, .. } => out.push(widget.kind.clone()),
                Tile::Split { children, .. } => children.iter().for_each(|c| walk(c, out)),
            }
        }
        walk(&app.tree, &mut kinds);
        assert!(
            kinds.contains(&target.to_string()),
            "placed runs: {kinds:?}"
        );
    }

    #[test]
    fn scroll_over_the_tab_strip_cycles_tabs() {
        let tree = Tile::split(
            SplitLayout::Tabbed,
            vec![
                Tile::leaf("bots").named("one"),
                Tile::leaf("runs").named("two"),
            ],
        );
        let mut app = App::new(tree);
        let _ = frame(&mut app, 80, 12); // populate tab hitboxes
        assert!(matches!(&app.tree, Tile::Split { focused: 0, .. }));
        // A wheel-down on the tab strip advances to the next tab.
        let (x0, _, y, _) = app.tab_hits[0];
        app.handle_scroll(x0, y, false);
        assert!(matches!(&app.tree, Tile::Split { focused: 1, .. }));
        app.handle_scroll(x0, y, true);
        assert!(matches!(&app.tree, Tile::Split { focused: 0, .. }));
    }

    #[test]
    fn script_write_is_confirmed_before_applying() {
        let mut app = sample_app();
        let req = || super::widget::Request::ScriptWrite {
            source: "watch".into(),
            type_name: "note".into(),
            id: None,
            props: serde_json::json!({"text": "hi"}),
        };
        // A script write opens a confirm, not an immediate write.
        app.dispatch_request(req());
        assert!(app.confirm.is_some(), "opens a confirm modal");
        assert!(app.take_effects().is_empty(), "nothing applied yet");
        // Deny → dropped, no write.
        app.confirm_key(KeyCode::Char('n'));
        assert!(app.confirm.is_none());
        assert!(app.take_effects().is_empty(), "denied → no write");
        // Approve → a Save effect (the server-validated create) is queued.
        app.dispatch_request(req());
        app.confirm_key(KeyCode::Char('y'));
        assert!(app.confirm.is_none());
        let effects = app.take_effects();
        assert_eq!(effects.len(), 1);
        assert!(matches!(
            &effects[0],
            super::widget::Request::Save { type_name, record_id: None, .. } if type_name == "note"
        ));
    }

    #[test]
    fn double_click_opens_a_record() {
        // A records widget; a double-click on a row opens its edit form.
        let mut spec = WidgetSpec::new("records");
        spec.config
            .insert("type".into(), serde_json::json!("trader"));
        let tree = Tile::split(
            SplitLayout::Tabbed,
            vec![Tile::Leaf {
                id: Tile::leaf("x").id(),
                name: None,
                widget: spec,
            }],
        );
        let mut app = App::new(tree);
        app.snapshot.insert(
            "/entity/of/trader",
            serde_json::json!({"entities":[{"id":"entity:a1","props":{"name":"Ada"}}]}),
        );
        app.snapshot.insert(
            "/entity/types",
            serde_json::json!({"types":[{"name":"trader","properties":[]}]}),
        );
        let _ = frame(&mut app, 60, 12); // populate leaf hitboxes
        let hit = app.leaf_hits[0];
        // First click selects the row; second (quick) click opens the edit form.
        app.handle_mouse(hit.inner.x + 1, hit.inner.y + 1);
        assert!(app.form.is_none(), "single click doesn't open");
        app.handle_mouse(hit.inner.x + 1, hit.inner.y + 1);
        assert!(app.form.is_some(), "double click opens the edit form");
    }

    #[test]
    fn clicking_a_pane_focuses_it() {
        // A cols split of two leaves; click the second pane → focus moves to it.
        let tree = Tile::split(
            SplitLayout::Tabbed,
            vec![Tile::split(
                SplitLayout::Cols,
                vec![Tile::leaf("bots"), Tile::leaf("runs")],
            )],
        );
        let mut app = App::new(tree);
        let _ = frame(&mut app, 100, 12); // render populates leaf_hits
        let first = app.tree.focused_leaf().map(Tile::id);
        // The rightmost leaf box is the second column.
        let hit = *app
            .leaf_hits
            .iter()
            .max_by_key(|h| h.outer.x)
            .expect("two leaf hitboxes");
        app.handle_mouse(hit.outer.x + 2, hit.outer.y + 2);
        assert_ne!(
            app.tree.focused_leaf().map(Tile::id),
            first,
            "focus moved to the clicked pane"
        );
    }

    /// Ctrl-C must quit from ANY state. In raw mode the terminal delivers no
    /// SIGINT — Ctrl-C is just a key event — so an app that does not handle it
    /// ignores the one keystroke every operator reaches for.
    /// The DATA and SCRIPTS tabs must show the widget's REAL source and
    /// listener. `Grid::config_json` emits only the rules it owns
    /// (hidden/columns/filters/highlights/alerts) — `type` and `script` live on
    /// the leaf — so passing only the grid's half left both tabs permanently
    /// reading "no source" / "no script attached". (The original test missed it
    /// by hand-building a config shape no widget produces.)
    #[test]
    fn the_modal_shows_the_widgets_real_source_and_script() {
        let mut spec = spec_from_pick("table:trader");
        spec.config
            .insert("script".into(), serde_json::json!("viewshape"));
        let tree = Tile::split(
            SplitLayout::Tabbed,
            vec![Tile::Leaf {
                id: Tile::leaf("x").id(),
                name: None,
                widget: spec,
            }],
        );
        let mut app = App::new(tree);
        app.handle_key(key(KeyCode::Char('e'), false)); // edit mode → modal opens

        let data = frame(&mut app, 90, 26);
        assert!(
            data.contains("trader"),
            "DATA names the real source, not a placeholder: {data}"
        );
        // →→→ to the SCRIPTS tab.
        for _ in 0..3 {
            app.handle_key(key(KeyCode::Right, false));
        }
        let scripts = frame(&mut app, 90, 26);
        assert!(
            scripts.contains("viewshape"),
            "SCRIPTS names the attached listener: {scripts}"
        );
    }

    /// The feature as asked for: entering edit mode opens the config modal
    /// floating over the layout; leaving edit mode closes it. Because the modal
    /// is DERIVED from the widget's mode, the two can never disagree.
    #[test]
    fn the_config_editor_hosts_inline_by_default_and_floats_on_demand() {
        let tree = Tile::split(
            SplitLayout::Tabbed,
            vec![Tile::Leaf {
                id: Tile::leaf("x").id(),
                name: None,
                widget: spec_from_pick("table:trader"),
            }],
        );
        let mut app = App::new(tree);
        app.snapshot.insert(
            "/entity/of/trader",
            serde_json::json!({"entities":[{"id":"entity:a1","props":{"state":"RUNNING"}}]}),
        );
        app.handle_key(key(KeyCode::Char('e'), false));
        let _ = frame(&mut app, 90, 26);
        assert_eq!(app.config_host, super::super::config_modal::Host::Inline);
        // Inline: the editor occupies the pane, so it starts at the pane's own
        // left edge rather than somewhere in the middle of the screen.
        let inline_x = app.config_tab_hits[0].0;

        app.handle_key(key(KeyCode::Char('E'), false));
        let _ = frame(&mut app, 90, 26);
        assert_eq!(app.config_host, super::super::config_modal::Host::Float);
        let float_x = app.config_tab_hits[0].0;
        assert!(
            float_x > inline_x,
            "floating is centred, inline hugs the pane ({float_x} vs {inline_x})"
        );

        // It toggles back, and the tabs stay clickable in BOTH hosts — one
        // editor, two frames.
        app.handle_key(key(KeyCode::Char('E'), false));
        let _ = frame(&mut app, 90, 26);
        assert_eq!(app.config_host, super::super::config_modal::Host::Inline);
        let (x0, _, y, _) = *app
            .config_tab_hits
            .iter()
            .find(|(.., t)| *t == super::super::config_modal::Tab::Scripts)
            .expect("a SCRIPTS tab");
        app.handle_mouse(x0, y);
        assert_eq!(app.config_tab, super::super::config_modal::Tab::Scripts);
    }

    #[test]
    fn the_key_overlay_never_covers_the_input_bar_and_is_capped() {
        let mut app = sample_app();
        app.slide_ms = 0; // about geometry, not motion
        app.show_keys();

        let top_of = |f: &str| -> usize {
            f.lines()
                .position(|l| l.contains("help ·"))
                .expect("the overlay is drawn")
        };
        let f = frame(&mut app, 100, 30);
        let lines: Vec<String> = f.lines().map(str::to_string).collect();
        // The LAST line is the status/input bar and must be untouched — the
        // operator has to be able to see what they are typing.
        assert!(
            !lines.last().expect("a bar line").contains("help"),
            "the overlay must not reach the input bar: {:?}",
            lines.last()
        );
        // Capped: it starts far enough down that the app is never fully
        // hidden. 30 rows, 75% => it may not begin above row ~7.
        let big = top_of(&f);
        assert!(
            big >= 30 - (30 * app.keys_height_pct as usize / 100) - 1,
            "began at row {big}, above the {}% cap",
            app.keys_height_pct
        );

        // The cap is a setting, not a hard-coded taste: a smaller one starts
        // the overlay lower down.
        app.keys_height_pct = 25;
        let small = top_of(&frame(&mut app, 100, 30));
        assert!(small > big, "a lower cap starts lower ({small} vs {big})");
    }

    #[test]
    fn the_key_overlay_slides_up_and_lists_the_active_bindings() {
        let mut app = sample_app();
        let closed = frame(&mut app, 80, 24);
        assert!(!closed.contains("help ·"), "closed by default");

        app.show_keys();
        assert!(app.animating(), "a fresh open is still sliding");
        // Mid-slide it is anchored to the bottom, not centred.
        let mid = frame(&mut app, 80, 24);
        assert!(mid.contains("help ·") || app.animating(), "{mid}");

        // Once settled it lists the bindings ACTIVE in the current mode, and
        // the command line, which is an affordance rather than a binding.
        app.keys_since = Some(Instant::now() - Duration::from_millis(app.slide_ms as u64 + 50));
        assert!(!app.animating(), "the slide finishes");
        let open = frame(&mut app, 80, 24);
        assert!(open.contains("help ·"), "{open}");
        assert!(open.contains("command line"), "{open}");
        for (keys, _) in app.keymap.help(&app.mode).into_iter().take(3) {
            assert!(open.contains(&keys), "binding {keys} listed: {open}");
        }

        // Any interaction dismisses it, and the clock is cleared with it — a
        // stale open-time would make the next open skip its animation.
        app.handle_key(key(KeyCode::Char('j'), false));
        assert!(app.keys_since.is_none(), "the slide clock is reset");
        let after = frame(&mut app, 80, 24);
        assert!(!after.contains("help ·"), "{after}");
    }

    #[test]
    fn a_global_search_command_filters_the_focused_widget() {
        let mut app = sample_app();
        // Widgets are instantiated into the store on the first render.
        let _ = frame(&mut app, 90, 26);
        // `:search` reaches whatever is focused, through the one grid accessor.
        app.run_command("search RUNNING");
        let id = app.tree.focused_leaf().map(Tile::id).expect("a focus");
        assert_eq!(
            app.store
                .get_mut(&id)
                .and_then(|w| w.grid_mut())
                .map(|g| g.query().to_string()),
            Some("RUNNING".to_string())
        );
        assert!(app.status.0.contains("RUNNING"), "{}", app.status.0);

        // No term clears it, rather than searching for the empty string.
        app.run_command("search");
        assert_eq!(
            app.store
                .get_mut(&id)
                .and_then(|w| w.grid_mut())
                .map(|g| g.query().to_string()),
            Some(String::new())
        );

        // The alias is the same command, not a second implementation.
        app.run_command("s STOP");
        assert_eq!(
            app.store
                .get_mut(&id)
                .and_then(|w| w.grid_mut())
                .map(|g| g.query().to_string()),
            Some("STOP".to_string())
        );

        // A multi-word term survives being split and rejoined.
        app.run_command("search two words");
        assert_eq!(
            app.store
                .get_mut(&id)
                .and_then(|w| w.grid_mut())
                .map(|g| g.query().to_string()),
            Some("two words".to_string())
        );
    }

    /// Commands and bindings share one namespace: a binding whose action names
    /// a command runs that command.
    #[test]
    fn a_key_binding_can_name_a_command() {
        let mut app = sample_app();
        app.keymap.overlay(super::super::trie::load_bindings(
            r#"[{"mode":"normal","keys":"ctrl-f","action":"search"}]"#,
        ));
        app.handle_key(KeyEvent::new(
            KeyCode::Char('f'),
            crossterm::event::KeyModifiers::CONTROL,
        ));
        assert!(
            app.status.0.contains("search"),
            "the binding ran the command: {}",
            app.status.0
        );

        // A binding naming nothing is REPORTED — a silent no-op key would look
        // like a broken keyboard.
        app.keymap.overlay(super::super::trie::load_bindings(
            r#"[{"mode":"normal","keys":"ctrl-g","action":"nonsense"}]"#,
        ));
        app.handle_key(KeyEvent::new(
            KeyCode::Char('g'),
            crossterm::event::KeyModifiers::CONTROL,
        ));
        assert!(app.status.0.contains("nonsense"), "{}", app.status.0);
    }

    #[test]
    fn an_unknown_command_points_at_the_listing() {
        let mut app = sample_app();
        app.run_command("frobnicate");
        assert!(app.status.0.contains("unknown command"), "{}", app.status.0);
        assert!(app.status.0.contains(":commands"), "{}", app.status.0);
        // ...and the listing itself covers the whole registry.
        app.run_command("commands");
        for c in super::super::command::ALL {
            assert!(app.status.0.contains(c.name), "{} listed", c.name);
        }
    }

    #[test]
    fn the_find_palette_searches_panes_and_widgets_and_navigates() {
        let mut app = sample_app();
        app.slide_ms = 0;
        let _ = frame(&mut app, 100, 30);

        app.open_find("");
        let all = app.find_matches();
        assert!(
            all.iter().any(|i| matches!(i, FindItem::Pane { .. })),
            "open panes are findable"
        );
        assert!(
            all.iter().any(|i| matches!(i, FindItem::Widget { .. })),
            "placeable widgets are findable"
        );

        // Typing filters, case-insensitively, and the drawer shows the result.
        let target = all
            .iter()
            .find_map(|i| match i {
                FindItem::Pane { label, id } => Some((label.clone(), *id)),
                _ => None,
            })
            .expect("a pane");
        for c in target.0.to_uppercase().chars() {
            app.handle_key(key(KeyCode::Char(c), false));
        }
        let shown = frame(&mut app, 100, 30);
        assert!(shown.contains("find ·"), "drawn in the drawer: {shown}");
        assert!(
            app.find_matches().iter().any(|i| i.label() == target.0),
            "case-insensitive match"
        );

        // Enter NAVIGATES to it and closes the palette.
        app.handle_key(key(KeyCode::Enter, false));
        assert!(app.find.is_none(), "closed on select");
        assert_eq!(
            app.tree.focused_leaf().map(Tile::id),
            Some(target.1),
            "the app navigated to the selection"
        );
    }

    #[test]
    fn selecting_a_widget_places_it_and_focuses_it() {
        let mut app = sample_app();
        app.slide_ms = 0;
        let _ = frame(&mut app, 100, 30);
        let before = app.tree.focused_leaf().map(Tile::id);

        app.open_find("");
        // Select the first WIDGET entry.
        let matches = app.find_matches();
        let idx = matches
            .iter()
            .position(|i| matches!(i, FindItem::Widget { .. }))
            .expect("a widget entry");
        app.find.as_mut().unwrap().sel = idx;
        app.handle_key(key(KeyCode::Enter, false));

        assert!(app.find.is_none());
        let after = app.tree.focused_leaf().map(Tile::id);
        assert_ne!(after, before, "focus moved to the newly placed widget");
    }

    /// The palette is a text prompt: keys must not leak into bindings, and Esc
    /// closes it without acting.
    #[test]
    fn the_palette_owns_its_keys_and_esc_cancels() {
        let mut app = sample_app();
        app.slide_ms = 0;
        let _ = frame(&mut app, 100, 30);
        let before = app.tree.focused_leaf().map(Tile::id);

        app.open_find("");
        // 'q' would quit if it leaked to the binding layer.
        app.handle_key(key(KeyCode::Char('q'), false));
        assert!(!app.quit, "typing does not fire bindings");
        assert_eq!(app.find.as_ref().map(|f| f.query.as_str()), Some("q"));

        app.handle_key(key(KeyCode::Backspace, false));
        assert_eq!(app.find.as_ref().map(|f| f.query.as_str()), Some(""));

        app.handle_key(key(KeyCode::Esc, false));
        assert!(app.find.is_none(), "esc closes");
        assert_eq!(app.tree.focused_leaf().map(Tile::id), before, "no action");
    }

    #[test]
    fn the_config_editor_stays_open_while_a_rule_prompt_is_typed() {
        let tree = Tile::split(
            SplitLayout::Tabbed,
            vec![Tile::Leaf {
                id: Tile::leaf("x").id(),
                name: None,
                widget: spec_from_pick("table:trader"),
            }],
        );
        let mut app = App::new(tree);
        app.handle_key(key(KeyCode::Char('e'), false));
        let open = frame(&mut app, 90, 26);
        assert!(open.contains("config"), "editor opens: {open}");

        // `f` starts a filter prompt. The grid reports "filter?" rather than
        // "edit" so the title can say what is being typed — the editor used to
        // disappear here, leaving the operator typing a rule blind.
        app.handle_key(key(KeyCode::Char('f'), false));
        let prompting = frame(&mut app, 90, 26);
        assert!(
            prompting.contains("config"),
            "the editor stays open while the rule is typed: {prompting}"
        );

        // Esc ends the prompt, still in edit mode, still open.
        app.handle_key(key(KeyCode::Esc, false));
        let after = frame(&mut app, 90, 26);
        assert!(after.contains("config"), "{after}");
    }

    #[test]
    fn clicking_a_config_modal_tab_selects_it() {
        let tree = Tile::split(
            SplitLayout::Tabbed,
            vec![Tile::Leaf {
                id: Tile::leaf("x").id(),
                name: None,
                widget: spec_from_pick("table:trader"),
            }],
        );
        let mut app = App::new(tree);
        app.handle_key(key(KeyCode::Char('e'), false));
        let _ = frame(&mut app, 90, 26); // draw once so the hit map exists
        assert!(!app.config_tab_hits.is_empty(), "tabs are hit-tested");

        // Clicking ALERTS selects it — reachable with the mouse alone, without
        // knowing the keyboard binding.
        let (x0, _, y, _) = *app
            .config_tab_hits
            .iter()
            .find(|(.., t)| *t == super::super::config_modal::Tab::Alerts)
            .expect("an ALERTS tab");
        app.handle_mouse(x0, y);
        assert_eq!(app.config_tab, super::super::config_modal::Tab::Alerts);
        let shown = frame(&mut app, 90, 26);
        assert!(shown.contains("ALERTS"), "{shown}");

        // A click elsewhere in the modal changes nothing — the tree behind it
        // stays inert, which is what the modal guard is for.
        let before = app.config_tab;
        app.handle_mouse(x0, y + 5);
        assert_eq!(app.config_tab, before, "only the tab strip is clickable");
    }

    #[test]
    fn the_editor_covers_the_pane_inline_and_reveals_it_when_floated() {
        let mut spec = spec_from_pick("table:trader");
        spec.config.insert("filters".into(), serde_json::json!([]));
        let tree = Tile::split(
            SplitLayout::Tabbed,
            vec![Tile::Leaf {
                id: Tile::leaf("x").id(),
                name: None,
                widget: spec,
            }],
        );
        let mut app = App::new(tree);
        app.snapshot.insert(
            "/entity/of/trader",
            serde_json::json!({"entities":[{"id":"entity:a1","props":{"state":"RUNNING"}}]}),
        );
        let normal = frame(&mut app, 90, 26);
        assert!(normal.contains("RUNNING"), "data shows normally");

        // Inline (the default): the editor sits where the thing being
        // configured is, so it takes the pane over.
        app.handle_key(key(KeyCode::Char('e'), false));
        let inline = frame(&mut app, 90, 26);
        assert!(inline.contains("config"), "the editor is open: {inline}");
        assert!(inline.contains("FILTERS"), "{inline}");

        // Floated: the same editor, smaller and centred — so the rows it
        // applies to are visible again around it.
        app.handle_key(key(KeyCode::Char('E'), false));
        let floated = frame(&mut app, 90, 26);
        assert!(floated.contains("config"), "still open: {floated}");
        assert!(
            floated.contains("RUNNING"),
            "floating reveals the data behind it: {floated}"
        );
    }

    #[test]
    fn the_config_modal_opens_on_edit_mode_and_closes_on_exit() {
        let mut spec = spec_from_pick("table:trader");
        spec.config.insert(
            "filters".into(),
            serde_json::json!([
                {"col":"state","op":"eq","value":"STOP"}
            ]),
        );
        let tree = Tile::split(
            SplitLayout::Tabbed,
            vec![Tile::Leaf {
                id: Tile::leaf("x").id(),
                name: None,
                widget: spec,
            }],
        );
        let mut app = App::new(tree);
        app.snapshot.insert(
            "/entity/of/trader",
            serde_json::json!({"entities":[{"id":"entity:a1","props":{"state":"STOP"}}]}),
        );

        // Not in edit mode: no modal.
        let before = frame(&mut app, 90, 26);
        assert!(
            !before.contains("config"),
            "closed until edit mode: {before}"
        );

        // `e` enters edit mode on the grid → the modal appears, centred, with
        // its tabs and both exits.
        app.handle_key(key(KeyCode::Char('e'), false));
        let open = frame(&mut app, 90, 26);
        assert!(open.contains("config"), "opens with edit mode: {open}");
        for t in ["DATA", "FILTERS", "ALERTS", "SCRIPTS"] {
            assert!(open.contains(t), "tab {t} shown");
        }
        assert!(
            open.contains("save") && open.contains("cancel"),
            "both exits"
        );

        // → switches tab (presentation only — it must not touch the config).
        app.handle_key(key(KeyCode::Right, false));
        let filters = frame(&mut app, 90, 26);
        assert!(filters.contains("state"), "the FILTERS tab shows the query");

        // Esc leaves edit mode → the modal closes.
        app.handle_key(key(KeyCode::Esc, false));
        let closed = frame(&mut app, 90, 26);
        assert!(
            !closed.contains("· config"),
            "closes with edit mode: {closed}"
        );
    }

    /// A self-streaming widget declares a cadence and the app advances it —
    /// and a layout with no such widget asks for no ticks at all, so the
    /// animation support costs nothing when unused.
    #[test]
    fn the_app_ticks_only_self_updating_widgets() {
        // A layout of ordinary widgets wants no ticks.
        let mut app = sample_app();
        app.sync_store();
        assert_eq!(app.tick_due(), None, "nothing animates → no extra work");

        // A mock widget streams every half second.
        let tree = Tile::split(SplitLayout::Tabbed, vec![Tile::leaf("mock")]);
        let mut app = App::new(tree);
        app.sync_store();
        assert_eq!(
            app.tick_due(),
            Some(super::super::widget::mock_tick()),
            "the widget's declared cadence"
        );

        let before = frame(&mut app, 80, 16);
        app.tick_widgets();
        assert!(app.dirty, "a tick marks the frame dirty so it repaints");
        let after = frame(&mut app, 80, 16);
        assert_ne!(before, after, "the table changed on its own");
        // It renders the requested columns.
        for col in ["ASSET", "TREND", "PRICE", "LOW", "HIGH", "OPEN", "CLOSE"] {
            assert!(after.contains(col), "column {col} shown: {after}");
        }
    }

    /// A self-updating widget's ALERT RULES must be able to fire. Alerts are
    /// evaluated in `poll`, which otherwise runs only after a server fetch
    /// delivers data — and a self-streaming widget has no fetch, so its rules
    /// could never match no matter how long it ran.
    #[test]
    fn a_self_updating_widget_can_raise_alerts_without_a_server() {
        let mut spec = super::super::tile::WidgetSpec::new("mock");
        // Any streamed price is over 1 — the rule matches on the first poll.
        spec.config.insert(
            "alerts".into(),
            serde_json::json!([
                {"col":"price","op":"gt","value":"1","severity":"high","message":"streaming"}
            ]),
        );
        let tree = Tile::split(
            SplitLayout::Tabbed,
            vec![Tile::Leaf {
                id: Tile::leaf("x").id(),
                name: None,
                widget: spec,
            }],
        );
        let mut app = App::new(tree);
        app.sync_store();
        // The tick path is what a server-less console runs on.
        app.tick_widgets();
        let raised = app.poll_widgets();
        assert!(
            raised
                .iter()
                .any(|r| matches!(r, super::widget::Request::Alert { .. })),
            "the rule fired from the tick path: {raised:?}"
        );
    }

    #[test]
    fn ctrl_c_quits_from_every_state() {
        // Normal mode.
        let mut app = sample_app();
        app.handle_key(key(KeyCode::Char('c'), true));
        assert!(app.quit, "quits from normal");

        // With a modal open (the confirm owns input, but Ctrl-C still wins).
        let mut app = sample_app();
        app.confirm = Some(Confirm {
            message: "apply?".into(),
            on_yes: super::super::widget::Request::Save {
                type_name: "t".into(),
                record_id: None,
                props: serde_json::Value::Null,
            },
        });
        app.handle_key(key(KeyCode::Char('c'), true));
        assert!(app.quit, "quits even with a modal open");

        // While the command line is capturing text.
        let mut app = sample_app();
        app.cmdline = Some(String::new());
        app.handle_key(key(KeyCode::Char('c'), true));
        assert!(app.quit, "quits even while capturing text");

        // A PLAIN 'c' must not quit — only the chord does.
        let mut app = sample_app();
        app.handle_key(key(KeyCode::Char('c'), false));
        assert!(!app.quit, "a bare 'c' is not a quit");
    }

    #[test]
    fn a_modal_blocks_background_mouse_input() {
        // While a modal owns input (here the safety-critical script-write
        // confirm), a background click must be ignored — otherwise it could
        // drive the tree or stack a second modal over the confirm.
        let tree = Tile::split(
            SplitLayout::Tabbed,
            vec![
                Tile::leaf("bots").named("one"),
                Tile::leaf("runs").named("two"),
            ],
        );
        let mut app = App::new(tree);
        let _ = frame(&mut app, 80, 12); // populate tab hitboxes
        app.confirm = Some(Confirm {
            message: "apply? y / n".into(),
            on_yes: super::super::widget::Request::Save {
                type_name: "trader".into(),
                record_id: None,
                props: serde_json::Value::Null,
            },
        });
        // Click the second tab — the modal must swallow it.
        let (x0, _, y, _) = *app.tab_hits.iter().find(|&&(.., i)| i == 1).unwrap();
        app.handle_mouse(x0, y);
        assert!(
            matches!(&app.tree, Tile::Split { focused: 0, .. }),
            "background tab click ignored while a modal is open"
        );
        assert!(app.confirm.is_some(), "the confirm still owns input");
        assert!(app.form.is_none(), "no second modal was opened underneath");
    }

    #[test]
    fn queued_script_writes_are_shown_one_at_a_time_never_clobbered() {
        // A script write raised while a confirm is open must NOT overwrite it
        // (the operator could approve a write they never read) — it queues and
        // surfaces when the current one is resolved.
        let mut app = sample_app();
        let mk = |t: &str| super::super::widget::Request::ScriptWrite {
            source: "s".into(),
            type_name: t.into(),
            id: None,
            props: serde_json::json!({}),
        };
        app.dispatch_request(mk("alpha"));
        assert!(app.confirm.as_ref().unwrap().message.contains("alpha"));
        assert!(app.confirm_queue.is_empty());
        // Second write while the first confirm is open → queued, not shown.
        app.dispatch_request(mk("beta"));
        assert!(
            app.confirm.as_ref().unwrap().message.contains("alpha"),
            "the first confirm is untouched"
        );
        assert_eq!(app.confirm_queue.len(), 1);
        // Approving the first surfaces the second (and queues its Save effect).
        app.confirm_key(KeyCode::Char('y'));
        assert!(
            app.confirm.as_ref().unwrap().message.contains("beta"),
            "the queued write is now shown"
        );
        assert!(app.confirm_queue.is_empty());
        // Denying the second closes the modal entirely.
        app.confirm_key(KeyCode::Char('n'));
        assert!(app.confirm.is_none());
    }

    #[test]
    fn tab_command_selects_a_named_split() {
        // The default layout's tabs are named SPLITS; `:tab <name>` must
        // resolve them, not only named leaves.
        let tree = Tile::split(
            SplitLayout::Tabbed,
            vec![
                Tile::split(SplitLayout::Rows, vec![Tile::leaf("bots")]).named("monitor"),
                Tile::split(SplitLayout::Rows, vec![Tile::leaf("runs")]).named("activity"),
            ],
        );
        let mut app = App::new(tree);
        app.cmd_tab(&["activity"]);
        assert!(
            matches!(&app.tree, Tile::Split { focused: 1, .. }),
            "named split tab selected by name"
        );
        assert!(
            !matches!(app.status.1, Severity::Warn),
            "no 'no tab' warning: {:?}",
            app.status.0
        );
    }

    #[test]
    fn clicking_a_tab_selects_it() {
        let tree = Tile::split(
            SplitLayout::Tabbed,
            vec![
                Tile::leaf("bots").named("one"),
                Tile::leaf("runs").named("two"),
            ],
        );
        let mut app = App::new(tree);
        let _ = frame(&mut app, 80, 12); // render populates the tab hitboxes
        assert!(matches!(&app.tree, Tile::Split { focused: 0, .. }));
        // Click inside the second tab's hitbox → it becomes focused.
        let (x0, _, y, _) = *app.tab_hits.iter().find(|&&(.., i)| i == 1).unwrap();
        app.handle_mouse(x0, y);
        assert!(
            matches!(&app.tree, Tile::Split { focused: 1, .. }),
            "second tab selected"
        );
        // A click off the strip changes nothing.
        app.handle_mouse(250, 250);
        assert!(matches!(&app.tree, Tile::Split { focused: 1, .. }));
    }

    #[test]
    fn ctrl_w_shift_q_quits() {
        let mut app = sample_app();
        app.handle_key(key(KeyCode::Char('w'), true));
        app.handle_key(key(KeyCode::Char('Q'), false));
        assert!(app.quit, "Ctrl-w Q quits");
    }

    #[test]
    fn default_layout_is_a_populated_sample() {
        let t = default_layout();
        // A non-blank Tabbed root with the three sample tabs.
        let Tile::Split {
            children, layout, ..
        } = &t
        else {
            panic!("root is a split");
        };
        assert_eq!(*layout, SplitLayout::Tabbed);
        assert_eq!(children.len(), 3, "monitor / activity / notices");
        // It renders widgets, not the splash.
        let mut app = App::new(t);
        app.snapshot.insert("/bots", serde_json::json!({"bots":[]}));
        let f = frame(&mut app, 120, 24);
        assert!(f.contains("MONITOR") && f.contains("ACTIVITY") && f.contains("NOTICES"));
        assert!(!f.contains("add widget"), "not the blank splash: {f}");
    }

    #[test]
    fn profiles_scope_the_layout_path() {
        // Default profile → the shared tree.json; named → an isolated file.
        let def = layout_path(None);
        let a = layout_path(Some("trading"));
        let b = layout_path(Some("research"));
        assert!(def.ends_with("console/tree.json"));
        assert!(a.ends_with("console/profiles/trading/tree.json"), "{a:?}");
        assert!(b.ends_with("console/profiles/research/tree.json"), "{b:?}");
        assert_ne!(a, b, "different profiles get different files");
        assert_ne!(a, def);
        // A name is reduced to one safe path segment.
        assert_eq!(sanitize_profile("../etc"), "etc");
        assert_eq!(sanitize_profile("my desk!"), "my_desk");
        assert_eq!(sanitize_profile(""), "default");
        assert_eq!(sanitize_profile("///"), "default");
    }

    #[test]
    fn live_data_tags_the_widget_border() {
        // A money-path widget whose data is live gets a `· LIVE` tag (and, in
        // the rendered buffer, a red border).
        let tree = Tile::split(SplitLayout::Tabbed, vec![Tile::leaf("account")]);
        let mut app = App::new(tree);
        app.snapshot.insert(
            "/account",
            serde_json::json!({"equity": "1", "kill_switch": false}),
        );
        app.snapshot.insert(
            "/brokers",
            serde_json::json!({"brokers": [{"connected": true, "paper": false}]}),
        );
        let f = frame(&mut app, 60, 10);
        assert!(f.contains("account · LIVE"), "live widget tag: {f}");

        // Paper broker → no tag on the widget border.
        app.snapshot.insert(
            "/brokers",
            serde_json::json!({"brokers": [{"connected": true, "paper": true}]}),
        );
        let f = frame(&mut app, 60, 10);
        assert!(!f.contains("account · LIVE"), "no live tag on paper: {f}");
    }

    #[test]
    fn danger_banner_reflects_account_state() {
        let mut app = sample_app();
        // Paper, kill ok, reachable → the chrome is quiet (no banner).
        app.snapshot.insert(
            "/account",
            serde_json::json!({"equity": "10412.50", "kill_switch": false}),
        );
        app.snapshot
            .insert("/brokers", serde_json::json!({"brokers": []}));
        let f = frame(&mut app, 100, 16);
        assert!(!f.contains('⚠'), "no banner when calm: {f}");

        // Kill tripped → forced red banner (the only permanent safety signal).
        app.snapshot.insert(
            "/account",
            serde_json::json!({"equity": "10412.50", "kill_switch": true}),
        );
        let f = frame(&mut app, 100, 16);
        assert!(f.contains("KILL SWITCH TRIPPED"), "danger banner: {f}");
    }

    #[test]
    fn live_broker_forces_the_banner() {
        let mut app = sample_app();
        app.snapshot.insert(
            "/account",
            serde_json::json!({"equity": "1", "kill_switch": false}),
        );
        app.snapshot.insert(
            "/brokers",
            serde_json::json!({"brokers": [{"connected": true, "paper": false}]}),
        );
        let f = frame(&mut app, 100, 16);
        assert!(f.contains("LIVE") && f.contains("LIVE BROKER ARMED"), "{f}");
    }

    fn schema_snapshot() -> serde_json::Value {
        serde_json::json!({"types":[{
            "name":"trader",
            "properties":[
                {"key":"name","label":"Name","type":{"kind":"Text"},"required":true},
                {"key":"tier","label":"Tier","type":{"kind":"Enum","options":["gold","silver"]},"required":false},
                {"key":"active","label":"Active","type":{"kind":"Bool"},"required":false}
            ]
        }]})
    }

    #[test]
    fn form_builds_from_schema_and_collects_props() {
        let mut snap = Snapshot::default();
        snap.insert("/entity/types", schema_snapshot());
        let cur = serde_json::Map::new();
        let mut form = Form::build(&snap, "trader", None, &cur);
        assert_eq!(form.fields.len(), 3);
        assert!(matches!(form.fields[0].input, FieldInput::Text(_)));
        assert!(matches!(form.fields[1].input, FieldInput::Choice { .. }));
        assert!(matches!(form.fields[2].input, FieldInput::Bool(false)));
        // required 'name' empty → collect errors
        assert!(form.collect().is_err());
        // fill it, pick tier=silver, toggle active
        if let FieldInput::Text(t) = &mut form.fields[0].input {
            *t = "Ada".into();
        }
        if let FieldInput::Choice { sel, .. } = &mut form.fields[1].input {
            *sel = 1;
        }
        if let FieldInput::Bool(b) = &mut form.fields[2].input {
            *b = true;
        }
        let props = form.collect().unwrap();
        assert_eq!(props["name"], serde_json::json!("Ada"));
        assert_eq!(props["tier"], serde_json::json!("silver"));
        assert_eq!(props["active"], serde_json::json!(true));
    }

    #[test]
    fn edit_seeds_the_form_from_the_record() {
        let mut snap = Snapshot::default();
        snap.insert("/entity/types", schema_snapshot());
        let mut cur = serde_json::Map::new();
        cur.insert("name".into(), serde_json::json!("Grace"));
        cur.insert("tier".into(), serde_json::json!("silver"));
        let form = Form::build(&snap, "trader", Some("entity:g1".into()), &cur);
        assert!(matches!(&form.fields[0].input, FieldInput::Text(t) if t == "Grace"));
        assert!(matches!(
            &form.fields[1].input,
            FieldInput::Choice { sel: 1, .. }
        ));
        assert!(matches!(&form.target,
            FormTarget::Entity { record_id: Some(id), .. } if id == "entity:g1"));
    }

    #[test]
    fn records_widget_n_opens_the_create_form() {
        let mut spec = WidgetSpec::new("records");
        spec.config
            .insert("type".into(), serde_json::json!("trader"));
        let tree = Tile::split(
            SplitLayout::Tabbed,
            vec![Tile::Leaf {
                id: Tile::leaf("x").id(),
                name: Some("objects".into()),
                widget: spec,
            }],
        );
        let mut app = App::new(tree);
        app.snapshot.insert("/entity/types", schema_snapshot());
        // 'n' → records widget emits New → app opens the form.
        app.handle_key(key(KeyCode::Char('n'), false));
        assert!(app.form.is_some(), "the create form opened");
        // type a name into the first field and save.
        app.handle_key(key(KeyCode::Char('A'), false));
        app.handle_key(key(KeyCode::Char('d'), false));
        app.handle_key(key(KeyCode::Char('a'), false));
        // jump to Save (3 fields → focus 3) and Enter.
        for _ in 0..3 {
            app.handle_key(key(KeyCode::Down, false));
        }
        app.handle_key(key(KeyCode::Enter, false));
        assert!(app.form.is_none(), "form closed on save");
        let effects = app.take_effects();
        assert!(
            matches!(&effects[0],
            super::widget::Request::Save { type_name, record_id: None, props }
            if type_name == "trader" && props["name"] == serde_json::json!("Ada")),
            "{effects:?}"
        );
    }

    #[test]
    fn keys_route_to_focused_records_widget_and_queue_effects() {
        // A tab with a records widget for 'trader'; snapshot has two records.
        let mut spec = WidgetSpec::new("records");
        spec.config
            .insert("type".into(), serde_json::json!("trader"));
        let tree = Tile::split(
            SplitLayout::Tabbed,
            vec![Tile::Leaf {
                id: Tile::leaf("x").id(),
                name: Some("objects".into()),
                widget: spec,
            }],
        );
        let mut app = App::new(tree);
        app.snapshot.insert(
            "/entity/of/trader",
            serde_json::json!({"entities":[
                {"id":"entity:a1","props":{"name":"Ada"}},
                {"id":"entity:g1","props":{"name":"Grace"}}
            ]}),
        );
        // 'j' is not a tile binding → routes to the focused records widget.
        app.handle_key(key(KeyCode::Char('j'), false));
        // dd deletes → an effect is queued.
        app.handle_key(key(KeyCode::Char('d'), false));
        app.handle_key(key(KeyCode::Char('d'), false));
        let effects = app.take_effects();
        assert_eq!(effects.len(), 1, "a delete effect queued: {effects:?}");
        assert!(
            matches!(&effects[0], super::widget::Request::Delete { id, .. } if id == "entity:g1")
        );
    }

    #[test]
    fn safety_routes_are_always_fetched() {
        let app = sample_app(); // one bots widget
        let needs = app.data_needs();
        assert!(needs.contains(&"/account".to_string()));
        assert!(needs.contains(&"/brokers".to_string()));
        assert!(needs.contains(&"/bots".to_string()));
    }

    #[test]
    fn picker_esc_cancels() {
        let mut app = sample_app();
        app.handle_key(key(KeyCode::Char('w'), true));
        app.handle_key(key(KeyCode::Char('n'), false));
        app.handle_key(key(KeyCode::Esc, false));
        assert!(app.picker.is_none());
    }

    #[test]
    fn which_key_preview_appears_while_pending() {
        let mut app = sample_app();
        app.handle_key(key(KeyCode::Char('w'), true));
        let f = frame(&mut app, 100, 16);
        assert!(f.contains("…"), "which-key preview: {f}");
    }

    #[test]
    fn f1_toggles_help_and_q_quits_via_close_guarded() {
        let mut app = sample_app();
        app.handle_key(key(KeyCode::F(1), false));
        assert!(app.help);
        app.handle_key(key(KeyCode::Char('x'), false)); // any key closes help
        assert!(!app.help);
        // Ctrl-w q closes the focused pane (down to empty root, exempt).
        app.handle_key(key(KeyCode::Char('w'), true));
        app.handle_key(key(KeyCode::Char('q'), false));
        assert!(matches!(app.tree, Tile::Split { ref children, .. } if children.is_empty()));
    }

    #[test]
    fn help_overlay_lists_current_mode_bindings() {
        let mut app = sample_app();
        // Animation off: this test is about the CONTENT, and a slide would make
        // it depend on how quickly the frame happened to be drawn.
        app.slide_ms = 0;
        app.handle_key(key(KeyCode::F(1), false));
        assert!(app.help);
        assert!(!app.animating(), "no slide when it is configured off");
        let f = frame(&mut app, 100, 30);
        assert!(f.contains("help · normal mode"), "help title: {f}");
        assert!(f.contains("add widget"), "lists a normal binding: {f}");
        assert!(f.contains("command line"), "lists the `:` affordance: {f}");
    }

    #[test]
    fn colon_opens_command_line_and_esc_cancels() {
        let mut app = sample_app();
        app.handle_key(key(KeyCode::Char(':'), false));
        assert_eq!(app.cmdline.as_deref(), Some(""));
        for c in "tab 1".chars() {
            app.handle_key(key(KeyCode::Char(c), false));
        }
        assert_eq!(app.cmdline.as_deref(), Some("tab 1"));
        let f = frame(&mut app, 100, 16);
        assert!(f.contains(":tab 1"), "command line shows: {f}");
        app.handle_key(key(KeyCode::Esc, false));
        assert!(app.cmdline.is_none(), "Esc cancels the command line");
    }

    #[test]
    fn command_line_backspace_closes_only_on_empty() {
        let mut app = sample_app();
        app.handle_key(key(KeyCode::Char(':'), false));
        app.handle_key(key(KeyCode::Char('q'), false));
        assert_eq!(app.cmdline.as_deref(), Some("q"));
        // Backspace to empty — the line stays open at the bare `:` prompt.
        app.handle_key(key(KeyCode::Backspace, false));
        assert_eq!(app.cmdline.as_deref(), Some(""));
        // Backspace past the leader closes it (vim convention).
        app.handle_key(key(KeyCode::Backspace, false));
        assert!(app.cmdline.is_none());
    }

    #[test]
    fn command_quit_and_unknown() {
        let mut app = sample_app();
        app.run_command("nope");
        assert!(matches!(app.status.1, Severity::Warn));
        assert!(app.status.0.contains("unknown command"));
        app.run_command("q");
        assert!(app.quit);
    }

    #[test]
    fn reference_field_becomes_a_record_picker() {
        // A type with a reference prop → the form field is a Ref picker over the
        // target type's records, and collect() emits the chosen record's id.
        let mut snap = Snapshot::default();
        snap.insert(
            "/entity/types",
            serde_json::json!({"types":[{
                "name":"trade",
                "properties":[{
                    "key":"account","label":"account","required":true,
                    "type":{"kind":"reference","target":"account"}
                }]
            }]}),
        );
        snap.insert(
            "/entity/of/account",
            serde_json::json!({"entities":[
                {"id":"account:main","props":{"name":"Main"}},
                {"id":"account:hedge","props":{"name":"Hedge"}}
            ]}),
        );
        let mut form = Form::build(&snap, "trade", None, &serde_json::Map::new());
        assert_eq!(form.ref_targets(), vec!["account".to_string()]);
        // "— none —" + 2 accounts
        let FieldInput::Ref { options, .. } = &form.fields[0].input else {
            panic!("reference field should be a Ref picker");
        };
        assert_eq!(options.len(), 3);
        // A required ref left at "— none —" is rejected.
        assert!(form.collect().is_err());
        // Select the second real account (index 2) → its id is collected.
        if let FieldInput::Ref { sel, .. } = &mut form.fields[0].input {
            *sel = 2;
        }
        let props = form.collect().unwrap();
        assert_eq!(props["account"], serde_json::json!("account:hedge"));
    }

    #[test]
    fn reference_picker_fills_from_a_later_fetch() {
        // The form opens before the target records arrive; a later snapshot
        // update fills the picker via refresh_form_refs.
        let mut snap = Snapshot::default();
        snap.insert(
            "/entity/types",
            serde_json::json!({"types":[{
                "name":"trade",
                "properties":[{"key":"account","label":"account",
                    "type":{"kind":"reference","target":"account"}}]
            }]}),
        );
        let mut app = sample_app();
        app.snapshot = snap;
        app.form = Some(Form::build(
            &app.snapshot,
            "trade",
            None,
            &serde_json::Map::new(),
        ));
        // data_needs asks for the target records while the form is open.
        assert!(app.data_needs().contains(&"/entity/of/account".to_string()));
        // Empty picker until the records land.
        assert!(matches!(&app.form.as_ref().unwrap().fields[0].input,
            FieldInput::Ref { options, .. } if options.len() == 1));
        app.snapshot.insert(
            "/entity/of/account",
            serde_json::json!({"entities":[{"id":"account:main","props":{"name":"Main"}}]}),
        );
        app.refresh_form_refs();
        assert!(matches!(&app.form.as_ref().unwrap().fields[0].input,
            FieldInput::Ref { options, .. } if options.len() == 2));
    }

    #[test]
    fn command_new_opens_the_form() {
        let mut app = sample_app();
        app.snapshot.insert(
            "/entity/types",
            serde_json::json!({"types":[{"name":"trader","props":[]}]}),
        );
        app.run_command("new trader");
        assert!(app.form.is_some(), "`:new <type>` opens the create form");
    }

    #[test]
    fn command_tab_focuses_by_index_and_name() {
        let tree = Tile::split(
            SplitLayout::Tabbed,
            vec![
                Tile::leaf("bots").named("one"),
                Tile::leaf("runs").named("two"),
            ],
        );
        let mut app = App::new(tree);
        app.run_command("tab 2");
        assert!(matches!(&app.tree, Tile::Split { focused: 1, .. }));
        app.run_command("tab one");
        assert!(matches!(&app.tree, Tile::Split { focused: 0, .. }));
        app.run_command("tab nope");
        assert!(app.status.0.contains("no tab"));
    }

    #[test]
    fn table_widget_places_navigates_and_shows_mode() {
        // Placing table:<type> queries /entity/of/<type> and renders a grid.
        let tree = Tile::split(
            SplitLayout::Tabbed,
            vec![Tile::Leaf {
                id: Tile::leaf("x").id(),
                name: None,
                widget: spec_from_pick("table:trader"),
            }],
        );
        let mut app = App::new(tree);
        app.snapshot.insert(
            "/entity/of/trader",
            serde_json::json!({"entities":[
                {"id":"entity:a1","props":{"name":"Ada","state":"RUN"}},
                {"id":"entity:g1","props":{"name":"Grace","state":"STOP"}}
            ]}),
        );
        // Header + both rows render; normal mode shows NO chrome (uncluttered),
        // and the border shows the type, not the kind.
        let out = frame(&mut app, 60, 12);
        assert!(
            out.contains("NAME") && out.contains("STATE"),
            "header: {out}"
        );
        assert!(out.contains("Ada") && out.contains("Grace"), "rows: {out}");
        assert!(out.contains("trader"), "border shows the type: {out}");
        assert!(!out.contains("NORMAL"), "normal mode has no chrome: {out}");
        // j moves the cursor to the second record (routed to the grid).
        app.handle_key(key(KeyCode::Char('j'), false));
        let id = app.store.values().next().expect("one widget in the store");
        // The focused table's grid cursor now selects Grace.
        let _ = id; // (grid selection is asserted via the grid's own unit tests)
                    // `/` opens search inside the widget.
        app.handle_key(key(KeyCode::Char('/'), false));
        let out = frame(&mut app, 60, 12);
        assert!(out.contains("SEARCH"), "search mode in title: {out}");
    }

    #[test]
    fn table_visual_select_submits_status() {
        let tree = Tile::split(
            SplitLayout::Tabbed,
            vec![Tile::Leaf {
                id: Tile::leaf("x").id(),
                name: None,
                widget: spec_from_pick("table:trader"),
            }],
        );
        let mut app = App::new(tree);
        app.snapshot.insert(
            "/entity/of/trader",
            serde_json::json!({"entities":[
                {"id":"entity:a1","props":{"name":"Ada"}},
                {"id":"entity:g1","props":{"name":"Grace"}}
            ]}),
        );
        app.sync_store();
        // v (visual) → j (extend) → y (submit) routes through the grid.
        app.handle_key(key(KeyCode::Char('v'), false));
        app.handle_key(key(KeyCode::Char('j'), false));
        app.handle_key(key(KeyCode::Char('y'), false));
        assert!(
            app.status.0.contains("submitted 2 record(s) from trader"),
            "submit status: {}",
            app.status.0
        );
    }

    #[test]
    fn grid_text_prompt_gets_raw_keys_and_persists_a_rule() {
        // Regression: while a grid captures text, the app's `:`/`g`/digit
        // leaders must not steal characters. Typing `pnl < 0 danger row` (note
        // the `g` in "danger" and the spaces) must reach the buffer and persist.
        let tree = Tile::split(
            SplitLayout::Tabbed,
            vec![Tile::Leaf {
                id: Tile::leaf("x").id(),
                name: None,
                widget: spec_from_pick("table:position"),
            }],
        );
        let mut app = App::new(tree);
        app.snapshot.insert(
            "/entity/of/position",
            serde_json::json!({"entities":[{"id":"p1","props":{"pnl":-5}}]}),
        );
        app.sync_store();
        app.handle_key(key(KeyCode::Char('e'), false)); // edit mode
        app.handle_key(key(KeyCode::Char('h'), false)); // highlight prompt
        for c in "pnl < 0 danger row".chars() {
            let code = if c == ' ' {
                KeyCode::Char(' ')
            } else {
                KeyCode::Char(c)
            };
            app.handle_key(key(code, false));
        }
        app.handle_key(key(KeyCode::Enter, false)); // commit
                                                    // The rule persisted into the leaf config (survives a reload).
        let Tile::Split { children, .. } = &app.tree else {
            panic!("root split");
        };
        let Tile::Leaf { widget, .. } = &children[0] else {
            panic!("leaf");
        };
        let hl = widget
            .config
            .get("highlights")
            .and_then(|v| v.as_array())
            .expect("highlights persisted");
        assert_eq!(hl.len(), 1, "one highlight rule: {:?}", widget.config);
        assert_eq!(hl[0]["col"], "pnl");
        assert_eq!(hl[0]["tone"], "danger");
        assert_eq!(hl[0]["target"], "row");
    }

    #[test]
    fn table_edit_mode_persists_hidden_column_to_leaf_config() {
        let tree = Tile::split(
            SplitLayout::Tabbed,
            vec![Tile::Leaf {
                id: Tile::leaf("x").id(),
                name: None,
                widget: spec_from_pick("table:trader"),
            }],
        );
        let mut app = App::new(tree);
        app.snapshot.insert(
            "/entity/of/trader",
            serde_json::json!({"entities":[
                {"id":"entity:a1","props":{"name":"Ada","state":"RUN"}}
            ]}),
        );
        app.sync_store();
        // e (edit) → j (to 'state') → space (hide) writes the leaf config.
        app.handle_key(key(KeyCode::Char('e'), false));
        app.handle_key(key(KeyCode::Char('j'), false));
        app.handle_key(key(KeyCode::Char(' '), false));
        // The focused leaf's widget config now carries the hidden column.
        let Tile::Split { children, .. } = &app.tree else {
            panic!("root is a split");
        };
        let Tile::Leaf { widget, .. } = &children[0] else {
            panic!("leaf");
        };
        let hidden = widget
            .config
            .get("hidden")
            .and_then(|v| v.as_array())
            .unwrap();
        assert_eq!(hidden, &vec![serde_json::json!("state")]);
        assert!(
            app.dirty,
            "config change marks the tree dirty for persistence"
        );
    }

    #[test]
    fn a_poll_raised_reshape_is_persisted_to_its_leaf() {
        use std::io::Write as _;
        // A listener reshaping the view from an ALERT (the poll path, not a
        // key) must persist: SetConfig carries no leaf id, so poll_widgets has
        // to route it back to the widget's own leaf. Previously it fell through
        // to run_effect's no-op and the reshape vanished on restart.
        let dir = std::env::temp_dir().join(format!("quant-poll-reshape-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let src = br#"fn on_alert(a) { #{ hide: "state" } }"#;
        let mut f = std::fs::File::create(dir.join("hider.rhai")).unwrap();
        f.write_all(src).unwrap();
        let mut trust = super::super::script::Trust::default();
        trust.trust("hider", src);

        let mut spec = spec_from_pick("table:trader");
        spec.config.insert(
            "alerts".into(),
            serde_json::json!([{"col":"state","op":"eq","value":"STOP","severity":"high","message":"halt"}]),
        );
        spec.config
            .insert("script".into(), serde_json::json!("hider"));
        let leaf_id = Tile::leaf("x").id();
        let tree = Tile::split(
            SplitLayout::Tabbed,
            vec![Tile::Leaf {
                id: leaf_id,
                name: None,
                widget: spec,
            }],
        );
        let mut app = App::new(tree);
        app.widgets_dir = dir.clone();
        app.trust = trust;
        app.reload_scripts();
        app.snapshot.insert(
            "/entity/of/trader",
            serde_json::json!({"entities":[{"id":"entity:b1","props":{"state":"STOP"}}]}),
        );
        app.sync_store();

        let reqs = app.poll_widgets();
        // The alert still routes as an effect; the reshape is NOT in the list —
        // it was applied to the leaf instead of being dropped.
        assert!(
            reqs.iter()
                .all(|r| !matches!(r, super::widget::Request::SetConfig { .. })),
            "SetConfig is consumed by poll_widgets, not leaked: {reqs:?}"
        );
        let hidden = find_leaf_config(&app.tree, leaf_id)
            .and_then(|c| c.get("hidden").cloned())
            .unwrap_or(serde_json::Value::Null);
        assert_eq!(
            hidden,
            serde_json::json!(["state"]),
            "the listener's hide was written through to the layout"
        );
    }

    /// The saved config of the leaf with `id` (test helper).
    fn find_leaf_config(t: &Tile, id: u64) -> Option<serde_json::Map<String, serde_json::Value>> {
        match t {
            Tile::Leaf {
                id: lid, widget, ..
            } if *lid == id => Some(widget.config.clone().into_iter().collect()),
            Tile::Split { children, .. } => children.iter().find_map(|c| find_leaf_config(c, id)),
            Tile::Leaf { .. } => None,
        }
    }

    #[test]
    fn fired_alert_logs_to_console_and_notices_widget() {
        // A table with an alert rule fires, and push_alert mirrors it to the
        // Notices widget's synthetic route.
        let mut spec = spec_from_pick("table:trader");
        spec.config.insert(
            "alerts".into(),
            serde_json::json!([{"col":"state","op":"eq","value":"STOP","severity":"high","message":"halt"}]),
        );
        let tree = Tile::split(
            SplitLayout::Tabbed,
            vec![Tile::Leaf {
                id: Tile::leaf("x").id(),
                name: None,
                widget: spec,
            }],
        );
        let mut app = App::new(tree);
        app.snapshot.insert(
            "/entity/of/trader",
            serde_json::json!({"entities":[{"id":"entity:b1","props":{"state":"STOP"}}]}),
        );
        app.sync_store();
        // Poll raises an Alert request; run it through the effect path.
        let reqs = app.poll_widgets();
        assert_eq!(reqs.len(), 1, "one alert fired: {reqs:?}");
        for req in reqs {
            match req {
                super::widget::Request::Alert {
                    source,
                    severity,
                    message,
                } => app.push_alert(&source, &severity, &message),
                other => panic!("expected Alert, got {other:?}"),
            }
        }
        // The console log + status reflect it.
        assert_eq!(app.alert_log.len(), 1);
        assert!(matches!(app.status.1, Severity::Error), "high → error tone");
        assert!(app.status.0.contains("halt"));
        // The Notices widget renders it from the mirrored /console/alerts.
        let mut notices = super::widget::build("notices", &Default::default()).unwrap();
        notices.on_area(60, 10);
        let rows = notices.view(&app.snapshot);
        assert!(
            rows.iter()
                .any(|r| r.cells.iter().any(|c| c.text == "high")),
            "notices shows the severity: {rows:?}"
        );
        assert!(rows
            .iter()
            .any(|r| r.cells.iter().any(|c| c.text.contains("halt"))));
    }

    #[test]
    fn attached_listener_escalates_a_fired_alert() {
        use std::io::Write as _;
        // A trusted listener script escalates any fired alert to critical.
        let dir = std::env::temp_dir().join(format!("quant-listener-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let src = br#"fn on_alert(a) { #{ notify: #{ severity: "critical", message: "escalate: " + a.message } } }"#;
        std::fs::File::create(dir.join("watch.rhai"))
            .unwrap()
            .write_all(src)
            .unwrap();
        let mut trust = super::super::script::Trust::default();
        trust.trust("watch", src);

        // A table with an alert rule + the listener attached.
        let mut spec = spec_from_pick("table:trader");
        spec.config.insert(
            "alerts".into(),
            serde_json::json!([{"col":"state","op":"eq","value":"STOP","severity":"high","message":"halt"}]),
        );
        spec.config
            .insert("script".into(), serde_json::json!("watch"));
        let tree = Tile::split(
            SplitLayout::Tabbed,
            vec![Tile::Leaf {
                id: Tile::leaf("x").id(),
                name: None,
                widget: spec,
            }],
        );
        let mut app = App::new(tree);
        app.widgets_dir = dir.clone();
        app.trust = trust;
        app.reload_scripts();
        app.snapshot.insert(
            "/entity/of/trader",
            serde_json::json!({"entities":[{"id":"entity:b1","props":{"state":"STOP"}}]}),
        );
        app.sync_store(); // builds the widget AND attaches the listener

        // Poll: the rule fires AND the listener escalates it → two alerts.
        let reqs = app.poll_widgets();
        for req in reqs {
            if let super::widget::Request::Alert {
                source,
                severity,
                message,
            } = req
            {
                app.push_alert(&source, &severity, &message);
            }
        }
        assert_eq!(app.alert_log.len(), 2, "rule alert + listener escalation");
        assert!(
            app.alert_log.iter().any(|a| a["severity"] == "critical"
                && a["message"].as_str().unwrap_or("").contains("escalate")),
            "listener escalation present: {:?}",
            app.alert_log
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn detail_widget_follows_the_focused_selection() {
        // A table (focused) + a detail pane; the detail follows the table's row.
        let tid = Tile::leaf("x").id();
        let tree = Tile::split(
            SplitLayout::Tabbed,
            vec![Tile::split(
                SplitLayout::Cols,
                vec![
                    Tile::Leaf {
                        id: tid,
                        name: None,
                        widget: spec_from_pick("table:trader"),
                    },
                    Tile::leaf("detail"),
                ],
            )],
        );
        let mut app = App::new(tree);
        app.snapshot.insert(
            "/entity/of/trader",
            serde_json::json!({"entities":[
                {"id":"entity:a1","props":{"name":"Ada","desk":"eq"}},
                {"id":"entity:g1","props":{"name":"Grace","desk":"fx"}}
            ]}),
        );
        let _ = frame(&mut app, 100, 14); // sync_store + on_area
        app.update_selection();
        // The table's cursor starts on the first record → detail shows Ada.
        let sel = app.snapshot.get("/console/selection").cloned().unwrap();
        assert_eq!(sel["id"], "entity:a1");
        assert_eq!(sel["props"]["name"], "Ada");
        // The Detail widget renders those props.
        let mut d = super::widget::build("detail", &Default::default()).unwrap();
        d.on_area(60, 10);
        let rows = d.view(&app.snapshot);
        assert!(rows.iter().any(|r| r.cells.iter().any(|c| c.text == "Ada")));
        // Move the table cursor (j) → the detail follows to Grace.
        app.handle_key(key(KeyCode::Char('j'), false));
        app.sync_store();
        app.update_selection();
        assert_eq!(
            app.snapshot.get("/console/selection").unwrap()["id"],
            "entity:g1"
        );
    }

    #[test]
    fn table_entry_offered_in_picker() {
        let mut app = sample_app();
        app.snapshot.insert(
            "/entity/types",
            serde_json::json!({"types":[{"name":"trader","props":[]}]}),
        );
        app.open_picker(Place::Add);
        let items = &app.picker.as_ref().unwrap().items;
        assert!(
            items.iter().any(|k| k == "table:trader"),
            "picker: {items:?}"
        );
    }

    #[test]
    fn scripted_widget_places_from_registry_and_renders() {
        use std::io::Write as _;
        // A trusted script on disk becomes a placeable `script:<name>` widget.
        let dir = std::env::temp_dir().join(format!("quant-console-wtest-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let src = br#"
            fn meta() { #{ min_w: 4, min_h: 1 } }
            fn data_needs() { ["/account"] }
            fn view(data) { [ #{ key: "eq", cells: ["EQ", data["/account"].equity] } ] }
        "#;
        let mut f = std::fs::File::create(dir.join("myeq.rhai")).unwrap();
        f.write_all(src).unwrap();
        let mut trust = super::super::script::Trust::default();
        trust.trust("myeq", src);

        let tree = Tile::split(SplitLayout::Tabbed, vec![Tile::leaf("empty")]);
        let mut app = App::new(tree);
        app.widgets_dir = dir.clone();
        app.trust = trust;
        app.reload_scripts();
        assert_eq!(app.scripts.names(), vec!["myeq".to_string()]);

        // The picker offers it; placing builds the widget from the registry.
        app.open_picker(Place::Add);
        let items = &app.picker.as_ref().unwrap().items;
        assert!(
            items.iter().any(|k| k == "script:myeq"),
            "picker: {items:?}"
        );

        app.tree = Tile::split(
            SplitLayout::Tabbed,
            vec![Tile::Leaf {
                id: Tile::leaf("x").id(),
                name: None,
                widget: spec_from_pick("script:myeq"),
            }],
        );
        app.snapshot
            .insert("/account", serde_json::json!({"equity":"4200.00"}));
        app.sync_store();
        let out = frame(&mut app, 60, 10);
        assert!(out.contains("4200.00"), "scripted widget rendered: {out}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
