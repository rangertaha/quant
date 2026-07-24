//! The `Widget` trait — the core abstraction (widget-contract.md §1). Built-in
//! and (later) scripted widgets are the SAME interface: TEA at the leaf. A
//! widget is pure over its config + a data [`Snapshot`]; it never does I/O and
//! never draws — `view` returns semantic [`Row`]s that the renderer paints, and
//! `on_key` returns effect requests the runtime fulfils. The async fetch layer
//! that fills the snapshot is a later stage; here the snapshot is just handed in.

use std::collections::{BTreeMap, HashMap};

use crossterm::event::KeyCode;
use serde_json::Value;

use super::grid::{Column, Grid, GridCell, GridRow};
use super::trie::Chord;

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

/// A server data dependency, by route key. The runtime fetches/coalesces these.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum DataKey {
    Route(String),
}

/// Server data available to `view`, keyed by route. Filled by the fetch layer
/// (a later stage); `view` only reads it.
#[derive(Debug, Default, Clone)]
pub struct Snapshot {
    data: HashMap<String, Value>,
}

impl Snapshot {
    pub fn insert(&mut self, route: impl Into<String>, v: Value) {
        self.data.insert(route.into(), v);
    }
    pub fn get(&self, route: &str) -> Option<&Value> {
        self.data.get(route)
    }
}

/// An effect a widget's `on_key` asks the runtime to perform (the widget never
/// performs I/O itself).
#[derive(Debug, Clone, PartialEq)]
pub enum Request {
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
    fn on_key(&mut self, _key: Chord, _snap: &Snapshot) -> KeyOutcome {
        KeyOutcome::Ignored
    }
    /// The renderer's content area this frame (rows × cols), called before
    /// `view` so a scrolling widget can window to the real size. Default: no-op.
    fn on_area(&mut self, _w: u16, _h: u16) {}
    /// The widget's current interaction mode, shown in its title
    /// (`normal`/`visual`/`edit`). Default: no mode chrome.
    fn mode(&self) -> Option<&str> {
        None
    }
    /// Called after each data refresh so a widget can raise effects on its own
    /// (e.g. a grid firing alert rules). Default: no effects.
    fn poll(&mut self, _snap: &Snapshot) -> Vec<Request> {
        Vec::new()
    }
    /// Attach any trusted listener scripts the widget's config asks for, from
    /// the console's script registry. Default: no scripts. Called by the app.
    fn attach_scripts(&mut self, _registry: &super::script::Registry) {}
    /// Is the widget capturing free text this frame (e.g. a grid search or rule
    /// prompt)? When true the app feeds it raw keys, bypassing its own key
    /// leaders. Default: false.
    fn wants_raw_keys(&self) -> bool {
        false
    }
    /// The trading mode of the data this widget shows — drives its border tint.
    /// Default: `Other` (not money-path). Money-path monitors override this.
    fn data_mode(&self, _snap: &Snapshot) -> DataMode {
        DataMode::Other
    }
    /// A left-click inside the widget's content, at content-relative `(dx, dy)`.
    /// Default: ignore. Grids move their cursor to the clicked row.
    fn on_click(&mut self, _dx: u16, _dy: u16, _snap: &Snapshot) -> KeyOutcome {
        KeyOutcome::Ignored
    }
    /// A mouse wheel notch over the widget (`up` = towards the top). Default:
    /// ignore. Grids scroll their cursor.
    fn on_scroll(&mut self, _up: bool, _snap: &Snapshot) -> KeyOutcome {
        KeyOutcome::Ignored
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

fn sstr(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or("—").to_string()
}

/// A grid column shorthand.
fn gcol(key: &str, title: &str, align: Align) -> Column {
    Column {
        key: key.into(),
        title: title.into(),
        align,
    }
}

/// Route a key through an embedded grid, mapping its event to a widget outcome
/// (shared by every grid-backed widget).
fn grid_key(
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
fn grid_poll(grid: &mut Grid, columns: &[Column], rows: &[GridRow], source: &str) -> Vec<Request> {
    let mut reqs: Vec<Request> = grid
        .poll_alerts(columns, rows)
        .into_iter()
        .map(|fa| alert_request(source, fa))
        .collect();
    reqs.extend(pending_alerts(grid, source));
    reqs
}

/// Drain a grid's listener-produced notifications as `Alert` requests.
fn pending_alerts(grid: &mut Grid, source: &str) -> Vec<Request> {
    grid.take_pending()
        .into_iter()
        .map(|fa| alert_request(source, fa))
        .collect()
}

/// Attach (or clear) a grid's listener from the console script registry, per
/// its config `script`. Shared by every grid-backed widget's `attach_scripts`.
fn attach_grid(grid: &mut Grid, registry: &super::script::Registry) {
    let name = grid.script_name().map(String::from);
    grid.attach(name.and_then(|n| registry.listener(&n)));
}

fn alert_request(source: &str, fa: super::grid::FiredAlert) -> Request {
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

/// The bot fleet — one row per bot, on the shared Grid (scroll/search/visual/
/// edit for free; `RUNNING` stays ok-toned).
pub struct BotsWidget {
    grid: Grid,
}

impl BotsWidget {
    pub fn new(config: &BTreeMap<String, Value>) -> BotsWidget {
        BotsWidget {
            grid: Grid::from_config(config),
        }
    }
    fn data(&self, snap: &Snapshot) -> (Vec<Column>, Vec<GridRow>) {
        let columns = vec![
            gcol("name", "name", Align::Left),
            gcol("instrument", "instrument", Align::Left),
            gcol("state", "state", Align::Left),
            gcol("position", "position", Align::Right),
        ];
        let rows = snap
            .get("/bots")
            .and_then(|v| v.get("bots"))
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .map(|b| {
                        let state = sstr(b, "state");
                        let stone = if state == "RUNNING" {
                            Tone::Ok
                        } else {
                            Tone::Muted
                        };
                        GridRow {
                            key: sstr(b, "name"),
                            cells: vec![
                                GridCell::text(sstr(b, "name")),
                                GridCell::text(sstr(b, "instrument")),
                                GridCell::text(state).toned(stone),
                                GridCell::text(sstr(b, "position")),
                            ],
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        (columns, rows)
    }
}

impl Widget for BotsWidget {
    fn meta(&self) -> WidgetMeta {
        WidgetMeta {
            min_w: 24,
            min_h: 3,
        }
    }
    fn data_needs(&self) -> Vec<DataKey> {
        vec![DataKey::Route("/bots".into())]
    }
    fn data_mode(&self, snap: &Snapshot) -> DataMode {
        system_mode(snap)
    }
    fn view(&self, snap: &Snapshot) -> Vec<Row> {
        let (c, r) = self.data(snap);
        self.grid.render(&c, &r)
    }
    fn on_key(&mut self, key: Chord, snap: &Snapshot) -> KeyOutcome {
        let (c, r) = self.data(snap);
        grid_key(&mut self.grid, key, &c, &r, "bots")
    }
    fn poll(&mut self, snap: &Snapshot) -> Vec<Request> {
        let (c, r) = self.data(snap);
        grid_poll(&mut self.grid, &c, &r, "bots")
    }
    fn attach_scripts(&mut self, registry: &super::script::Registry) {
        attach_grid(&mut self.grid, registry);
    }
    fn on_area(&mut self, w: u16, h: u16) {
        self.grid.set_area(w, h);
    }
    fn mode(&self) -> Option<&str> {
        self.grid.mode_chrome()
    }
    fn wants_raw_keys(&self) -> bool {
        self.grid.is_capturing()
    }
    fn on_click(&mut self, _dx: u16, dy: u16, snap: &Snapshot) -> KeyOutcome {
        let (c, r) = self.data(snap);
        if self.grid.click_row(dy, &c, &r) {
            KeyOutcome::Consumed
        } else {
            KeyOutcome::Ignored
        }
    }
    fn on_scroll(&mut self, up: bool, snap: &Snapshot) -> KeyOutcome {
        let (c, r) = self.data(snap);
        if self.grid.scroll(up, &c, &r) {
            KeyOutcome::Consumed
        } else {
            KeyOutcome::Ignored
        }
    }
}

/// The recent runs — id, kind, symbol, return (formatted `+x.xx%`, colored by
/// sign), on the shared Grid.
pub struct RunsWidget {
    grid: Grid,
}

impl RunsWidget {
    pub fn new(config: &BTreeMap<String, Value>) -> RunsWidget {
        RunsWidget {
            grid: Grid::from_config(config),
        }
    }
    fn data(&self, snap: &Snapshot) -> (Vec<Column>, Vec<GridRow>) {
        let columns = vec![
            gcol("id", "id", Align::Left),
            gcol("kind", "kind", Align::Left),
            gcol("symbol", "symbol", Align::Left),
            gcol("return", "return", Align::Right),
        ];
        let rows = snap
            .get("/runs")
            .and_then(|v| v.get("runs"))
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .map(|r| {
                        let ret = r.get("total_return").and_then(Value::as_f64).unwrap_or(0.0);
                        let tone = if ret >= 0.0 { Tone::Ok } else { Tone::Danger };
                        GridRow {
                            key: sstr(r, "id"),
                            cells: vec![
                                GridCell::text(sstr(r, "id")),
                                GridCell::text(sstr(r, "kind")),
                                GridCell::text(sstr(r, "symbol")),
                                GridCell::text(format!("{:+.2}%", ret * 100.0)).toned(tone),
                            ],
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        (columns, rows)
    }
}

impl Widget for RunsWidget {
    fn meta(&self) -> WidgetMeta {
        WidgetMeta {
            min_w: 24,
            min_h: 3,
        }
    }
    fn data_needs(&self) -> Vec<DataKey> {
        vec![DataKey::Route("/runs".into())]
    }
    fn view(&self, snap: &Snapshot) -> Vec<Row> {
        let (c, r) = self.data(snap);
        self.grid.render(&c, &r)
    }
    fn on_key(&mut self, key: Chord, snap: &Snapshot) -> KeyOutcome {
        let (c, r) = self.data(snap);
        grid_key(&mut self.grid, key, &c, &r, "runs")
    }
    fn poll(&mut self, snap: &Snapshot) -> Vec<Request> {
        let (c, r) = self.data(snap);
        grid_poll(&mut self.grid, &c, &r, "runs")
    }
    fn attach_scripts(&mut self, registry: &super::script::Registry) {
        attach_grid(&mut self.grid, registry);
    }
    fn on_area(&mut self, w: u16, h: u16) {
        self.grid.set_area(w, h);
    }
    fn mode(&self) -> Option<&str> {
        self.grid.mode_chrome()
    }
    fn wants_raw_keys(&self) -> bool {
        self.grid.is_capturing()
    }
    fn on_click(&mut self, _dx: u16, dy: u16, snap: &Snapshot) -> KeyOutcome {
        let (c, r) = self.data(snap);
        if self.grid.click_row(dy, &c, &r) {
            KeyOutcome::Consumed
        } else {
            KeyOutcome::Ignored
        }
    }
    fn on_scroll(&mut self, up: bool, snap: &Snapshot) -> KeyOutcome {
        let (c, r) = self.data(snap);
        if self.grid.scroll(up, &c, &r) {
            KeyOutcome::Consumed
        } else {
            KeyOutcome::Ignored
        }
    }
}

fn snum(v: &Value, k: &str) -> String {
    v.get(k)
        .map(|x| {
            x.as_str()
                .map(String::from)
                .unwrap_or_else(|| x.to_string())
        })
        .unwrap_or_else(|| "—".to_string())
}

fn one_route(route: &'static str) -> Vec<DataKey> {
    vec![DataKey::Route(route.to_string())]
}

/// The account summary — equity, allocated, exposure, kill switch.
pub struct AccountWidget;

impl Widget for AccountWidget {
    fn meta(&self) -> WidgetMeta {
        WidgetMeta {
            min_w: 20,
            min_h: 2,
        }
    }
    fn data_needs(&self) -> Vec<DataKey> {
        one_route("/account")
    }
    fn data_mode(&self, snap: &Snapshot) -> DataMode {
        system_mode(snap)
    }
    fn view(&self, snap: &Snapshot) -> Vec<Row> {
        let Some(a) = snap.get("/account") else {
            return Vec::new();
        };
        let kill = a
            .get("kill_switch")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        vec![
            Row {
                key: "equity".into(),
                cells: vec![Cell::text("equity"), Cell::num(snum(a, "equity"))],
            },
            Row {
                key: "allocated".into(),
                cells: vec![Cell::text("allocated"), Cell::num(snum(a, "allocated"))],
            },
            Row {
                key: "exposure".into(),
                cells: vec![Cell::text("exposure"), Cell::num(snum(a, "exposure"))],
            },
            Row {
                key: "kill".into(),
                cells: vec![
                    Cell::text("kill-switch"),
                    Cell::text(if kill { "TRIPPED" } else { "ok" }).toned(if kill {
                        Tone::Danger
                    } else {
                        Tone::Ok
                    }),
                ],
            },
        ]
    }
}

/// The connectable brokers — link/mode/creds, on the shared Grid.
pub struct BrokersWidget {
    grid: Grid,
}

impl BrokersWidget {
    pub fn new(config: &BTreeMap<String, Value>) -> BrokersWidget {
        BrokersWidget {
            grid: Grid::from_config(config),
        }
    }
    fn data(&self, snap: &Snapshot) -> (Vec<Column>, Vec<GridRow>) {
        let columns = vec![
            gcol("name", "name", Align::Left),
            gcol("link", "link", Align::Left),
            gcol("mode", "mode", Align::Left),
            gcol("creds", "creds", Align::Left),
        ];
        let rows = snap
            .get("/brokers")
            .and_then(|v| v.get("brokers"))
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .map(|b| {
                        let connected =
                            b.get("connected").and_then(Value::as_bool).unwrap_or(false);
                        let paper = b.get("paper").and_then(Value::as_bool).unwrap_or(true);
                        let creds = b
                            .get("credentialsResolved")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        GridRow {
                            key: sstr(b, "name"),
                            cells: vec![
                                GridCell::text(sstr(b, "name")),
                                GridCell::text(if connected {
                                    "● connected"
                                } else {
                                    "○ standby"
                                })
                                .toned(if connected {
                                    Tone::Ok
                                } else {
                                    Tone::Muted
                                }),
                                GridCell::text(if paper { "paper" } else { "LIVE" })
                                    .toned(if paper { Tone::Muted } else { Tone::Warn }),
                                GridCell::text(if creds { "creds ok" } else { "—" })
                                    .toned(if creds { Tone::Ok } else { Tone::Muted }),
                            ],
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        (columns, rows)
    }
}

impl Widget for BrokersWidget {
    fn meta(&self) -> WidgetMeta {
        WidgetMeta {
            min_w: 28,
            min_h: 3,
        }
    }
    fn data_needs(&self) -> Vec<DataKey> {
        one_route("/brokers")
    }
    fn data_mode(&self, snap: &Snapshot) -> DataMode {
        system_mode(snap)
    }
    fn view(&self, snap: &Snapshot) -> Vec<Row> {
        let (c, r) = self.data(snap);
        self.grid.render(&c, &r)
    }
    fn on_key(&mut self, key: Chord, snap: &Snapshot) -> KeyOutcome {
        let (c, r) = self.data(snap);
        grid_key(&mut self.grid, key, &c, &r, "brokers")
    }
    fn poll(&mut self, snap: &Snapshot) -> Vec<Request> {
        let (c, r) = self.data(snap);
        grid_poll(&mut self.grid, &c, &r, "brokers")
    }
    fn attach_scripts(&mut self, registry: &super::script::Registry) {
        attach_grid(&mut self.grid, registry);
    }
    fn on_area(&mut self, w: u16, h: u16) {
        self.grid.set_area(w, h);
    }
    fn mode(&self) -> Option<&str> {
        self.grid.mode_chrome()
    }
    fn wants_raw_keys(&self) -> bool {
        self.grid.is_capturing()
    }
    fn on_click(&mut self, _dx: u16, dy: u16, snap: &Snapshot) -> KeyOutcome {
        let (c, r) = self.data(snap);
        if self.grid.click_row(dy, &c, &r) {
            KeyOutcome::Consumed
        } else {
            KeyOutcome::Ignored
        }
    }
    fn on_scroll(&mut self, up: bool, snap: &Snapshot) -> KeyOutcome {
        let (c, r) = self.data(snap);
        if self.grid.scroll(up, &c, &r) {
            KeyOutcome::Consumed
        } else {
            KeyOutcome::Ignored
        }
    }
}

/// Order-flow counters parsed from the Prometheus `/metrics` text.
pub struct FlowWidget;

impl Widget for FlowWidget {
    fn meta(&self) -> WidgetMeta {
        WidgetMeta {
            min_w: 24,
            min_h: 2,
        }
    }
    fn data_needs(&self) -> Vec<DataKey> {
        one_route("/metrics")
    }
    fn data_mode(&self, snap: &Snapshot) -> DataMode {
        system_mode(snap)
    }
    fn view(&self, snap: &Snapshot) -> Vec<Row> {
        let Some(text) = snap.get("/metrics").and_then(Value::as_str) else {
            return vec![Row {
                key: "off".into(),
                cells: vec![Cell::text("metrics off").toned(Tone::Muted)],
            }];
        };
        let total = |needle: &str| -> u64 {
            text.lines()
                .filter(|l| l.starts_with("quant_") && l.contains(needle))
                .filter_map(|l| l.rsplit_once(' ').and_then(|(_, v)| v.parse::<f64>().ok()))
                .map(|f| f as u64)
                .sum()
        };
        let rejected = total("rejected");
        vec![
            Row {
                key: "proposed".into(),
                cells: vec![
                    Cell::text("proposed"),
                    Cell::num(total("proposed").to_string()),
                ],
            },
            Row {
                key: "approved".into(),
                cells: vec![
                    Cell::text("approved"),
                    Cell::num(total("approved").to_string()),
                ],
            },
            Row {
                key: "fills".into(),
                cells: vec![Cell::text("fills"), Cell::num(total("fills").to_string())],
            },
            Row {
                key: "rejected".into(),
                cells: vec![
                    Cell::text("rejected"),
                    Cell::num(rejected.to_string()).toned(if rejected > 0 {
                        Tone::Danger
                    } else {
                        Tone::Ok
                    }),
                ],
            },
        ]
    }
}

/// The armed price alerts, on the shared Grid.
pub struct AlertsWidget {
    grid: Grid,
}

impl AlertsWidget {
    pub fn new(config: &BTreeMap<String, Value>) -> AlertsWidget {
        AlertsWidget {
            grid: Grid::from_config(config),
        }
    }
    fn data(&self, snap: &Snapshot) -> (Vec<Column>, Vec<GridRow>) {
        let columns = vec![
            gcol("symbol", "symbol", Align::Left),
            gcol("op", "op", Align::Left),
            gcol("price", "price", Align::Right),
        ];
        let rows = snap
            .get("/alerts")
            .and_then(|v| v.get("alerts"))
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .map(|a| GridRow {
                        key: sstr(a, "id"),
                        cells: vec![
                            GridCell::text(sstr(a, "symbol")),
                            GridCell::text(sstr(a, "op")),
                            GridCell::text(snum(a, "price")),
                        ],
                    })
                    .collect()
            })
            .unwrap_or_default();
        (columns, rows)
    }
}

impl Widget for AlertsWidget {
    fn meta(&self) -> WidgetMeta {
        WidgetMeta {
            min_w: 24,
            min_h: 2,
        }
    }
    fn data_needs(&self) -> Vec<DataKey> {
        one_route("/alerts")
    }
    fn view(&self, snap: &Snapshot) -> Vec<Row> {
        let (c, r) = self.data(snap);
        self.grid.render(&c, &r)
    }
    fn on_key(&mut self, key: Chord, snap: &Snapshot) -> KeyOutcome {
        let (c, r) = self.data(snap);
        grid_key(&mut self.grid, key, &c, &r, "alerts")
    }
    fn poll(&mut self, snap: &Snapshot) -> Vec<Request> {
        let (c, r) = self.data(snap);
        grid_poll(&mut self.grid, &c, &r, "alerts")
    }
    fn attach_scripts(&mut self, registry: &super::script::Registry) {
        attach_grid(&mut self.grid, registry);
    }
    fn on_area(&mut self, w: u16, h: u16) {
        self.grid.set_area(w, h);
    }
    fn mode(&self) -> Option<&str> {
        self.grid.mode_chrome()
    }
    fn wants_raw_keys(&self) -> bool {
        self.grid.is_capturing()
    }
    fn on_click(&mut self, _dx: u16, dy: u16, snap: &Snapshot) -> KeyOutcome {
        let (c, r) = self.data(snap);
        if self.grid.click_row(dy, &c, &r) {
            KeyOutcome::Consumed
        } else {
            KeyOutcome::Ignored
        }
    }
    fn on_scroll(&mut self, up: bool, snap: &Snapshot) -> KeyOutcome {
        let (c, r) = self.data(snap);
        if self.grid.scroll(up, &c, &r) {
            KeyOutcome::Consumed
        } else {
            KeyOutcome::Ignored
        }
    }
}

/// Map an alert severity (`low`/`mid`/`high`/`critical`) to a display tone.
pub(crate) fn severity_tone(sev: &str) -> Tone {
    match sev.to_ascii_lowercase().as_str() {
        "low" => Tone::Muted,
        "mid" => Tone::Warn,
        "high" | "critical" => Tone::Danger,
        _ => Tone::Text,
    }
}

/// Console-local notices — the alerts this console has fired from grid rules,
/// newest first. Reads the synthetic `/console/alerts` the app maintains (no
/// server route), on the shared Grid.
pub struct NoticesWidget {
    grid: Grid,
}

impl NoticesWidget {
    pub fn new(config: &BTreeMap<String, Value>) -> NoticesWidget {
        NoticesWidget {
            grid: Grid::from_config(config),
        }
    }
    fn data(&self, snap: &Snapshot) -> (Vec<Column>, Vec<GridRow>) {
        let columns = vec![
            gcol("severity", "severity", Align::Left),
            gcol("source", "source", Align::Left),
            gcol("message", "message", Align::Left),
        ];
        let rows = snap
            .get("/console/alerts")
            .and_then(|v| v.get("alerts"))
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .map(|a| {
                        let sev = sstr(a, "severity");
                        GridRow {
                            key: snum(a, "seq"),
                            cells: vec![
                                GridCell::text(sev.clone()).toned(severity_tone(&sev)),
                                GridCell::text(sstr(a, "source")),
                                GridCell::text(sstr(a, "message")),
                            ],
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        (columns, rows)
    }
}

impl Widget for NoticesWidget {
    fn meta(&self) -> WidgetMeta {
        WidgetMeta {
            min_w: 24,
            min_h: 2,
        }
    }
    fn data_needs(&self) -> Vec<DataKey> {
        // Local, app-maintained data — nothing to fetch from the server.
        Vec::new()
    }
    fn view(&self, snap: &Snapshot) -> Vec<Row> {
        let (c, r) = self.data(snap);
        self.grid.render(&c, &r)
    }
    fn on_key(&mut self, key: Chord, snap: &Snapshot) -> KeyOutcome {
        let (c, r) = self.data(snap);
        grid_key(&mut self.grid, key, &c, &r, "notices")
    }
    fn attach_scripts(&mut self, registry: &super::script::Registry) {
        attach_grid(&mut self.grid, registry);
    }
    fn on_area(&mut self, w: u16, h: u16) {
        self.grid.set_area(w, h);
    }
    fn mode(&self) -> Option<&str> {
        self.grid.mode_chrome()
    }
    fn wants_raw_keys(&self) -> bool {
        self.grid.is_capturing()
    }
    fn on_click(&mut self, _dx: u16, dy: u16, snap: &Snapshot) -> KeyOutcome {
        let (c, r) = self.data(snap);
        if self.grid.click_row(dy, &c, &r) {
            KeyOutcome::Consumed
        } else {
            KeyOutcome::Ignored
        }
    }
    fn on_scroll(&mut self, up: bool, snap: &Snapshot) -> KeyOutcome {
        let (c, r) = self.data(snap);
        if self.grid.scroll(up, &c, &r) {
            KeyOutcome::Consumed
        } else {
            KeyOutcome::Ignored
        }
    }
}

/// A read-only detail of the record selected in another widget of the same
/// console. Reads the app-maintained `/console/selection` (`{type, id, props}`)
/// and shows its properties as a key/value table — the master-detail pane.
pub struct DetailWidget;

impl Widget for DetailWidget {
    fn meta(&self) -> WidgetMeta {
        WidgetMeta {
            min_w: 16,
            min_h: 2,
        }
    }
    fn data_needs(&self) -> Vec<DataKey> {
        // Local, app-maintained selection — nothing to fetch.
        Vec::new()
    }
    fn view(&self, snap: &Snapshot) -> Vec<Row> {
        let Some(sel) = snap.get("/console/selection") else {
            return vec![Row {
                key: "empty".into(),
                cells: vec![Cell::text("no selection").toned(Tone::Muted)],
            }];
        };
        let type_name = sel.get("type").and_then(Value::as_str).unwrap_or("");
        let id = sel.get("id").and_then(Value::as_str).unwrap_or("");
        let mut rows = vec![Row {
            key: "__hdr__".into(),
            cells: vec![
                Cell::text(type_name).toned(Tone::Muted),
                Cell::text(id).toned(Tone::Muted),
            ],
        }];
        if let Some(props) = sel.get("props").and_then(Value::as_object) {
            for (k, v) in props {
                rows.push(Row {
                    key: k.clone(),
                    cells: vec![
                        Cell::text(k.clone()).toned(Tone::Muted),
                        Cell::text(prop_str(Some(v))),
                    ],
                });
            }
        }
        rows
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

/// Browse records of one entity type on the shared Grid (scroll/search for
/// free), with entity CRUD layered on top: `n` new, `e`/Enter edit, `r`
/// relations, `dd` delete — all acting on the grid's cursor row. The type comes
/// from `config["type"]`.
pub struct RecordsWidget {
    type_name: String,
    grid: Grid,
    /// First `d` of a `dd` delete (armed until the next key).
    delete_armed: bool,
}

impl RecordsWidget {
    fn new(config: &BTreeMap<String, Value>) -> RecordsWidget {
        RecordsWidget {
            type_name: config
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            grid: Grid::from_config(config),
            delete_armed: false,
        }
    }

    fn route(&self) -> String {
        format!("/entity/of/{}", self.type_name)
    }

    fn data(&self, snap: &Snapshot) -> (Vec<Column>, Vec<GridRow>) {
        let columns = vec![gcol("record", "record", Align::Left)];
        let rows = snap
            .get(&self.route())
            .and_then(|v| v.get("entities"))
            .and_then(Value::as_array)
            .map(|es| {
                es.iter()
                    .map(|e| GridRow {
                        key: e
                            .get("id")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        cells: vec![GridCell::text(entity_label(e))],
                    })
                    .collect()
            })
            .unwrap_or_default();
        (columns, rows)
    }
}

impl Widget for RecordsWidget {
    fn meta(&self) -> WidgetMeta {
        WidgetMeta {
            min_w: 16,
            min_h: 3,
        }
    }
    fn data_needs(&self) -> Vec<DataKey> {
        vec![DataKey::Route(self.route())]
    }
    fn view(&self, snap: &Snapshot) -> Vec<Row> {
        let (c, r) = self.data(snap);
        if r.is_empty() {
            return vec![Row {
                key: "empty".into(),
                cells: vec![Cell::text("no records — n to create").toned(Tone::Muted)],
            }];
        }
        self.grid.render(&c, &r)
    }
    fn on_key(&mut self, key: Chord, snap: &Snapshot) -> KeyOutcome {
        // 'n' (create) works even with no records.
        if key.code == KeyCode::Char('n') {
            self.delete_armed = false;
            return KeyOutcome::Effect(vec![Request::New {
                type_name: self.type_name.clone(),
            }]);
        }
        let (columns, rows) = self.data(snap);
        // While typing a search, every key belongs to the grid.
        if self.grid.mode_str() == "search" {
            self.delete_armed = false;
            return grid_key(&mut self.grid, key, &columns, &rows, &self.type_name);
        }
        let current = self.grid.selected_key(&columns, &rows);
        let armed = std::mem::take(&mut self.delete_armed);
        match key.code {
            KeyCode::Enter | KeyCode::Char('e') => match current {
                Some(id) => KeyOutcome::Effect(vec![Request::Edit {
                    type_name: self.type_name.clone(),
                    id,
                }]),
                None => KeyOutcome::Consumed,
            },
            KeyCode::Char('r') => match current {
                Some(id) => KeyOutcome::Effect(vec![Request::Relations {
                    type_name: self.type_name.clone(),
                    id,
                }]),
                None => KeyOutcome::Consumed,
            },
            KeyCode::Char('d') => match (armed, current) {
                (true, Some(id)) => KeyOutcome::Effect(vec![Request::Delete {
                    type_name: self.type_name.clone(),
                    id,
                }]),
                _ => {
                    self.delete_armed = true; // first d: arm
                    KeyOutcome::Consumed
                }
            },
            // Navigation + search fall through to the grid.
            _ => grid_key(&mut self.grid, key, &columns, &rows, &self.type_name),
        }
    }
    fn on_area(&mut self, w: u16, h: u16) {
        self.grid.set_area(w, h);
    }
    fn mode(&self) -> Option<&str> {
        self.grid.mode_chrome()
    }
    fn wants_raw_keys(&self) -> bool {
        self.grid.is_capturing()
    }
    fn on_click(&mut self, _dx: u16, dy: u16, snap: &Snapshot) -> KeyOutcome {
        let (c, r) = self.data(snap);
        if self.grid.click_row(dy, &c, &r) {
            KeyOutcome::Consumed
        } else {
            KeyOutcome::Ignored
        }
    }
    fn on_scroll(&mut self, up: bool, snap: &Snapshot) -> KeyOutcome {
        let (c, r) = self.data(snap);
        if self.grid.scroll(up, &c, &r) {
            KeyOutcome::Consumed
        } else {
            KeyOutcome::Ignored
        }
    }
    fn poll(&mut self, snap: &Snapshot) -> Vec<Request> {
        let (c, r) = self.data(snap);
        let source = self.type_name.clone();
        grid_poll(&mut self.grid, &c, &r, &source)
    }
    fn attach_scripts(&mut self, registry: &super::script::Registry) {
        attach_grid(&mut self.grid, registry);
    }
    fn selection(&self, snap: &Snapshot) -> Option<Value> {
        let (c, r) = self.data(snap);
        let key = self.grid.selected_key(&c, &r)?;
        entity_selection(snap, &self.route(), &self.type_name, &key)
    }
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

/// Browse the plugins with an identity cursor; Enter opens the config form.
pub struct PluginsWidget {
    sel: Option<String>,
}

impl PluginsWidget {
    pub(crate) fn new() -> PluginsWidget {
        PluginsWidget { sel: None }
    }
    fn names(&self, snap: &Snapshot) -> Vec<String> {
        snap.get("/plugins")
            .and_then(|v| v.get("plugins"))
            .and_then(Value::as_array)
            .map(|ps| {
                ps.iter()
                    .filter_map(|p| p.get("name").and_then(Value::as_str).map(String::from))
                    .collect()
            })
            .unwrap_or_default()
    }
}

impl Widget for PluginsWidget {
    fn meta(&self) -> WidgetMeta {
        WidgetMeta {
            min_w: 20,
            min_h: 3,
        }
    }
    fn data_needs(&self) -> Vec<DataKey> {
        one_route("/plugins")
    }
    fn view(&self, snap: &Snapshot) -> Vec<Row> {
        let Some(ps) = snap
            .get("/plugins")
            .and_then(|v| v.get("plugins"))
            .and_then(Value::as_array)
        else {
            return Vec::new();
        };
        ps.iter()
            .map(|p| {
                let name = sstr(p, "name");
                let enabled = p.get("enabled").and_then(Value::as_bool).unwrap_or(false);
                let selected = self.sel.as_deref() == Some(name.as_str());
                Row {
                    key: name.clone(),
                    cells: vec![
                        Cell::text(if selected {
                            format!("▸ {name}")
                        } else {
                            format!("  {name}")
                        })
                        .toned(if selected {
                            Tone::Ok
                        } else {
                            Tone::Text
                        }),
                        Cell::text(sstr(p, "kind")).toned(Tone::Muted),
                        Cell::text(if enabled { "on" } else { "off" }).toned(if enabled {
                            Tone::Ok
                        } else {
                            Tone::Muted
                        }),
                    ],
                }
            })
            .collect()
    }
    fn on_key(&mut self, key: Chord, snap: &Snapshot) -> KeyOutcome {
        let names = self.names(snap);
        if names.is_empty() {
            return KeyOutcome::Ignored;
        }
        let cur = self
            .sel
            .as_deref()
            .and_then(|s| names.iter().position(|n| n == s))
            .unwrap_or(0);
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => {
                self.sel = Some(names[(cur + 1).min(names.len() - 1)].clone());
                KeyOutcome::Consumed
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.sel = Some(names[cur.saturating_sub(1)].clone());
                KeyOutcome::Consumed
            }
            KeyCode::Enter | KeyCode::Char('e') => KeyOutcome::Effect(vec![Request::EditPlugin {
                name: names[cur].clone(),
            }]),
            _ => {
                if self.sel.is_none() {
                    self.sel = Some(names[cur].clone());
                }
                KeyOutcome::Ignored
            }
        }
    }
}

/// An empty placeholder — what a fresh split/add drops in until the picker
/// fills it (internal kind, not in the catalog).
pub struct EmptyWidget;

impl Widget for EmptyWidget {
    fn meta(&self) -> WidgetMeta {
        WidgetMeta { min_w: 8, min_h: 1 }
    }
    fn data_needs(&self) -> Vec<DataKey> {
        Vec::new()
    }
    fn view(&self, _snap: &Snapshot) -> Vec<Row> {
        vec![Row {
            key: "empty".into(),
            cells: vec![Cell::text("empty — Ctrl-w n to fill").toned(Tone::Muted)],
        }]
    }
}

/// A table over an entity type, built on the shared [`Grid`](super::grid::Grid)
/// substrate: modes, cursor, scroll, search, column control, and highlight
/// rules (widget-interaction.md). It queries `/entity/of/<type>` and shows one
/// row per record, columns from the records' props.
pub struct TableWidget {
    type_name: String,
    grid: super::grid::Grid,
}

impl TableWidget {
    pub fn new(config: &BTreeMap<String, Value>) -> TableWidget {
        let type_name = config
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        TableWidget {
            type_name,
            grid: super::grid::Grid::from_config(config),
        }
    }

    fn route(&self) -> String {
        format!("/entity/of/{}", self.type_name)
    }

    /// Build the grid's columns + rows from the snapshot (pure).
    fn data(&self, snap: &Snapshot) -> (Vec<super::grid::Column>, Vec<super::grid::GridRow>) {
        use super::grid::{Column, GridCell, GridRow};
        let entities: Vec<&Value> = snap
            .get(&self.route())
            .and_then(|v| v.get("entities"))
            .and_then(|v| v.as_array())
            .map(|a| a.iter().collect())
            .unwrap_or_default();
        // Columns: the sorted union of prop keys across records; if there are
        // none, a single label column so the table is never empty.
        let mut keys: Vec<String> = Vec::new();
        for e in &entities {
            if let Some(props) = e.get("props").and_then(|p| p.as_object()) {
                for k in props.keys() {
                    if !keys.iter().any(|x| x == k) {
                        keys.push(k.clone());
                    }
                }
            }
        }
        keys.sort();
        let use_label = keys.is_empty();
        if use_label {
            keys.push("entity".to_string());
        }
        let columns: Vec<Column> = keys
            .iter()
            .map(|k| Column {
                key: k.clone(),
                title: k.clone(),
                align: Align::Left,
            })
            .collect();
        let rows = entities
            .iter()
            .map(|e| {
                let key = e
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("?")
                    .to_string();
                let cells = if use_label {
                    vec![GridCell::text(entity_label(e))]
                } else {
                    let props = e.get("props");
                    keys.iter()
                        .map(|k| GridCell::text(prop_str(props.and_then(|p| p.get(k)))))
                        .collect()
                };
                GridRow { key, cells }
            })
            .collect();
        (columns, rows)
    }
}

impl Widget for TableWidget {
    fn meta(&self) -> WidgetMeta {
        WidgetMeta {
            min_w: 20,
            min_h: 3,
        }
    }
    fn data_needs(&self) -> Vec<DataKey> {
        vec![DataKey::Route(self.route())]
    }
    fn view(&self, snap: &Snapshot) -> Vec<Row> {
        let (columns, rows) = self.data(snap);
        self.grid.render(&columns, &rows)
    }
    fn on_key(&mut self, key: Chord, snap: &Snapshot) -> KeyOutcome {
        let (columns, rows) = self.data(snap);
        let source = self.type_name.clone();
        grid_key(&mut self.grid, key, &columns, &rows, &source)
    }
    fn poll(&mut self, snap: &Snapshot) -> Vec<Request> {
        let (c, r) = self.data(snap);
        let source = self.type_name.clone();
        grid_poll(&mut self.grid, &c, &r, &source)
    }
    fn attach_scripts(&mut self, registry: &super::script::Registry) {
        attach_grid(&mut self.grid, registry);
    }
    fn selection(&self, snap: &Snapshot) -> Option<Value> {
        let (c, r) = self.data(snap);
        let key = self.grid.selected_key(&c, &r)?;
        entity_selection(snap, &self.route(), &self.type_name, &key)
    }
    fn on_area(&mut self, w: u16, h: u16) {
        self.grid.set_area(w, h);
    }
    fn mode(&self) -> Option<&str> {
        self.grid.mode_chrome()
    }
    fn wants_raw_keys(&self) -> bool {
        self.grid.is_capturing()
    }
    fn on_click(&mut self, _dx: u16, dy: u16, snap: &Snapshot) -> KeyOutcome {
        let (c, r) = self.data(snap);
        if self.grid.click_row(dy, &c, &r) {
            KeyOutcome::Consumed
        } else {
            KeyOutcome::Ignored
        }
    }
    fn on_scroll(&mut self, up: bool, snap: &Snapshot) -> KeyOutcome {
        let (c, r) = self.data(snap);
        if self.grid.scroll(up, &c, &r) {
            KeyOutcome::Consumed
        } else {
            KeyOutcome::Ignored
        }
    }
}

/// Render a JSON prop value as a table cell string.
fn prop_str(v: Option<&Value>) -> String {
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
        "plugins" => Some(Box::new(PluginsWidget::new())),
        "empty" => Some(Box::new(EmptyWidget)),
        _ => None,
    }
}

/// The built-in widget kinds, for the `Ctrl-w n` picker.
pub fn catalog() -> &'static [&'static str] {
    &[
        "account", "bots", "brokers", "flow", "runs", "alerts", "notices", "detail", "plugins",
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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
        // every catalog kind builds; all but the local Notices widget declare a
        // server route.
        for kind in catalog() {
            let w = build(kind, &cfg).unwrap_or_else(|| panic!("catalog kind {kind} builds"));
            if matches!(*kind, "notices" | "detail") {
                assert!(w.data_needs().is_empty(), "{kind} is local, no route");
            } else {
                assert!(!w.data_needs().is_empty(), "{kind} declares data");
            }
        }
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
}
