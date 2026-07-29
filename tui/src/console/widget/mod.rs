//! The widget **core** (widget-contract.md §1) — the stable surface every
//! widget builds on, kept separate from the implementations so future features
//! sit on a fixed foundation:
//!
//! - the [`Widget`] trait (the extension point — TEA at the leaf: pure `view`
//!   over a [`Snapshot`], `on_key`/`on_click`/`on_scroll` returning effect
//!   [`Request`]s, no I/O, no drawing),
//! - the semantic render types ([`Cell`]/[`Row`]/[`Tone`]/[`DataMode`]),
//! - the grid-adapter helpers (`gcol`/`grid_key`/`grid_poll`/…) that turn the
//!   reusable [`Grid`] substrate into a widget,
//! - the [`build`]/[`catalog`] registry.
//!
//! The concrete built-in widgets live in `builtins`. To add a widget: implement
//! `Widget` in `builtins`, then register its kind in `build`/`catalog`.

use std::collections::{BTreeMap, HashMap};

use serde_json::Value;

use super::grid::{Column, Grid, GridRow};
use super::table::Table;

use super::trie::Chord;

mod builtins;
pub(crate) use builtins::*;

/// The mock widget's stream cadence, for tests that assert the app honours it.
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
    Focus,
    Selected,
}

/// The trading mode of the data a widget is showing. Drives the widget's border
/// tint — a `Live` widget is money-at-risk and reads red.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataMode {
    Live,
    Paper,
    Testing,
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
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WidgetMeta {
    pub min_w: u16,
    pub min_h: u16,
}

impl WidgetMeta {
    /// The floor every GRID-backed widget shares.
    ///
    /// New grid widgets take their `meta()` from here and nowhere else — the
    /// class test `every_grid_backed_widget_inherits_the_whole_grid_contract`
    /// fails the build for one that rolls its own, because the failure it
    /// causes is invisible: the pane just draws a placeholder, in the narrow
    /// layouts nobody tests in.
    ///
    /// ONE definition rather than a number per widget. Each grid widget used to
    /// declare its own (24, 28, 20, 16 …), which was a guess at how wide its
    /// columns happened to be — and a pane narrower than the guess drew a `▢`
    /// placeholder instead of the data, so four panes in an 80-column terminal
    /// showed four empty boxes.
    ///
    /// The guess was never needed: [`Grid`] windows its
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

/// How a component says it is doing.
///
/// Deliberately three states, not a boolean. "Working" and "broken" leaves
/// nowhere to put the case that matters most operationally — a component that
/// is still serving but has stopped being trustworthy (a feed that has gone
/// quiet, a source dropping batches, a connection on its fourth retry). That is
/// the state you want to see BEFORE it becomes an outage, and a boolean rounds
/// it to "fine".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Health {
    Ok,
    Degraded(String),
    Down(String),
}

impl Health {
    /// The one-word label, for a grid column and a status glyph.
    pub fn label(&self) -> &'static str {
        match self {
            Health::Ok => "ok",
            Health::Degraded(_) => "degraded",
            Health::Down(_) => "down",
        }
    }

    /// Why, when there is a why.
    pub fn why(&self) -> &str {
        match self {
            Health::Ok => "",
            Health::Degraded(w) | Health::Down(w) => w,
        }
    }

    /// How bad, for picking the worst of several. The ONE ordering, so
    /// "the worst component" means the same thing everywhere it is asked.
    pub fn rank(&self) -> u8 {
        match self {
            Health::Ok => 0,
            Health::Degraded(_) => 1,
            Health::Down(_) => 2,
        }
    }
}

/// An effect a widget's `on_key` asks the runtime to perform (the widget never
/// performs I/O itself).
#[derive(Debug, Clone, PartialEq)]
pub enum Request {
    New { type_name: String },
    Edit { type_name: String, id: String },
    Delete { type_name: String, id: String },
    Save {
        type_name: String,
        record_id: Option<String>,
        props: Value,
    },
    EditPlugin { name: String },
    SavePlugin {
        name: String,
        enabled: bool,
        config: Value,
    },
    Relations { type_name: String, id: String },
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
    Submit { source: String, keys: Vec<String> },
    SetConfig { config: Value },
    Health { who: String, health: Health },
    Progress {
        who: String,
        label: String,
        frac: Option<f64>,
        done: bool,
    },
    Drawer {
        title: String,
        lines: Vec<String>,
    },
    Alert {
        source: String,
        severity: String,
        message: String,
    },
    Act {
        source: String,
        actions: Vec<crate::console::action::Action>,
        keys: Vec<String>,
        column: Option<String>,
    },
}

/// The result of routing a key to the focused widget.
#[derive(Debug, Clone, PartialEq)]
pub enum KeyOutcome {
    Ignored,
    Consumed,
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
        let Some(t) = self.grid_table(snap) else {
            return KeyOutcome::Ignored;
        };
        let source = self.grid_source();
        match self.grid_mut() {
            Some(g) => grid_key(g, key, &t.columns, &t.rows, &source),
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
    /// Default: evaluate the grid's alert rules and drain its config notices.
    fn poll(&mut self, snap: &Snapshot) -> Vec<Request> {
        let Some(t) = self.grid_table(snap) else {
            return Vec::new();
        };
        let source = self.grid_source();
        match self.grid_mut() {
            Some(g) => grid_poll(g, &t.columns, &t.rows, &source),
            None => Vec::new(),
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
    /// the config and raw-key capture. Every one of those
    /// used to be copied into each widget, and a widget that forgot one lost
    /// that feature SILENTLY — the mouse dead over three panes, a search buffer
    /// eaten by the app's key leaders, a config editor that never drew.
    fn grid_data(&self, _snap: &Snapshot) -> Option<(Vec<Column>, Vec<GridRow>)> {
        None
    }
    /// This widget's rows as a [`super::table::Table`] — what every
    /// consumer of `grid_data` should use.
    ///
    /// `Table` exists to hold two invariants its own doc says "the constructors
    /// enforce": every row has one cell per column, and every row key is unique.
    /// `grid_data` returns the raw pair those constructors were built to
    /// abolish, and fifteen widgets build it by hand — so the cursor, the alert
    /// dedup, clicks and `Request::Delete` were all reading rows that had never
    /// been through `normalize`/`dedupe_keys`. A record with no `id` keyed every
    /// such row the same, and two of them were one row as far as the grid could
    /// tell.
    ///
    /// Defaulted here rather than pushed onto each widget, so no implementor has
    /// to remember: a kind that keeps returning the raw pair still gets the
    /// invariants, because they are applied on the way OUT. New consumers use
    /// this and not `grid_data`.
    fn grid_table(&self, snap: &Snapshot) -> Option<super::table::Table> {
        self.grid_data(snap).map(super::table::Table::from)
    }
    /// The same rows as [`grid_table`](Self::grid_table), as the pair `Grid`
    /// wants — for an override that has to call the grid itself.
    ///
    /// This exists because "new consumers use `grid_table`" was not enough.
    /// `RecordsWidget` and `TableWidget` override `view`, `on_key` and
    /// `selection`, and all three reached for their own `data()` — the raw pair
    /// these constructors were built to abolish. So the default `on_click`,
    /// `on_scroll` and `poll` saw deduplicated rows while the keyboard saw the
    /// raw ones, and mouse and keyboard were handed different row identities for
    /// the same frame.
    ///
    /// Empty rather than `Option`: a caller that is about to hand rows to a grid
    /// has nothing useful to do with `None`, and making it unwrap was the
    /// friction that sent both widgets back to `data()`.
    fn grid_rows(&self, snap: &Snapshot) -> (Vec<Column>, Vec<GridRow>) {
        match self.grid_table(snap) {
            Some(t) => (t.columns, t.rows),
            None => (Vec::new(), Vec::new()),
        }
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
    /// How this widget is doing, asked on the console's heartbeat.
    ///
    /// DEFAULTED, so every plugin reports without writing a line — a health
    /// check each widget had to remember to send is one that the widgets which
    /// most need it forget. A widget with something to say overrides; the
    /// default answers for the common case, which is a widget that is simply
    /// drawing what it was given.
    ///
    /// A widget reading a SOURCE inherits that source's answer, so one whose
    /// driver has died shows as a failed widget rather than as a grid the
    /// operator has to interpret. That sentence was in this doc while the body
    /// returned `Health::Ok` unconditionally and no widget overrode it, so the
    /// board could read `widget:source → ok` beside `source:prices → down` and
    /// contradict itself.
    ///
    /// Derived from `data_needs`, which a widget must already declare
    /// correctly for its data to arrive at all — so there is no second thing to
    /// remember, and a widget added later inherits it.
    fn health(&self, snap: &Snapshot) -> Health {
        for key in self.data_needs() {
            let DataKey::Source(name) = key else { continue };
            let Some(view) = snap.source(&name) else {
                continue; // not running yet is not the same as broken
            };
            let why = view
                .error
                .clone()
                .unwrap_or_else(|| format!("source `{name}` is {}", view.state));
            match view.state.as_str() {
                "failed" | "stopped" => return Health::Down(why),
                "retrying" | "lagging" => return Health::Degraded(why),
                _ => {}
            }
        }
        Health::Ok
    }

    /// The trading mode of the data this widget shows — drives its border tint.
    /// Default: `Other` (not money-path). Money-path monitors override this.
    fn data_mode(&self, _snap: &Snapshot) -> DataMode {
        DataMode::Other
    }
    /// A left-click inside the widget's content, at content-relative `(dx, dy)`.
    /// Default: a grid moves its cursor to the clicked row.
    fn on_click(&mut self, _dx: u16, dy: u16, snap: &Snapshot) -> KeyOutcome {
        let Some(t) = self.grid_table(snap) else {
            return KeyOutcome::Ignored;
        };
        match self.grid_mut() {
            Some(g) => {
                if g.click_row(dy, &t.columns, &t.rows) {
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
        let Some(t) = self.grid_table(snap) else {
            return KeyOutcome::Ignored;
        };
        match self.grid_mut() {
            Some(g) => {
                if g.scroll(up, &t.columns, &t.rows) {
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

/// Per-leaf widget instances, so cursor/scroll state survives refresh
/// (widget-contract.md §1). Keyed by the leaf's runtime id.
pub type Store = HashMap<u64, Box<dyn Widget>>;

// --- built-in widgets --------------------------------------------------------

pub(crate) fn gcol(key: &str, title: &str, align: Align) -> Column {
    Column {
        key: key.into(),
        title: title.into(),
        align,
    }
}

pub(crate) fn grid_key(
    grid: &mut Grid,
    key: Chord,
    columns: &[Column],
    rows: &[GridRow],
    source: &str,
) -> KeyOutcome {
    use super::grid::GridEvent;
    match grid.handle_key(key, columns, rows) {
        GridEvent::Consumed => KeyOutcome::Consumed,
        GridEvent::Ignored => KeyOutcome::Ignored,
        GridEvent::Submit(keys) => KeyOutcome::Effect(vec![Request::Submit {
            source: source.to_string(),
            keys,
        }]),
        GridEvent::Act { keys, column } => KeyOutcome::Effect(vec![Request::Act {
            source: source.to_string(),
            actions: grid.menu_actions(),
            keys,
            column,
        }]),
        GridEvent::ConfigChanged(config) => {
            KeyOutcome::Effect(vec![Request::SetConfig { config }])
        }
    }
}

pub(crate) fn grid_poll(
    grid: &mut Grid,
    columns: &[Column],
    rows: &[GridRow],
    source: &str,
) -> Vec<Request> {
    let mut reqs: Vec<Request> = drain_notices(grid, source);
    reqs.extend(
        grid.poll_alerts(columns, rows)
            .into_iter()
            .map(|fa| alert_request(source, fa)),
    );
    reqs
}

pub(crate) fn drain_notices(grid: &mut Grid, source: &str) -> Vec<Request> {
    grid.take_notices()
        .into_iter()
        .map(|fa| alert_request(source, fa))
        .collect()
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
/// kind (the caller renders a "unknown widget" cell).
pub fn build(kind: &str, config: &BTreeMap<String, Value>) -> Option<Box<dyn Widget>> {
    match kind {
        "table" => Some(Box::new(TableWidget::new(config))),
        // Every component's last word — see `:events`.
        "health" => Some(Box::new(HealthWidget::new(config))),
        // The console's own frame timings — see `:perf`.
        "perf" => Some(Box::new(PerfWidget::new(config))),
        // A self-streaming demo table — needs no server, so the console can be
        // driven and designed with nothing running.
        // A crypto movers bar graph, on the same generated prices.
        // A generated news wire: headline, sentiment, asset, source.
        // A grid fed by a data source rather than a server route.
        //
        // `source` is the name this shipped under and is still accepted, so a
        // layout file written before the rename still loads. It was one letter
        // from `sources` — the supervisor's status board — and shared its word
        // with the config editor's SOURCE tab, which is where you pick the
        // source this reads. Three things one letter apart is three things an
        // operator has to keep straight; `data` is what the pane actually
        // shows.
        // The supervisor's own status board.
        "empty" => Some(Box::new(EmptyWidget)),
        _ => None,
    }
}

/// The built-in widget kinds, for the `Ctrl-w n` picker.
pub fn catalog() -> &'static [&'static str] {
    &[
        "table", "health", "perf",
    ]
}

pub(crate) fn sstr(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or("—").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A widget reading a source that has DIED says so — on the pane and on the
    /// health board.
    ///
    /// Regression: `DataWidget::data` returned only `view.table`, dropping
    /// `state` and `error`, and the trait's `health` returned `Ok`
    /// unconditionally despite a doc three lines above saying it derives from
    /// the data source. The supervisor keeps the last table when a driver dies,
    /// so the pane kept drawing the same rows forever with nothing on it —
    /// title, progress or board — saying otherwise.
 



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
    fn forgetting_a_source_clears_what_it_left_behind() {
        let mut snap = Snapshot::default();
        snap.set_source("gone", SourceView::default());
        snap.set_source("kept", SourceView::default());
        snap.retain_sources(&["kept".to_string()]);
        assert!(snap.source("gone").is_none());
        assert!(snap.source("kept").is_some());
        assert_eq!(snap.source_names(), vec!["kept".to_string()]);
    }


}
