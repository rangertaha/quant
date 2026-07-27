//! The widget **core** (widget-contract.md §1) — the stable surface every
//! widget builds on, kept separate from the implementations so future features
//! sit on a fixed foundation:
//!
//! - the [`Widget`] trait (the extension point — TEA at the leaf: pure `view`
//!   over a [`Snapshot`], `on_key`/`on_click`/`on_scroll` returning effect
//!   [`Request`]s, no I/O, no drawing),
//! - the semantic render types ([`Cell`]/[`Row`]/[`Tone`]/[`DataMode`]),
//! - the grid-adapter helpers (`gcol`/`grid_key`/`grid_poll`/`attach_grid`/…)
//!   that turn the reusable [`Grid`](super::grid::Grid) substrate into a widget,
//! - the [`build`]/[`catalog`] registry.
//!
//! The concrete built-in widgets live in [`builtins`]; scripted widgets
//! (`super::script`) implement the same trait. To add a widget: implement
//! `Widget` in `builtins`, then register its kind in `build`/`catalog`.

use std::collections::{BTreeMap, HashMap};

use serde_json::Value;

use super::grid::{Column, Grid, GridRow};
use super::table::Table;

use super::trie::Chord;

mod builtins;
mod mock;
pub(crate) use builtins::*;
pub(crate) use mock::MockWidget;

/// The mock widget's stream cadence, for tests that assert the app honours it.
#[cfg(test)]
pub(crate) fn mock_tick() -> std::time::Duration {
    mock::TICK
}

/// Text alignment of a cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Left,
    Right,
}

/// Semantic color — meaning, not a raw color (the theme maps it).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Text,
    Muted,
    Ok,
    Warn,
    Danger,
    /// The grid cursor row — the whole row is toned this, so the renderer
    /// paints a continuous focus bar.
    Focus,
    /// A visual-mode selected row.
    Selected,
}

/// The trading mode of the data a widget is showing. Drives the widget's border
/// tint — a `Live` widget is money-at-risk and reads red.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataMode {
    /// A live broker is armed — real capital.
    Live,
    /// Paper trading (a connected paper broker).
    Paper,
    /// Pure simulation — no broker attached.
    Testing,
    /// Not money-path data (entity records, notices, …).
    Other,
}

/// One cell of a row.
#[derive(Debug, Clone, PartialEq)]
pub struct Cell {
    pub text: String,
    pub align: Align,
    pub tone: Tone,
}

impl Cell {
    pub fn text(s: impl Into<String>) -> Cell {
        Cell {
            text: s.into(),
            align: Align::Left,
            tone: Tone::Text,
        }
    }
    pub fn num(s: impl Into<String>) -> Cell {
        Cell {
            text: s.into(),
            align: Align::Right,
            tone: Tone::Text,
        }
    }
    pub fn toned(mut self, tone: Tone) -> Cell {
        self.tone = tone;
        self
    }
}

/// One row. `key` is a STABLE identity (review 8.4) so selection holds under
/// refresh — never the row index.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub key: String,
    pub cells: Vec<Cell>,
}

/// A widget's static shape — drives the min-size render rule.
#[derive(Debug, Clone)]
pub struct WidgetMeta {
    pub min_w: u16,
    pub min_h: u16,
}

impl WidgetMeta {
    /// The floor every GRID-backed widget shares.
    ///
    /// ONE definition rather than a number per widget. Each grid widget used to
    /// declare its own (24, 28, 20, 16 …), which was a guess at how wide its
    /// columns happened to be — and a pane narrower than the guess drew a `▢`
    /// placeholder instead of the data, so four panes in an 80-column terminal
    /// showed four empty boxes.
    ///
    /// The guess was never needed: [`Grid`](super::grid::Grid) windows its
    /// columns to whatever width it is given and shows the ones that fit. So the
    /// real floor is "can one column and a row be read at all", which is a
    /// property of the grid rather than of what any widget puts in it.
    pub fn grid() -> WidgetMeta {
        WidgetMeta {
            min_w: 10,
            min_h: 2,
        }
    }
}

/// A data dependency this widget has this frame. The runtime resolves and
/// coalesces these — the widget never fetches.
///
/// Two kinds because the console has two ingresses: a ROUTE is polled off
/// `quant serve` by [`Fetcher`](crate::console::fetch::Fetcher), and a SOURCE is
/// produced by a supervised driver that needs no server at all
/// ([`source`](crate::console::source)). A widget declares which it wants and
/// stays out of the difference.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum DataKey {
    Route(String),
    Source(String),
}

/// What a data source has produced, for `view` to read.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct SourceView {
    pub table: Table,
    /// One word for the widget's title — `running`, `retrying`, `failed`. A
    /// grid that has gone quiet because its driver died must not look the same
    /// as one whose query legitimately returns nothing.
    pub state: String,
    /// The last error, if the source is in a state that carries one.
    pub error: Option<String>,
    /// Rows delivered since the service started. With `quiet_for` this is what
    /// separates "running and legitimately empty" from "running and dead" —
    /// the state word alone says `running` for both.
    pub received: u64,
    /// Seconds since the last row, or `None` if none ever arrived.
    pub quiet_for: Option<u64>,
    /// Batches dropped for a full sink.
    pub dropped: u64,
}

/// Data available to `view`. Filled by the two ingress layers; `view` only
/// reads it.
///
/// Routes and sources are kept in SEPARATE maps rather than sharing a key
/// space. A source named `bots` and the route `/bots` are different things, and
/// one namespace would let an operator's choice of source name silently shadow
/// a server route.
#[derive(Debug, Default, Clone)]
pub struct Snapshot {
    data: HashMap<String, Value>,
    sources: HashMap<String, SourceView>,
}

impl Snapshot {
    pub fn insert(&mut self, route: impl Into<String>, v: Value) {
        self.data.insert(route.into(), v);
    }
    pub fn get(&self, route: &str) -> Option<&Value> {
        self.data.get(route)
    }
    /// Record what a source has produced.
    pub fn set_source(&mut self, name: impl Into<String>, view: SourceView) {
        self.sources.insert(name.into(), view);
    }
    /// What a source has produced, if it is running at all.
    pub fn source(&self, name: &str) -> Option<&SourceView> {
        self.sources.get(name)
    }
    /// Every source that has a view, in name order — for the status board.
    pub fn source_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.sources.keys().cloned().collect();
        names.sort();
        names
    }
    /// Forget every source not in `keep` — a source the operator removed from
    /// the config must not leave its last rows on screen forever, looking live.
    pub fn retain_sources(&mut self, keep: &[String]) {
        self.sources.retain(|k, _| keep.iter().any(|n| n == k));
    }
}

/// An effect a widget's `on_key` asks the runtime to perform (the widget never
/// performs I/O itself).
#[derive(Debug, Clone, PartialEq)]
pub enum Request {
    /// Slide up the key-bindings overlay. Read-only, so it needs no confirm.
    ShowKeys,
    /// Open the create form for a new record of `type_name`.
    New { type_name: String },
    /// Open the edit form for an existing record.
    Edit { type_name: String, id: String },
    /// Delete a record after the widget's own confirm.
    Delete { type_name: String, id: String },
    /// Save the form's collected props (create if `record_id` is None).
    Save {
        type_name: String,
        record_id: Option<String>,
        props: Value,
    },
    /// Open the config form for a plugin (the app fetches its override first).
    EditPlugin { name: String },
    /// Save a plugin's override (enabled + config).
    SavePlugin {
        name: String,
        enabled: bool,
        config: Value,
    },
    /// Open the relations view for a record.
    Relations { type_name: String, id: String },
    /// Link `from` → `to` on `edge`.
    Link {
        from: String,
        edge: String,
        to: String,
    },
    /// Unlink `from` → `to` on `edge`.
    Unlink {
        from: String,
        edge: String,
        to: String,
    },
    /// Visual-mode selection submitted from a grid — `source` names the widget's
    /// data (e.g. the entity type), `keys` are the selected row identities. The
    /// set of actions a selection can drive is defined later; for now the
    /// runtime surfaces it.
    Submit { source: String, keys: Vec<String> },
    /// Edit-mode config change: merge `config`'s keys into the focused leaf's
    /// widget config (so it persists to the layout file).
    SetConfig { config: Value },
    /// An alert rule matched a row — the app logs it locally (the Notices
    /// widget) and forwards it to the server notifier.
    Alert {
        source: String,
        severity: String,
        message: String,
    },
    /// A trusted listener script requested an entity write (create if `id` is
    /// None). The app opens an operator confirm before applying it; the server
    /// validates it (RBAC + no reserved types). `source` names the script's data.
    ScriptWrite {
        source: String,
        type_name: String,
        id: Option<String>,
        props: Value,
    },
}

/// The result of routing a key to the focused widget.
#[derive(Debug, Clone, PartialEq)]
pub enum KeyOutcome {
    /// Not handled — let the tile layer see the key.
    Ignored,
    /// Handled, no effect (e.g. the widget moved its own cursor).
    Consumed,
    /// Handled; the runtime should perform these effects.
    Effect(Vec<Request>),
}

/// The core abstraction. `view` is pure over the snapshot + the widget's own
/// (runtime) state; `on_key` mutates that state and may request effects. A
/// widget never does I/O and never draws.
pub trait Widget {
    fn meta(&self) -> WidgetMeta;
    /// Which server data this widget needs this frame.
    fn data_needs(&self) -> Vec<DataKey>;
    /// Build rows from the snapshot (+ own state). Pure; never fetches.
    fn view(&self, snap: &Snapshot) -> Vec<Row>;
    /// Route a key to the widget; default: ignore (the tile layer handles it).
    /// A key while this widget is focused. Default: the grid's own handling —
    /// a widget with CRUD keys of its own overrides and calls the grid after
    /// asking [`Grid::owns_keys`](super::grid::Grid::owns_keys).
    fn on_key(&mut self, key: Chord, snap: &Snapshot) -> KeyOutcome {
        let Some((c, r)) = self.grid_data(snap) else {
            return KeyOutcome::Ignored;
        };
        let source = self.grid_source();
        match self.grid_mut() {
            Some(g) => grid_key(g, key, &c, &r, &source),
            None => KeyOutcome::Ignored,
        }
    }
    /// The renderer's content area this frame (rows × cols), called before
    /// `view` so a scrolling widget can window to the real size.
    ///
    /// Default: hand it to the grid, if there is one.
    fn on_area(&mut self, w: u16, h: u16) {
        if let Some(g) = self.grid_mut() {
            g.set_area(w, h);
        }
    }
    /// The widget's current interaction mode, shown in its title
    /// (`normal`/`visual`/`edit`). Default: the grid's, if there is one.
    fn mode(&self) -> Option<&str> {
        self.grid().and_then(|g| g.mode_chrome())
    }
    /// How often this widget changes ON ITS OWN, if it does.
    ///
    /// The console redraws when something happens; a widget that streams its
    /// own data has nothing to trigger that, so it declares a cadence here and
    /// the run loop ticks it. `None` (the default) means the widget only
    /// changes when its data or a key does — which costs nothing.
    fn tick_interval(&self) -> Option<std::time::Duration> {
        None
    }
    /// Advance a self-updating widget. Called on the cadence it declared.
    fn on_tick(&mut self) {}
    /// This widget's editable configuration, if it has one. The config modal
    /// renders THIS rather than a copy of its own, so what it shows is always
    /// what would be saved.
    ///
    /// Default: the grid's own config. A grid widget that answered `None` here
    /// while reporting `edit` from `mode()` put the app into "editor open" with
    /// nothing to draw — the operator got a title that said EDIT, keys that
    /// went to an invisible form, and no way to configure the widget at all.
    fn config_json(&self) -> Option<serde_json::Value> {
        self.grid().map(|g| g.config_json())
    }
    /// Called after each data refresh so a widget can raise effects on its own
    /// (e.g. a grid firing alert rules).
    ///
    /// Default: evaluate the grid's alert rules and drain its listener actions.
    fn poll(&mut self, snap: &Snapshot) -> Vec<Request> {
        let Some((c, r)) = self.grid_data(snap) else {
            return Vec::new();
        };
        let source = self.grid_source();
        match self.grid_mut() {
            Some(g) => grid_poll(g, &c, &r, &source),
            None => Vec::new(),
        }
    }
    /// Attach any trusted listener scripts the widget's config asks for, from
    /// the console's script registry. Default: the grid's, if there is one.
    fn attach_scripts(&mut self, registry: &super::script::Registry) {
        if let Some(g) = self.grid_mut() {
            attach_grid(g, registry);
        }
    }

    /// This widget's [`Grid`], if it is grid-backed.
    ///
    /// ONE accessor rather than a method per operation: `:search` is the first
    /// consumer, and every future grid-wide command (sort, clear filters, jump
    /// to a row) reaches the grid through the same door instead of growing the
    /// trait each time. A widget with no grid answers `None` and the command
    /// reports that politely.
    /// The same door, read-only — for the renderer, which is handed widgets
    /// immutably and must not need `&mut` just to ask where a cursor is.
    fn grid(&self) -> Option<&crate::console::grid::Grid> {
        None
    }

    fn grid_mut(&mut self) -> Option<&mut crate::console::grid::Grid> {
        None
    }
    /// This frame's columns and rows for the grid — the ONE thing a grid-backed
    /// widget computes for itself.
    ///
    /// With this, `grid()` and `grid_mut()`, the whole grid contract below is
    /// inherited: keys, polling, clicks, the wheel, the area, the mode chrome,
    /// the config, raw-key capture and script attachment. Every one of those
    /// used to be copied into each widget, and a widget that forgot one lost
    /// that feature SILENTLY — the mouse dead over three panes, a search buffer
    /// eaten by the app's key leaders, a config editor that never drew.
    fn grid_data(&self, _snap: &Snapshot) -> Option<(Vec<Column>, Vec<GridRow>)> {
        None
    }
    /// What this widget's alerts are attributed to (its name in a notice).
    fn grid_source(&self) -> String {
        String::new()
    }
    /// Is the widget capturing free text this frame (e.g. a grid search or rule
    /// prompt)? When true the app feeds it raw keys, bypassing its own key
    /// leaders. Default: whether the grid is capturing.
    fn wants_raw_keys(&self) -> bool {
        self.grid().is_some_and(|g| g.is_capturing())
    }
    /// The trading mode of the data this widget shows — drives its border tint.
    /// Default: `Other` (not money-path). Money-path monitors override this.
    fn data_mode(&self, _snap: &Snapshot) -> DataMode {
        DataMode::Other
    }
    /// A left-click inside the widget's content, at content-relative `(dx, dy)`.
    /// Default: a grid moves its cursor to the clicked row.
    fn on_click(&mut self, _dx: u16, dy: u16, snap: &Snapshot) -> KeyOutcome {
        let Some((c, r)) = self.grid_data(snap) else {
            return KeyOutcome::Ignored;
        };
        match self.grid_mut() {
            Some(g) => {
                if g.click_row(dy, &c, &r) {
                    KeyOutcome::Consumed
                } else {
                    KeyOutcome::Ignored
                }
            }
            None => KeyOutcome::Ignored,
        }
    }
    /// A mouse wheel notch over the widget (`up` = towards the top). Default:
    /// a grid scrolls its cursor.
    fn on_scroll(&mut self, up: bool, snap: &Snapshot) -> KeyOutcome {
        let Some((c, r)) = self.grid_data(snap) else {
            return KeyOutcome::Ignored;
        };
        match self.grid_mut() {
            Some(g) => {
                if g.scroll(up, &c, &r) {
                    KeyOutcome::Consumed
                } else {
                    KeyOutcome::Ignored
                }
            }
            None => KeyOutcome::Ignored,
        }
    }
    /// The record this widget currently has selected, as `{type, id, props}`,
    /// for a Detail pane to follow. Default: none. Records/table widgets report
    /// their cursor row.
    fn selection(&self, _snap: &Snapshot) -> Option<Value> {
        None
    }
}

/// The `{type, id, props}` of the entity `key` in the fetched list at `route`,
/// for a widget's `selection`.
pub(crate) fn entity_selection(
    snap: &Snapshot,
    route: &str,
    type_name: &str,
    key: &str,
) -> Option<Value> {
    let props = snap
        .get(route)
        .and_then(|v| v.get("entities"))
        .and_then(|v| v.as_array())
        .and_then(|es| {
            es.iter()
                .find(|e| e.get("id").and_then(|i| i.as_str()) == Some(key))
        })
        .and_then(|e| e.get("props"))
        .cloned()
        .unwrap_or(Value::Null);
    Some(serde_json::json!({ "type": type_name, "id": key, "props": props }))
}

/// The system trading mode from the broker state: `Live` if any connected
/// broker is real, `Paper` if only paper brokers are connected, else `Testing`
/// (no broker attached — pure simulation).
pub(crate) fn system_mode(snap: &Snapshot) -> DataMode {
    let brokers = snap
        .get("/brokers")
        .and_then(|v| v.get("brokers"))
        .and_then(Value::as_array);
    match brokers {
        Some(bs) if !bs.is_empty() => {
            let live = bs.iter().any(|b| {
                b.get("connected").and_then(Value::as_bool).unwrap_or(false)
                    && !b.get("paper").and_then(Value::as_bool).unwrap_or(true)
            });
            if live {
                DataMode::Live
            } else {
                DataMode::Paper
            }
        }
        _ => DataMode::Testing,
    }
}

/// Per-leaf widget instances, so cursor/scroll state survives refresh
/// (widget-contract.md §1). Keyed by the leaf's runtime id.
pub type Store = HashMap<u64, Box<dyn Widget>>;

// --- built-in widgets --------------------------------------------------------

pub(crate) fn sstr(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or("—").to_string()
}

/// A grid column shorthand.
pub(crate) fn gcol(key: &str, title: &str, align: Align) -> Column {
    Column {
        key: key.into(),
        title: title.into(),
        align,
    }
}

/// Route a key through an embedded grid, mapping its event to a widget outcome
/// (shared by every grid-backed widget).
pub(crate) fn grid_key(
    grid: &mut Grid,
    key: Chord,
    columns: &[Column],
    rows: &[GridRow],
    source: &str,
) -> KeyOutcome {
    use super::grid::GridEvent;
    let ev = grid.handle_key(key, columns, rows);
    // Any listener hook that a key event triggered surfaces immediately.
    let mut reqs: Vec<Request> = pending_alerts(grid, source);
    match ev {
        GridEvent::Consumed => {}
        GridEvent::Ignored if reqs.is_empty() => return KeyOutcome::Ignored,
        GridEvent::Ignored => {}
        GridEvent::Submit(keys) => reqs.push(Request::Submit {
            source: source.to_string(),
            keys,
        }),
        GridEvent::ConfigChanged(config) => reqs.push(Request::SetConfig { config }),
    }
    if reqs.is_empty() {
        KeyOutcome::Consumed
    } else {
        KeyOutcome::Effect(reqs)
    }
}

/// Evaluate a grid's alert rules (and drain any listener notifications) as
/// `Alert` requests (shared by every grid-backed widget's `poll`).
pub(crate) fn grid_poll(
    grid: &mut Grid,
    columns: &[Column],
    rows: &[GridRow],
    source: &str,
) -> Vec<Request> {
    let mut reqs: Vec<Request> = grid
        .poll_alerts(columns, rows)
        .into_iter()
        .map(|fa| alert_request(source, fa))
        .collect();
    reqs.extend(pending_alerts(grid, source));
    reqs
}

/// Drain a grid's listener-produced actions as requests: `notify` → an alert,
/// `write` → a gated entity write the app confirms with the operator.
pub(crate) fn pending_alerts(grid: &mut Grid, source: &str) -> Vec<Request> {
    use super::script::Action;
    let mut reqs: Vec<Request> = grid
        .take_pending()
        .into_iter()
        .filter_map(|a| match a {
            Action::Notify { severity, message } => Some(Request::Alert {
                source: source.to_string(),
                severity,
                message,
            }),
            Action::Write {
                type_name,
                id,
                props,
            } => Some(Request::ScriptWrite {
                source: source.to_string(),
                type_name,
                id,
                props,
            }),
            Action::ShowKeys => Some(Request::ShowKeys),
            // View-reshaping actions are applied inside the grid (push_actions)
            // and never queued to pending; nothing to route here.
            Action::SetFilters(_) | Action::HideColumns(_) | Action::ShowColumns(_) => None,
        })
        .collect();
    // If a listener reshaped the grid's view (filters/columns), persist the new
    // config to the layout — same path an operator edit takes.
    if grid.take_config_dirty() {
        reqs.push(Request::SetConfig {
            config: grid.config_json(),
        });
    }
    reqs
}

/// Attach (or clear) a grid's listener from the console script registry, per
/// its config `script`. Shared by every grid-backed widget's `attach_scripts`.
pub(crate) fn attach_grid(grid: &mut Grid, registry: &super::script::Registry) {
    let name = grid.script_name().map(String::from);
    grid.attach(name.and_then(|n| registry.listener(&n)));
}

pub(crate) fn alert_request(source: &str, fa: super::grid::FiredAlert) -> Request {
    let message = if fa.row.is_empty() {
        fa.message
    } else {
        format!("{} [{}]", fa.message, fa.row)
    };
    Request::Alert {
        source: source.to_string(),
        severity: fa.severity,
        message,
    }
}

/// A payload field as display text, with `—` for "not there".
///
/// A JSON `null` is "not there" exactly as much as a missing key is — it used
/// to fall through to `Value::to_string()` and print the word `null` in a
/// numeric column, and where the field is used as a row KEY (notices `seq`)
/// every null-valued row collided on the identity `"null"`.
pub(crate) fn snum(v: &Value, k: &str) -> String {
    v.get(k)
        .filter(|x| !x.is_null())
        .map(|x| {
            x.as_str()
                .map(String::from)
                .unwrap_or_else(|| x.to_string())
        })
        .unwrap_or_else(|| "—".to_string())
}

/// A cell for a NUMERIC field: the same text [`snum`] renders, plus the value
/// behind it, so a grid rule compares the number rather than its formatting.
///
/// Every widget showing a figure from a payload should build its cell here —
/// one place that knows a number is both a rendering and a quantity.
pub(crate) fn gnum(v: &Value, k: &str) -> super::grid::GridCell {
    let cell = super::grid::GridCell::text(snum(v, k));
    match v.get(k).and_then(Value::as_f64) {
        Some(x) => cell.valued(x),
        None => cell,
    }
}

pub(crate) fn one_route(route: &'static str) -> Vec<DataKey> {
    vec![DataKey::Route(route.to_string())]
}

/// Map an alert severity (`low`/`mid`/`high`/`critical`) to a display tone.
///
/// Normalised through [`valid_severity`](super::grid::valid_severity) rather
/// than matching the words again. The two lists had drifted: the parser accepts
/// `medium` and `crit`, this did not — and severities reaching here come from
/// the SERVER and from listener scripts, which never pass through the parser.
/// A `crit` alert was drawn as ordinary text, which is the one thing a severity
/// column exists to prevent.
pub(crate) fn severity_tone(sev: &str) -> Tone {
    match super::grid::valid_severity(sev) {
        Some("low") => Tone::Muted,
        Some("mid") => Tone::Warn,
        Some("high") | Some("critical") => Tone::Danger,
        _ => Tone::Text,
    }
}

/// The display label for an entity: its first string prop, else its id tail.
pub(crate) fn entity_label(e: &Value) -> String {
    if let Some(props) = e.get("props").and_then(Value::as_object) {
        for v in props.values() {
            if let Some(s) = v.as_str() {
                if !s.is_empty() {
                    return s.to_string();
                }
            }
        }
    }
    let id = e.get("id").and_then(Value::as_str).unwrap_or("?");
    id.chars()
        .rev()
        .take(8)
        .collect::<String>()
        .chars()
        .rev()
        .collect()
}

/// The entity type names available for `records:<type>` picker entries, read
/// from a fetched `/entity/types` in the snapshot.
pub fn entity_types(snap: &Snapshot) -> Vec<String> {
    snap.get("/entity/types")
        .and_then(|v| v.get("types"))
        .and_then(Value::as_array)
        .map(|ts| {
            ts.iter()
                .filter_map(|t| t.get("name").and_then(Value::as_str).map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

/// Render a JSON prop value as a table cell string.
pub(crate) fn prop_str(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Number(n)) => n.to_string(),
        Some(other) => other.to_string(),
    }
}

/// Build a widget from its kind name + config. Returns `None` for an unknown
/// kind (the caller renders a "unknown widget" cell). Scripted widgets resolve
/// separately, through the script registry.
pub fn build(kind: &str, config: &BTreeMap<String, Value>) -> Option<Box<dyn Widget>> {
    match kind {
        "account" => Some(Box::new(AccountWidget)),
        "bots" => Some(Box::new(BotsWidget::new(config))),
        "brokers" => Some(Box::new(BrokersWidget::new(config))),
        "flow" => Some(Box::new(FlowWidget)),
        "runs" => Some(Box::new(RunsWidget::new(config))),
        "alerts" => Some(Box::new(AlertsWidget::new(config))),
        "records" => Some(Box::new(RecordsWidget::new(config))),
        "table" => Some(Box::new(TableWidget::new(config))),
        "notices" => Some(Box::new(NoticesWidget::new(config))),
        "detail" => Some(Box::new(DetailWidget)),
        // A self-streaming demo table — needs no server, so the console can be
        // driven and designed with nothing running.
        "mock" => Some(Box::new(MockWidget::new(config))),
        // A grid fed by a data source rather than a server route.
        "source" => Some(Box::new(SourceWidget::new(config))),
        // The supervisor's own status board.
        "sources" => Some(Box::new(SourcesWidget::new(config))),
        "plugins" => Some(Box::new(PluginsWidget::new())),
        "empty" => Some(Box::new(EmptyWidget)),
        _ => None,
    }
}

/// The built-in widget kinds, for the `Ctrl-w n` picker.
pub fn catalog() -> &'static [&'static str] {
    &[
        "account", "bots", "brokers", "flow", "runs", "alerts", "notices", "detail", "plugins",
        "source", "sources", "mock",
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Every kind that is grid-backed answers the WHOLE grid contract.
    ///
    /// This is the class test. Each capability below used to be copied into
    /// each widget, so forgetting one broke that feature silently for that
    /// widget alone: the mouse was dead over `mock`/`source`/`sources`, their
    /// search buffers were eaten by the app's key leaders, and `source` and
    /// `sources` reported `edit` mode with no config for the editor to draw —
    /// which armed the modal over a form that never appeared, leaving the
    /// widget the operator was told to configure unconfigurable. The contract
    /// is now inherited from `grid()`/`grid_data()`, and this asserts that no
    /// kind opts out of a piece of it by accident.
    #[test]
    fn every_grid_backed_widget_inherits_the_whole_grid_contract() {
        let cfg: BTreeMap<String, Value> = [("type".to_string(), json!("trader"))]
            .into_iter()
            .collect();
        let mut checked = 0;
        for kind in catalog().iter().chain(["records", "table"].iter()) {
            let mut w = build(kind, &cfg).unwrap_or_else(|| panic!("{kind} builds"));
            let snap = Snapshot::default();
            if w.grid().is_none() {
                continue; // account/flow/detail/plugins are not grids by design
            }
            checked += 1;
            assert!(
                w.grid_data(&snap).is_some(),
                "{kind}: a grid widget must say what its columns and rows are"
            );
            assert!(
                w.config_json().is_some(),
                "{kind}: a grid widget the editor can open must have a config to show"
            );
            // `mode()` and `config_json()` must agree: the app derives
            // "editor open" from the first and draws from the second.
            w.on_area(40, 10);
            assert!(!w.wants_raw_keys(), "{kind}: not capturing to begin with");
            let slash = crate::console::trie::Chord {
                code: crossterm::event::KeyCode::Char('/'),
                ctrl: false,
                alt: false,
            };
            w.on_key(slash, &snap);
            assert!(
                w.wants_raw_keys(),
                "{kind}: a grid capturing a search must claim raw keys, or the \
                 app's `:`/`g`/digit leaders eat the buffer"
            );
            assert!(
                w.mode().is_some(),
                "{kind}: the search mode shows in the title"
            );
        }
        assert!(checked >= 9, "the grid widgets were actually exercised");
    }

    #[test]
    fn pending_alerts_persists_a_listener_view_reshape() {
        use crate::console::script::Action;
        let mut g = Grid::from_config(&BTreeMap::new());
        // A Notify still maps to an Alert; no reshape → no SetConfig.
        g.push_actions(vec![Action::Notify {
            severity: "low".into(),
            message: "hi".into(),
        }]);
        let reqs = pending_alerts(&mut g, "table");
        assert_eq!(reqs.len(), 1);
        assert!(matches!(reqs[0], Request::Alert { .. }));
        // A view reshape (hide a column) → a SetConfig whose config reflects it.
        g.push_actions(vec![Action::HideColumns(vec!["pnl".into()])]);
        let reqs = pending_alerts(&mut g, "table");
        let cfg = reqs
            .iter()
            .find_map(|r| match r {
                Request::SetConfig { config } => Some(config),
                _ => None,
            })
            .expect("a SetConfig is emitted after a reshape");
        let hidden = cfg.get("hidden").and_then(|v| v.as_array()).unwrap();
        assert!(hidden.iter().any(|v| v.as_str() == Some("pnl")));
        // Nothing pending or dirty now → no requests.
        assert!(pending_alerts(&mut g, "table").is_empty());
    }

    #[test]
    fn bots_widget_builds_rows_with_stable_keys() {
        let mut snap = Snapshot::default();
        snap.insert(
            "/bots",
            json!({"bots": [
                {"name": "band1", "instrument": "BTC-USD", "state": "RUNNING", "position": "0.02"},
                {"name": "sma-x", "instrument": "ETH-USD", "state": "PAUSED", "position": "0.00"}
            ]}),
        );
        // The widget shapes columns + semantically-toned rows for the grid.
        let (cols, rows) = BotsWidget::new(&BTreeMap::new()).data(&snap);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].key, "band1", "row key is identity, not index");
        assert_eq!(rows[0].cells[0].text, "band1");
        assert_eq!(rows[0].cells[2].tone, Tone::Ok, "RUNNING is ok-toned");
        assert_eq!(rows[1].cells[2].tone, Tone::Muted, "PAUSED is muted");
        assert_eq!(cols[3].align, Align::Right, "position right-aligned");
    }

    #[test]
    fn runs_widget_colors_return_by_sign() {
        let mut snap = Snapshot::default();
        snap.insert(
            "/runs",
            json!({"runs": [
                {"id": "7f2a", "kind": "live", "symbol": "BTC-USD", "total_return": 0.021},
                {"id": "6c1d", "kind": "backtest", "symbol": "ETH-USD", "total_return": -0.004}
            ]}),
        );
        let (_cols, rows) = RunsWidget::new(&BTreeMap::new()).data(&snap);
        assert_eq!(rows[0].cells[3].text, "+2.10%");
        assert_eq!(rows[0].cells[3].tone, Tone::Ok);
        assert_eq!(rows[1].cells[3].tone, Tone::Danger);
    }

    #[test]
    fn records_widget_cursor_and_delete_arm() {
        use crate::console::trie::Chord;
        use crossterm::event::KeyCode;
        let mut cfg = BTreeMap::new();
        cfg.insert("type".into(), json!("trader"));
        let mut w = RecordsWidget::new(&cfg);
        w.on_area(40, 10);
        let mut snap = Snapshot::default();
        snap.insert(
            "/entity/of/trader",
            json!({"entities":[
                {"id":"entity:a1","props":{"name":"Ada"}},
                {"id":"entity:g1","props":{"name":"Grace"}}
            ]}),
        );
        let ch = |c: char| Chord {
            code: KeyCode::Char(c),
            ctrl: false,
            alt: false,
        };
        // first j moves the grid cursor to the second row (by identity); the
        // rendered cursor row is the focus bar.
        assert_eq!(w.on_key(ch('j'), &snap), KeyOutcome::Consumed);
        let rows = w.view(&snap);
        // rows[0] = header, rows[1] = Ada, rows[2] = Grace (cursor → Focus).
        assert!(
            rows[2].cells.iter().all(|c| c.tone == Tone::Focus),
            "{:?}",
            rows[2]
        );
        // dd deletes the cursor record: first d arms, second d emits Delete.
        assert_eq!(w.on_key(ch('d'), &snap), KeyOutcome::Consumed);
        assert_eq!(
            w.on_key(ch('d'), &snap),
            KeyOutcome::Effect(vec![Request::Delete {
                type_name: "trader".into(),
                id: "entity:g1".into()
            }])
        );
        // Enter on a row opens it
        assert_eq!(
            w.on_key(
                Chord {
                    code: KeyCode::Enter,
                    ctrl: false,
                    alt: false
                },
                &snap
            ),
            KeyOutcome::Effect(vec![Request::Edit {
                type_name: "trader".into(),
                id: "entity:g1".into()
            }])
        );
    }

    #[test]
    fn records_widget_r_opens_relations() {
        use crate::console::trie::Chord;
        use crossterm::event::KeyCode;
        let mut cfg = BTreeMap::new();
        cfg.insert("type".into(), json!("trader"));
        let mut w = RecordsWidget::new(&cfg);
        let mut snap = Snapshot::default();
        snap.insert(
            "/entity/of/trader",
            json!({"entities":[{"id":"entity:a1","props":{"name":"Ada"}}]}),
        );
        let outcome = w.on_key(
            Chord {
                code: KeyCode::Char('r'),
                ctrl: false,
                alt: false,
            },
            &snap,
        );
        assert_eq!(
            outcome,
            KeyOutcome::Effect(vec![Request::Relations {
                type_name: "trader".into(),
                id: "entity:a1".into()
            }])
        );
    }

    #[test]
    fn entity_types_reads_the_schema_list() {
        let mut snap = Snapshot::default();
        snap.insert(
            "/entity/types",
            json!({"types":[{"name":"trader"},{"name":"desk"}]}),
        );
        assert_eq!(
            entity_types(&snap),
            vec!["trader".to_string(), "desk".to_string()]
        );
    }

    #[test]
    fn system_mode_reflects_broker_state() {
        let mut snap = Snapshot::default();
        // No broker attached → pure simulation.
        assert_eq!(system_mode(&snap), DataMode::Testing);
        // A connected paper broker → paper.
        snap.insert(
            "/brokers",
            json!({"brokers":[{"connected":true,"paper":true}]}),
        );
        assert_eq!(system_mode(&snap), DataMode::Paper);
        // A connected real broker → live.
        snap.insert(
            "/brokers",
            json!({"brokers":[{"connected":true,"paper":false}]}),
        );
        assert_eq!(system_mode(&snap), DataMode::Live);
        // Money-path widgets report it; entity data is Other.
        assert_eq!(AccountWidget.data_mode(&snap), DataMode::Live);
        assert_eq!(
            BotsWidget::new(&BTreeMap::new()).data_mode(&snap),
            DataMode::Live
        );
        assert_eq!(
            TableWidget::new(&BTreeMap::new()).data_mode(&snap),
            DataMode::Other
        );
    }

    #[test]
    fn migrated_bots_widget_has_grid_interaction() {
        use crate::console::trie::Chord;
        use crossterm::event::KeyCode;
        let mut snap = Snapshot::default();
        snap.insert(
            "/bots",
            json!({"bots":[
                {"name":"band1","instrument":"BTC-USD","state":"RUNNING","position":"0.02"},
                {"name":"sma-x","instrument":"ETH-USD","state":"PAUSED","position":"0.00"}
            ]}),
        );
        let mut w = BotsWidget::new(&BTreeMap::new());
        w.on_area(40, 10);
        // Renders an uppercase header + a row per bot.
        let rows = w.view(&snap);
        assert_eq!(rows[0].cells[0].text, "NAME", "header row");
        assert!(rows
            .iter()
            .any(|r| r.cells.iter().any(|c| c.text == "band1")));
        // Normal mode shows no chrome; it still consumes navigation keys.
        assert_eq!(w.mode(), None);
        let ch = |c| Chord {
            code: KeyCode::Char(c),
            ctrl: false,
            alt: false,
        };
        assert_eq!(w.on_key(ch('j'), &snap), KeyOutcome::Consumed);
        assert_eq!(w.on_key(ch('/'), &snap), KeyOutcome::Consumed);
        assert_eq!(w.mode(), Some("search"));
    }

    #[test]
    fn missing_data_yields_no_rows_not_a_panic() {
        let empty = Snapshot::default();
        assert!(BotsWidget::new(&BTreeMap::new()).data(&empty).1.is_empty());
        assert!(RunsWidget::new(&BTreeMap::new()).data(&empty).1.is_empty());
    }

    #[test]
    fn build_resolves_known_kinds_and_declares_needs() {
        let cfg = BTreeMap::new();
        let w = build("bots", &cfg).expect("bots is a kind");
        assert_eq!(w.data_needs(), vec![DataKey::Route("/bots".into())]);
        assert!(build("nope", &cfg).is_none());
        // Every catalog kind builds, in one of three categories.
        for kind in catalog() {
            let w = build(kind, &cfg).unwrap_or_else(|| panic!("catalog kind {kind} builds"));
            match *kind {
                // LOCAL: notices/detail read console state, `mock` generates its
                // own stream, and `sources` reports on services already running
                // — asking for a source there would start one just by looking
                // at the list.
                "notices" | "detail" | "mock" | "sources" => {
                    assert!(w.data_needs().is_empty(), "{kind} is local, no route");
                }
                // CONFIGURED: a source-backed grid needs nothing until the
                // operator names a source. Declaring one while unconfigured
                // would start a service with an empty name.
                "source" => {
                    assert!(w.data_needs().is_empty(), "unconfigured, so nothing to run");
                    let named = build(
                        "source",
                        &BTreeMap::from([("source".to_string(), json!("books"))]),
                    )
                    .expect("source builds");
                    assert_eq!(
                        named.data_needs(),
                        vec![DataKey::Source("books".into())],
                        "once named it asks for a SOURCE, not a route"
                    );
                }
                // Everything else is a server route.
                _ => assert!(!w.data_needs().is_empty(), "{kind} declares data"),
            }
        }
    }

    /// A source-backed grid says WHY it is empty. An unconfigured one and a
    /// configured-but-not-running one are different problems with different
    /// fixes, and a blank box is neither.
    #[test]
    fn a_source_grid_explains_an_empty_box_instead_of_showing_one() {
        let snap = Snapshot::default();
        let unconfigured = SourceWidget::new(&BTreeMap::new());
        let (_, rows) = unconfigured.data(&snap);
        assert!(
            rows[0].cells[0].text.contains("no data source selected"),
            "got {:?}",
            rows[0].cells[0].text
        );

        let cfg = BTreeMap::from([("source".to_string(), json!("books"))]);
        let named = SourceWidget::new(&cfg);
        let (_, rows) = named.data(&snap);
        assert!(
            rows[0].cells[0].text.contains("books")
                && rows[0].cells[0].text.contains("not running"),
            "got {:?}",
            rows[0].cells[0].text
        );

        // Once the supervisor has produced something, the table is the table.
        let mut snap = Snapshot::default();
        snap.set_source(
            "books",
            SourceView {
                table: Table::of(&["title"], vec![crate::console::table::row("a", &["Dune"])]),
                state: "running".into(),
                error: None,
                received: 1,
                quiet_for: Some(0),
                dropped: 0,
            },
        );
        let (cols, rows) = named.data(&snap);
        assert_eq!(cols[0].title, "title");
        assert_eq!(rows[0].cells[0].text, "Dune");
    }

    /// The status board's whole job: a source that connected and then went
    /// silent must not read like a healthy one with nothing to say.
    #[test]
    fn the_status_board_separates_quiet_from_dead() {
        let mut snap = Snapshot::default();
        snap.set_source(
            "live",
            SourceView {
                table: Table::empty(),
                state: "running".into(),
                error: None,
                received: 12,
                quiet_for: Some(3),
                dropped: 0,
            },
        );
        snap.set_source(
            "dead",
            SourceView {
                table: Table::empty(),
                state: "failed".into(),
                error: Some("connection refused".into()),
                received: 0,
                quiet_for: None,
                dropped: 0,
            },
        );
        let w = SourcesWidget::new(&BTreeMap::new());
        let (_, rows) = w.data(&snap);
        // Sorted by name, so `dead` first.
        assert_eq!(rows[0].key, "dead");
        assert_eq!(rows[0].cells[1].text, "failed");
        assert_eq!(rows[0].cells[1].tone, Tone::Danger);
        assert_eq!(
            rows[0].cells[4].text, "never",
            "it has never delivered a row"
        );
        assert_eq!(rows[0].cells[5].text, "connection refused");
        assert_eq!(rows[1].key, "live");
        assert_eq!(rows[1].cells[3].text, "12", "seen 12 even though empty now");
        assert_eq!(rows[1].cells[4].text, "3s");
    }

    /// A source dropped from the config must not leave its last rows on screen
    /// looking live.
    #[test]
    fn forgetting_a_source_clears_what_it_left_behind() {
        let mut snap = Snapshot::default();
        snap.set_source("gone", SourceView::default());
        snap.set_source("kept", SourceView::default());
        snap.retain_sources(&["kept".to_string()]);
        assert!(snap.source("gone").is_none());
        assert!(snap.source("kept").is_some());
        assert_eq!(snap.source_names(), vec!["kept".to_string()]);
    }

    #[test]
    fn monitor_widgets_parse_their_routes() {
        let mut snap = Snapshot::default();
        snap.insert(
            "/account",
            json!({"equity":"10412.50","allocated":"6200","exposure":"3120","kill_switch":true}),
        );
        let acct = AccountWidget.view(&snap);
        assert_eq!(acct[0].cells[1].text, "10412.50");
        assert_eq!(acct[3].cells[1].text, "TRIPPED");
        assert_eq!(acct[3].cells[1].tone, Tone::Danger);

        snap.insert("/brokers", json!({"brokers":[{"name":"coinbase","connected":true,"paper":false,"credentialsResolved":true}]}));
        let (_bc, brk) = BrokersWidget::new(&BTreeMap::new()).data(&snap);
        assert_eq!(brk[0].cells[2].text, "LIVE");
        assert_eq!(brk[0].cells[2].tone, Tone::Warn);

        snap.insert("/metrics", Value::String(
            "quant_orders_proposed 41\nquant_orders_approved 38\nquant_fills 36\nquant_orders_rejected{code=\"X\"} 3\n".into()));
        let flow = FlowWidget.view(&snap);
        assert_eq!(flow[0].cells[1].text, "41");
        assert_eq!(flow[3].cells[1].text, "3");
        assert_eq!(flow[3].cells[1].tone, Tone::Danger);
    }

    /// A severity spelled the way the rest of the system accepts it must TONE
    /// the way the rest of the system means it. The parser took `medium`/`crit`
    /// and this did not — and these strings arrive from the server and from
    /// listener scripts, neither of which goes through the parser, so a `crit`
    /// alert was drawn as ordinary text.
    #[test]
    fn every_accepted_severity_spelling_tones_as_itself() {
        for (spelling, want) in [
            ("low", Tone::Muted),
            ("mid", Tone::Warn),
            ("medium", Tone::Warn),
            ("high", Tone::Danger),
            ("critical", Tone::Danger),
            ("crit", Tone::Danger),
            ("CRITICAL", Tone::Danger),
        ] {
            assert_eq!(severity_tone(spelling), want, "{spelling}");
        }
        // Anything the system would not accept as a severity stays plain.
        assert_eq!(severity_tone("banana"), Tone::Text);
        assert_eq!(severity_tone(""), Tone::Text);
    }
}
