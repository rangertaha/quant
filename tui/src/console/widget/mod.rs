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

mod bars;
mod builtins;
mod mock;
mod news;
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
    /// Doing its job.
    Ok,
    /// Still serving, but not to be trusted — say why.
    Degraded(String),
    /// Not serving — say why.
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
    /// Say how this component is doing.
    ///
    /// Sent PERIODICALLY, which is the whole point: a component that stops
    /// reporting goes STALE and says so, where a one-shot "I am fine" is
    /// indistinguishable from a component that died immediately after sending
    /// it. Silence is the failure mode health checks exist to catch, so silence
    /// has to be visible.
    ///
    /// Every widget reports automatically — see [`Widget::health`], which has a
    /// default — so a plugin gets a heartbeat without writing any code and one
    /// with something to say overrides. System components (the server
    /// connection, each data source) are harvested from state the console
    /// already holds. This request is the door for anything that is neither.
    Health { who: String, health: Health },
    /// Report progress on something long-running.
    ///
    /// The status bar is the console's ONE progress surface — see
    /// [`Progress`](crate::console::chrome::Progress). Any plugin or subsystem
    /// sends this and appears there; there is nothing to register, and the
    /// console owns how it looks so one reporter's bar cannot drift from
    /// another's.
    ///
    /// `who` identifies the reporter, so two subsystems working at once do not
    /// overwrite each other — the bar shows the most recent and says how many
    /// others are live rather than pretending it is alone.
    ///
    /// `frac` is `None` for work whose total is not knowable; that is a real
    /// answer, not a failure to measure, and it draws a spinner rather than a
    /// bar stuck at 0% that reads as hung.
    ///
    /// **`done: true` clears it.** A reporter that finishes must say so —
    /// progress that never retires is worse than none, because the operator
    /// learns to ignore the row it sits in.
    Progress {
        who: String,
        label: String,
        frac: Option<f64>,
        done: bool,
    },
    /// Put this widget's own content in the console's bottom drawer.
    ///
    /// The drawer is a shared SURFACE, not one feature's overlay — see
    /// [`Panel`](crate::console::chrome::Panel). A widget is what a plugin is
    /// in this console (a Rust type implementing [`Widget`]), so this is how a
    /// plugin gets a panel of its own with the console's geometry: the same
    /// cap, the same anchoring above the status bar, the same theme. It says
    /// what to show; the console says how it looks.
    ///
    /// Empty `lines` closes it, so a widget that has nothing to say need not
    /// know a second request to take it back down.
    Drawer {
        title: String,
        lines: Vec<String>,
    },
    /// An alert rule matched a row — the app logs it locally (the Notices
    /// widget) and forwards it to the server notifier.
    Alert {
        source: String,
        severity: String,
        message: String,
    },
    /// `Enter` on a grid selection: offer these ACTIONS over these rows (or
    /// this column) and emit the chosen one's event.
    ///
    /// The actions ride with the request rather than being looked up by the
    /// host, because the merge of this pane's own with the file's defaults is
    /// the grid's answer and re-deriving it in the app would be a second one.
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
/// A tiny deterministic PRNG (LCG), vendored rather than depended on: a fixed,
/// documented recurrence replays the same series forever, where a crate's
/// stream can change between versions and take a test's expected numbers with
/// it.
///
/// ONE copy, shared by every widget that generates its own data. The second
/// generated-data widget is where a second copy would have appeared, and two
/// LCGs seeded alike would drift apart the moment either was tuned.
pub(crate) struct Lcg(u64);

impl Lcg {
    pub(crate) fn new(seed: u64) -> Lcg {
        Lcg(seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1))
    }
    pub(crate) fn next_u64(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0
    }
    /// A fraction in `[0, 1)` — taken from the HIGH bits, since an LCG's low
    /// bits have short periods.
    pub(crate) fn next_unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }

    /// A number in `0..n` — the way to pick out of a list.
    ///
    /// `next_u64() % n` is the obvious spelling and it is WRONG here: bit `k`
    /// of a power-of-two-modulus LCG has period `2^(k+1)`, so the low bits are
    /// barely random at all. `% 8` reads bits 0-2 and cycles with period 8 —
    /// measured on this exact recurrence, `[0, 7, 2, 1, 4, 3, 6, 5]` repeating
    /// forever. A generated news feed picking its asset that way round-robins
    /// its eight instruments in lockstep, which is not what a wire looks like
    /// and not what a filter written against one would meet.
    ///
    /// This is the multiply-shift reduction, which reads the HIGH bits and is
    /// what the range-reduction fast path in every modern generator does.
    pub(crate) fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            return 0;
        }
        ((self.next_u64() as u128 * n as u128) >> 64) as usize
    }
}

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

/// Evaluate a grid's alert rules (and drain its config notices) as `Alert`
/// requests (shared by every grid-backed widget's `poll`).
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

/// Drain a grid's config notices as `Alert` requests — for a widget that raises
/// them without running alert rules.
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
///
/// A JSON **string** counts as a number. The server sends money and decimals as
/// strings (`"equity": "10412.50"`, `"price": "70000.00"`) to avoid float
/// rounding on the wire, and `as_f64` is `None` for every one of them — so the
/// cell carried no value and `Op::Eq`/`Ne`, which consult only the value, could
/// not match it. `price eq 70000` matched NOTHING while the operator read
/// `70000.00` on screen, and `price ne 70000` fired on that same row. That is
/// the failure the whole typed-value axis exists to prevent, reappearing because
/// the wire format is a string.
pub(crate) fn gnum(v: &Value, k: &str) -> super::grid::GridCell {
    super::table::figure(snum(v, k), v.get(k))
}


pub(crate) fn one_route(route: &'static str) -> Vec<DataKey> {
    vec![DataKey::Route(route.to_string())]
}

/// Map an alert severity (`low`/`mid`/`high`/`critical`) to a display tone.
///
/// Normalised through [`valid_severity`](super::grid::valid_severity) rather
/// than matching the words again. The two lists had drifted: the parser accepts
/// `medium` and `crit`, this did not — and severities reaching here come from
/// the SERVER, which never passes through the parser.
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
/// kind (the caller renders a "unknown widget" cell).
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
        // Every component's last word — see `:events`.
        "health" => Some(Box::new(HealthWidget::new(config))),
        // The console's own frame timings — see `:perf`.
        "perf" => Some(Box::new(PerfWidget::new(config))),
        "detail" => Some(Box::new(DetailWidget)),
        // A self-streaming demo table — needs no server, so the console can be
        // driven and designed with nothing running.
        "mock" => Some(Box::new(MockWidget::new(config))),
        // A crypto movers bar graph, on the same generated prices.
        "bars" => Some(Box::new(bars::BarsWidget::new(config))),
        // A generated news wire: headline, sentiment, asset, source.
        "news" => Some(Box::new(news::NewsWidget::new(config))),
        // A grid fed by a data source rather than a server route.
        //
        // `source` is the name this shipped under and is still accepted, so a
        // layout file written before the rename still loads. It was one letter
        // from `sources` — the supervisor's status board — and shared its word
        // with the config editor's SOURCE tab, which is where you pick the
        // source this reads. Three things one letter apart is three things an
        // operator has to keep straight; `data` is what the pane actually
        // shows.
        "data" | "source" => Some(Box::new(DataWidget::new(config))),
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
        "data", "sources", "mock", "bars", "news", "health", "perf",
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A figure the server sent as a STRING still carries its quantity, so an
    /// `eq` rule can match it.
    ///
    /// Regression class: the server encodes money and decimals as JSON strings
    /// to avoid float rounding on the wire, `as_f64` is `None` for all of them,
    /// and `Op::Eq`/`Ne` consult only the value. So `price eq 70000` matched
    /// nothing while the operator read `70000.00`, and `price ne 70000` fired on
    /// that row — the exact failure the typed-value axis exists to prevent.
    #[test]
    fn a_string_encoded_figure_still_carries_its_number() {
        let payload = json!({
            "price": "70000.00",
            "plain": 70000.0,
            "signed": "+2.10",
            "spaced": "  -0.0250 ",
            "words": "n/a",
            "nothing": null,
        });
        for k in ["price", "plain"] {
            assert_eq!(
                gnum(&payload, k).num,
                Some(70000.0),
                "{k}: a figure must carry its quantity"
            );
        }
        assert_eq!(gnum(&payload, "signed").num, Some(2.10), "a leading + is a sign");
        assert_eq!(gnum(&payload, "spaced").num, Some(-0.0250), "trimmed");
        // Not everything in a string is a number, and inventing one would be
        // worse than carrying none.
        assert_eq!(gnum(&payload, "words").num, None);
        assert_eq!(gnum(&payload, "nothing").num, None);
        assert_eq!(gnum(&payload, "absent").num, None);

        // And the rule that could not match now does — asserted through a real
        // FILTER, which is the path an operator's rule actually takes. `0.0000`
        // is what a flat bot's position renders as.
        let flat = json!({"position": "0.0000"});
        let cell = gnum(&flat, "position");
        assert_eq!(cell.text, "0.0000", "the rendering is unchanged");

        let cols = vec![crate::console::table::column("position", Align::Right)];
        let rows = vec![crate::console::grid::GridRow {
            key: "b1".into(),
            cells: vec![cell],
        }];
        let matching = crate::console::grid::Grid::from_config(&BTreeMap::from([(
            "filters".to_string(),
            json!([{"col": "position", "op": "eq", "value": "0"}]),
        )]));
        assert_eq!(
            matching.render(&cols, &rows).len(),
            2,
            "`position eq 0` keeps the row the operator can see (header + row)"
        );
        let excluding = crate::console::grid::Grid::from_config(&BTreeMap::from([(
            "filters".to_string(),
            json!([{"col": "position", "op": "ne", "value": "0"}]),
        )]));
        assert_eq!(
            excluding.render(&cols, &rows).len(),
            1,
            "and `ne 0` filters it out (header only)"
        );
    }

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
    /// The notices pane FOLLOWS its stream: a cursor on the newest notice stays
    /// on the newest notice as more arrive.
    ///
    /// `/console/alerts` prepends — the app pushes each notice to the front — so
    /// the top of the list is the live edge. Without `follow_stream` the cursor
    /// is pushed down one place per alert and drifts into history with the
    /// operator touching nothing. The other two prepending grids opt in; this one
    /// did not.
    #[test]
    fn the_notices_pane_holds_the_live_edge_as_alerts_arrive() {
        let notices = |seqs: &[u64]| {
            let alerts: Vec<Value> = seqs
                .iter()
                .map(|n| json!({"seq": n, "severity": "mid", "source": "s", "message": "m"}))
                .collect();
            let mut snap = Snapshot::default();
            snap.insert("/console/alerts", json!({"alerts": alerts}));
            snap
        };
        let mut w = build("notices", &BTreeMap::new()).expect("notices builds");
        w.on_area(60, 10);

        // Newest first, as the app publishes them. TOUCH the cursor — down and
        // back up — which is what used to latch it to a position.
        let before = notices(&[2, 1]);
        let down = crate::console::trie::Chord {
            code: crossterm::event::KeyCode::Char('j'),
            ctrl: false,
            alt: false,
        };
        let up = crate::console::trie::Chord {
            code: crossterm::event::KeyCode::Char('k'),
            ctrl: false,
            alt: false,
        };
        w.on_key(down, &before);
        w.on_key(up, &before);
        let key_now = |w: &dyn Widget, snap: &Snapshot| -> Option<String> {
            let t = w.grid_table(snap)?;
            w.grid()?.selected_key(&t.columns, &t.rows)
        };
        assert_eq!(key_now(&*w, &before).as_deref(), Some("2"), "on the newest");

        // Two more fire. The cursor must still be on the newest, not pushed down
        // into history.
        let after = notices(&[4, 3, 2, 1]);
        assert_eq!(
            key_now(&*w, &after).as_deref(),
            Some("4"),
            "the top of the list IS the live edge — it must not drift to 2"
        );
    }

    /// A pane reading a MONEY route reports the system's data mode.
    ///
    /// The class test. `data_mode` defaults to `DataMode::Other`, which
    /// `render::danger()` ranks BELOW `Testing` — so a widget that forgets to
    /// override it draws with the calmest border and no LIVE tag, quieter than
    /// the generated demo panes beside it. `RunsWidget` forgot, and `/runs`
    /// carries live runs and their realised return.
    ///
    /// The rule is DERIVED from what the widget asks for, not from a list of
    /// widget names: a kind that declares a money route must follow
    /// `system_mode`. A new one lands in the check by construction.
    #[test]
    fn every_money_pane_reports_the_system_data_mode() {
        // The routes that carry real positions, balances or realised P&L.
        const MONEY: [&str; 5] = ["/account", "/bots", "/brokers", "/runs", "/flow"];

        // A snapshot with a CONNECTED, non-paper broker: `system_mode` answers
        // `Live`, and the default `Other` cannot be mistaken for it.
        let mut live = Snapshot::default();
        live.insert(
            "/brokers",
            json!({"brokers": [{"name": "x", "connected": true, "paper": false}]}),
        );
        assert_eq!(system_mode(&live), DataMode::Live, "the fixture is live");

        let cfg: BTreeMap<String, Value> = BTreeMap::new();
        let mut checked = 0;
        for kind in catalog() {
            let w = build(kind, &cfg).unwrap_or_else(|| panic!("{kind} builds"));
            let money = w.data_needs().iter().any(|d| match d {
                DataKey::Route(r) => MONEY.contains(&r.as_str()),
                DataKey::Source(_) => false,
            });
            if !money {
                continue;
            }
            checked += 1;
            assert_eq!(
                w.data_mode(&live),
                DataMode::Live,
                "{kind} reads a money route and must report the system mode — \
                 the default `Other` draws calmer than a demo pane"
            );
        }
        assert!(checked >= 4, "the money panes were actually exercised");
    }

    /// A snapshot built to break row identity on every route a widget reads:
    /// records and rows with the id/name field ABSENT, and a repeated one.
    ///
    /// This is what a real server sends when a field is missing, and it is the
    /// shape that produced duplicate keys — `unwrap_or("")` / `unwrap_or("?")`
    /// collapses every such row onto one key.
    fn hostile_snapshot() -> Snapshot {
        let dup = |k: &str| {
            json!([
                { k: "same" },
                { k: "same" },
                {},
                {},
            ])
        };
        let mut snap = Snapshot::default();
        for (route, key) in [
            ("/bots", "name"),
            ("/brokers", "name"),
            ("/runs", "id"),
            ("/alerts", "id"),
            ("/entity/of/trader", "id"),
            ("/plugins", "name"),
        ] {
            // Both the bare-array and the wrapped shapes, since widgets differ.
            snap.insert(route, dup(key));
        }
        snap.insert("/bots", json!({"bots": dup("name")}));
        snap.insert("/brokers", json!({"brokers": dup("name")}));
        snap.insert("/runs", json!({"runs": dup("id")}));
        snap.insert("/alerts", json!({"alerts": dup("id")}));
        snap.insert("/entity/of/trader", json!({"entities": dup("id")}));
        snap.insert("/plugins", json!({"plugins": dup("name")}));
        snap.insert("/console/health", json!({"health": dup("component")}));
        snap.insert("/console/alerts", json!({"alerts": dup("id")}));
        snap
    }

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
    fn a_widget_whose_source_died_says_so_rather_than_drawing_stale_rows() {
        use super::super::table::Table;
        let cfg: BTreeMap<String, Value> = [("source".to_string(), json!("prices"))]
            .into_iter()
            .collect();
        let live = SourceView {
            table: Table::from_json(&json!([{"symbol": "BTC-USD", "px": 1}])),
            state: "running".into(),
            error: None,
            received: 40,
            quiet_for: None,
            dropped: 0,
        };

        // Running: the rows, and nothing else.
        let mut snap = Snapshot::default();
        snap.set_source("prices", live.clone());
        let mut w = build("source", &cfg).expect("builds");
        w.on_area(80, 24);
        assert_eq!(w.health(&snap), Health::Ok);
        let before = w.view(&snap).len();

        // Dead: the SAME table, because the supervisor keeps it.
        let dead = SourceView {
            state: "failed".into(),
            error: Some("connection refused".into()),
            ..live.clone()
        };
        let mut snap = Snapshot::default();
        snap.set_source("prices", dead);
        assert_eq!(
            w.health(&snap),
            Health::Down("connection refused".into()),
            "the widget is as down as its source"
        );
        let drawn = w.view(&snap);
        assert_eq!(drawn.len(), before + 1, "one more row than when it was live");
        let said: String = drawn
            .iter()
            .flat_map(|r| r.cells.iter().map(|c| c.text.clone()))
            .collect::<Vec<_>>()
            .join(" ");
        assert!(said.contains("failed"), "the pane names the state: {said}");
        assert!(
            said.contains("connection refused"),
            "and the reason: {said}"
        );

        // Retrying is DEGRADED, not down — it is still serving the last rows.
        let retrying = SourceView {
            state: "retrying".into(),
            error: Some("timed out".into()),
            ..live
        };
        let mut snap = Snapshot::default();
        snap.set_source("prices", retrying);
        assert!(matches!(w.health(&snap), Health::Degraded(_)));
    }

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
            // And its rows hold `Table`'s invariants — one cell per column, and
            // KEYS THAT ARE UNIQUE. Fed a payload built to break both: records
            // with no `id` and a repeated name, which is what a real server
            // sends when a field is absent.
            //
            // The invariants are applied on the way out by `grid_table`, so a
            // widget that keeps building the raw pair by hand still passes —
            // which is the point. What this catches is a future consumer reading
            // `grid_data` directly, or a `Table` constructor that stops
            // enforcing.
            let hostile = hostile_snapshot();
            // Through the CALL SITES, not only through `grid_table`. The
            // constructor was already asserted here and the invariant already
            // held — while `RecordsWidget` and `TableWidget` overrode `view`,
            // `on_key` and `selection` to read their own raw pair, so the thing
            // the operator's cursor actually moves over had never been checked.
            // A shared constructor that call sites can go around is not a
            // retired class; this is what makes it one.
            w.on_area(80, 24);
            let drawn = w.view(&hostile);
            let mut seen = std::collections::BTreeSet::new();
            let dupes: Vec<&str> = drawn
                .iter()
                .map(|r| r.key.as_str())
                // Chrome rows — the header, the search line, a placeholder —
                // all share one reserved identity because none of them is data.
                .filter(|k| *k != crate::console::grid::CHROME_KEY)
                .filter(|k| !seen.insert(*k))
                .collect();
            assert!(
                dupes.is_empty(),
                "{kind}: `view` drew rows sharing a key ({dupes:?}) — the cursor, \
                 the visual anchor and a delete cannot tell them apart, whatever \
                 `grid_table` says"
            );
            if let Some(t) = w.grid_table(&hostile) {
                assert!(
                    !t.has_duplicate_keys(),
                    "{kind}: two rows share a key, so the cursor, the alert dedup \
                     and a delete cannot tell them apart"
                );
                for (i, r) in t.rows.iter().enumerate() {
                    assert_eq!(
                        r.cells.len(),
                        t.columns.len(),
                        "{kind}: row {i} has {} cells for {} columns — a short row \
                         silently never matches a rule on a later column",
                        r.cells.len(),
                        t.columns.len()
                    );
                }
            }
            // And the SIZE the pane must reach before it draws at all. A grid
            // windows its own columns to whatever width it is given, so the
            // only honest minimum is the shared one — a widget that guessed at
            // how wide its columns happened to be drew a `▢` placeholder
            // instead of the data it could have shown.
            assert_eq!(
                w.meta(),
                WidgetMeta::grid(),
                "{kind}: a grid widget takes its minimum size from                  `WidgetMeta::grid()`, not a guess of its own"
            );
        }
        assert!(checked >= 9, "the grid widgets were actually exercised");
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

    /// `d` while the grid is capturing text NEVER reaches the record delete.
    ///
    /// This is the unconfirmed-server-delete path: the widget used to test its
    /// CRUD keys before asking whether the grid owned the key, so `d d` typed
    /// into a filter prompt deleted an entity from the server with no confirm
    /// and no way to take it back. A data-loss path deserves a test that names
    /// it, not a comment saying it was thought about.
    #[test]
    fn a_crud_key_typed_into_a_prompt_never_deletes() {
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

        // Open the live search and type a word with every CRUD letter in it.
        assert_eq!(w.on_key(ch('/'), &snap), KeyOutcome::Consumed);
        assert!(
            w.grid().is_some_and(|g| g.owns_keys()),
            "the grid is capturing"
        );
        for c in "dined".chars() {
            let out = w.on_key(ch(c), &snap);
            assert!(
                !matches!(&out, KeyOutcome::Effect(reqs)
                    if reqs.iter().any(|r| matches!(r, Request::Delete { .. } | Request::New { .. } | Request::Edit { .. }))),
                "{c:?} reached a CRUD action from inside a prompt: {out:?}"
            );
        }

        // And the arming did not survive the prompt either: leaving it and
        // pressing `d` once must still only ARM, never delete.
        assert_eq!(
            w.on_key(
                Chord {
                    code: KeyCode::Esc,
                    ctrl: false,
                    alt: false
                },
                &snap
            ),
            KeyOutcome::Consumed
        );
        assert_eq!(w.on_key(ch('d'), &snap), KeyOutcome::Consumed, "arms only");
    }

    /// A refresh between the two `d` presses must not delete a DIFFERENT
    /// record than the one the operator saw armed.
    ///
    /// The cursor resolves by key but falls back to a CLAMPED INDEX when the
    /// key is gone, so a row vanishing slides another one under the cursor.
    /// Arming on the record's id rather than on a bare flag is what makes the
    /// second `d` able to notice.
    #[test]
    fn a_refresh_between_the_two_d_presses_cannot_delete_the_wrong_record() {
        use crate::console::trie::Chord;
        use crossterm::event::KeyCode;
        let mut cfg = BTreeMap::new();
        cfg.insert("type".into(), json!("trader"));
        let mut w = RecordsWidget::new(&cfg);
        w.on_area(40, 10);
        let ch = |c: char| Chord {
            code: KeyCode::Char(c),
            ctrl: false,
            alt: false,
        };

        let mut snap = Snapshot::default();
        snap.insert(
            "/entity/of/trader",
            json!({"entities":[
                {"id":"entity:a1","props":{"name":"Ada"}},
                {"id":"entity:g1","props":{"name":"Grace"}}
            ]}),
        );
        // Arm on Grace.
        assert_eq!(w.on_key(ch('j'), &snap), KeyOutcome::Consumed);
        assert_eq!(w.on_key(ch('d'), &snap), KeyOutcome::Consumed);

        // Grace is gone and Hopper has taken her place under the cursor.
        let mut moved = Snapshot::default();
        moved.insert(
            "/entity/of/trader",
            json!({"entities":[
                {"id":"entity:a1","props":{"name":"Ada"}},
                {"id":"entity:h1","props":{"name":"Hopper"}}
            ]}),
        );
        let out = w.on_key(ch('d'), &moved);
        assert_eq!(
            out,
            KeyOutcome::Consumed,
            "the second d re-arms rather than deleting: {out:?}"
        );

        // And it re-armed on what is NOW selected, so a third press deletes the
        // record the operator can actually see.
        assert_eq!(
            w.on_key(ch('d'), &moved),
            KeyOutcome::Effect(vec![Request::Delete {
                type_name: "trader".into(),
                id: "entity:h1".into()
            }]),
            "the visible record, not the vanished one"
        );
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
                // LOCAL: notices/detail read console state, `mock` and `bars`
                // generate their own data, and `sources` reports on services
                // already running — asking for a source there would start one
                // just by looking at the list.
                "notices" | "detail" | "mock" | "bars" | "news" | "health" | "sources"
                | "perf" => {
                    assert!(w.data_needs().is_empty(), "{kind} is local, no route");
                }
                // CONFIGURED: a source-backed grid needs nothing until the
                // operator names a source. Declaring one while unconfigured
                // would start a service with an empty name.
                "data" => {
                    assert!(w.data_needs().is_empty(), "unconfigured, so nothing to run");
                    // Under BOTH names: `source` is what this shipped as, and a
                    // layout file written before the rename must still load.
                    for kind in ["data", "source"] {
                        let named = build(
                            kind,
                            &BTreeMap::from([("source".to_string(), json!("books"))]),
                        )
                        .unwrap_or_else(|| panic!("{kind} builds"));
                        assert_eq!(
                            named.data_needs(),
                            vec![DataKey::Source("books".into())],
                            "{kind}: once named it asks for a SOURCE, not a route"
                        );
                    }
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
        let unconfigured = DataWidget::new(&BTreeMap::new());
        let (_, rows) = unconfigured.data(&snap);
        assert!(
            rows[0].cells[0].text.contains("no data source selected"),
            "got {:?}",
            rows[0].cells[0].text
        );

        let cfg = BTreeMap::from([("source".to_string(), json!("books"))]);
        let named = DataWidget::new(&cfg);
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
    /// and this did not — and these strings arrive from the server, which does
    /// not go through the parser, so a `crit` alert was drawn as ordinary text.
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

    /// **A layout written before the rename still loads.**
    ///
    /// `source` is the kind this widget shipped as, and a saved layout on an
    /// operator's disk names it. An alias that only lived in `build` would be
    /// half the promise — the pane also has to keep its grid config (columns,
    /// filters, alerts), because a widget that loads but forgets what it was
    /// showing is not a widget that loaded.
    #[test]
    fn a_layout_that_names_the_old_kind_still_builds_the_same_pane() {
        let cfg: BTreeMap<String, Value> = [
            ("source".to_string(), json!("books")),
            ("hidden".to_string(), json!(["px"])),
        ]
        .into_iter()
        .collect();
        let old = build("source", &cfg).expect("the old name still builds");
        let new = build("data", &cfg).expect("and so does the new one");
        assert_eq!(old.data_needs(), new.data_needs(), "same source");
        assert_eq!(
            old.config_json(),
            new.config_json(),
            "and the same config — including what the operator hid"
        );
        assert!(
            old.grid().is_some(),
            "still a grid, so it keeps the whole grid contract"
        );
    }

    /// The picker offers ONE of the two names. Offering both would put two
    /// entries in the list that build the identical pane, which reads as two
    /// different widgets.
    #[test]
    fn the_picker_offers_the_new_name_and_not_the_alias() {
        assert!(catalog().contains(&"data"), "the name it is now: {:?}", catalog());
        assert!(
            !catalog().contains(&"source"),
            "and not the alias, which would read as a second widget: {:?}",
            catalog()
        );
        // `sources` — the supervisor's status board — is a DIFFERENT widget and
        // stays. Being one letter from the old name is why this rename happened.
        assert!(catalog().contains(&"sources"));
    }
}
