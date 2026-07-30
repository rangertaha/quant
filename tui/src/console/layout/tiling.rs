//! The tiling console app — owns the Tile tree, turns key and mouse events into
//! tree mutations, and renders.
//!
//! **It has no data layer.** The one it had (route polling into a `Snapshot`,
//! per-kind widgets, a hand-written config editor) was deleted rather than
//! migrated; see `docs/planning/console-plugins.md` for what replaces it. What
//! is here is the window manager: workspaces, splits, tabs, floats, focus, the
//! key trie, the command line and the overlays.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use crossterm::event::{self, Event, KeyEvent, KeyEventKind};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::Line;
use ratatui::widgets::Paragraph;
use ratatui::Frame;

use super::super::input::complete::Completion;
use super::super::input::trie::{Chord, Keymap, Pending, Resolve};
use super::super::paint::theme::{Severity, Theme};
use super::persist;
use super::render::render_tree;
use super::tile::{Dir, SplitLayout, Tile, WidgetSpec};
use crate::client::Result;

/// The layout file: `<config>/console/tree.json`.
/// The layout file for a `profile`: `<config>/console/tree.json` for the default
/// (unnamed) profile, or `<config>/console/profiles/<name>/tree.json` for a
/// named one. Keybindings and theme stay shared at the console
/// root — only the layout (and its single-instance lock) is per-profile, so
/// several consoles can run at once, one per profile.
fn layout_path(profile: Option<&str>) -> PathBuf {
    let base = crate::client::paths::config_dir().join("console");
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
/// blank screen. Three workspaces of built-in monitors.
///
/// UNNAMED, because a workspace's name defaults to empty and its title is its
/// number. Shipping the default with names would have taught every new operator
/// that workspaces come named and left them wondering where the names went the
/// first time they made one.
/// Record a component's health during startup, replacing any earlier answer
/// for the same name.
///
/// `startup_health` rather than the live board because these run BEFORE the
/// first draw: a config problem written only to the status line is overwritten
/// by the next one before anybody sees it.
fn set_health(app: &mut App, who: &str, health: super::super::paint::row::Health) {
    match app.startup_health.iter_mut().find(|(n, _)| n == who) {
        Some(slot) => slot.1 = health,
        None => app.startup_health.push((who.to_string(), health)),
    }
}

/// Report a config file's problems on the status line AND the health board.
///
/// Both, because they answer different questions. The line is what the operator
/// sees now; the board is what they can look up later. A problem written only to
/// the line loses to the next of the several config loads that run before the
/// first frame, and one written only to the board is silent at the moment it
/// matters. The count is carried because two mistyped values reported only the
/// last one.
fn report_config_problems(app: &mut App, who: &str, problems: Vec<String>) {
    let Some(first) = problems.first() else {
        return;
    };
    // A NOTE, not an answer: nobody pressed a key to get this.
    app.note(
        if problems.len() == 1 {
            first.clone()
        } else {
            format!("{first} (+{} more)", problems.len() - 1)
        },
        Severity::Warn,
    );
    set_health(
        app,
        who,
        super::super::paint::row::Health::Degraded(if problems.len() == 1 {
            first.clone()
        } else {
            format!("{} problems: {}", problems.len(), problems.join("; "))
        }),
    );
}

fn default_layout() -> Tile {
    use SplitLayout::{Cols, Rows, Tabbed};
    Tile::split(
        Tabbed,
        vec![
            // The first workspace LEADS WITH A TABLE, because `table` is the
            // kind that draws a feed and a default layout containing none is a
            // console that shows nothing on a machine where something is
            // running. It used to be a third `health` pane, from when no pane
            // could draw rows at all.
            Tile::split(
                Cols,
                vec![
                    Tile::leaf("table"),
                    Tile::split(Rows, vec![Tile::leaf("health"), Tile::leaf("perf")]),
                ],
            ),
            Tile::split(
                Cols,
                vec![
                    Tile::leaf("health"),
                    Tile::split(Rows, vec![Tile::leaf("health"), Tile::leaf("perf")]),
                ],
            ),
            Tile::split(Cols, vec![Tile::leaf("health")]),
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

/// Does the rect contain the cell at `(col, row)`?
fn rect_contains(r: ratatui::layout::Rect, col: u16, row: u16) -> bool {
    col >= r.x && col < r.right() && row >= r.y && row < r.bottom()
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

/// A float being dragged by its header.
#[derive(Debug, Clone, Copy)]
pub(crate) struct FloatDrag {
    which: usize,
    grab_x: u16,
    grab_y: u16,
    what: DragKind,
    from: Rect,
    from_place: super::tile::FloatRect,
}

/// What a drag is doing to the float.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DragKind {
    Move,
    ResizeTopRight,
}

/// How many cells at the right end of the header are the resize grip rather
/// than drag surface. Two, so it is hittable without swallowing the header of a
/// narrow float.
const GRIP_W: u16 = 2;

pub(crate) const MAX_WORKSPACES: usize = 9;

pub(crate) const HELP_TABS: [&str; 4] = ["NAV", "TABS", "WIDGETS", "COMMANDS"];

pub(crate) struct Float {
    pub tile: Tile,
    pub place: super::tile::FloatRect,
    /// Where it came from, so it can go back there.
    ///
    /// The container it left, by ID, and the index it sat at. By id because
    /// taking a pane out can empty containers and every index after them shifts;
    /// by index within that container because "third of four" is the position an
    /// operator means when they say the same place.
    ///
    /// `None` when the origin is unknowable — a float restored from the layout
    /// file, which does not record one.
    pub home: Option<Home>,
}

/// Where a float came from.
///
/// A SIBLING, not just the container. Taking a pane out of a two-pane container
/// leaves it with one child, and a single-child container is flattened away — so
/// by the time the float is toggled back, the container it left may no longer
/// exist and its id names nothing. The sibling does exist: flattening promotes
/// it, it keeps its id, and "put me back next to that" survives every
/// rearrangement of the tree around it.
///
/// The container and index are kept as a fallback for the case with no sibling
/// at all — a lone pane in its own container.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Home {
    /// The pane it sat immediately after, or before when it was first.
    pub sibling: Option<u64>,
    /// Which side of that sibling.
    pub after: bool,
    pub container: u64,
    pub index: usize,
}

/// How often every component is asked how it is doing.
///
/// Frequent enough that a component going quiet is noticed while it still
/// matters, slow enough that the harvest is free — it walks the widget store
/// and reads state the console already holds.
const HEARTBEAT: Duration = Duration::from_secs(5);

/// How long a component may go unheard from before its last word stops being
/// believed. Three heartbeats: one missed beat is a slow frame, three is a
/// component that has stopped answering.
const HEALTH_STALE: Duration = Duration::from_secs(15);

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
    Pane {
        id: u64,
        label: String,
        description: String,
    },
    Widget {
        kind: String,
        /// What the kind is for, from [`super::super::widget::kind::Kind::about`]. Carried
        /// rather than looked up so the finder searches a kind's description
        /// exactly as it searches a pane's — one rule, not two.
        description: String,
    },
}

impl FindItem {
    /// What is matched against, and shown.
    fn label(&self) -> &str {
        match self {
            FindItem::Pane { label, .. } => label,
            FindItem::Widget { kind, .. } => kind,
        }
    }

    /// The second line of text a query may match — empty for anything that has
    /// none.
    fn description(&self) -> &str {
        match self {
            FindItem::Pane { description, .. } => description,
            FindItem::Widget { description, .. } => description,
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

/// One scored result: the item, and where the query matched its label.
///
/// The positions travel with the match because the popup draws them bright —
/// the operator has to be able to see WHY a fuzzy hit is in the list, or a
/// subsequence match reads as a random entry.
struct FindHit {
    item: FindItem,
    matched: Vec<usize>,
}

/// The find palette's state.
struct Find {
    query: String,
    sel: usize,
    top: usize,
}

/// The `Ctrl-w n` widget picker (modal): choose a kind to place.
struct Picker {
    items: Vec<String>,
    sel: usize,
    place: Place,
    query: String,
    top: usize,
}

impl Picker {
    /// The kinds matching the query, best first.
    ///
    /// FUZZY, on the same [`score`](super::super::input::complete::score) the `:` line and the
    /// finder use — one matcher in the console, so `tbtr` reaches `table:trader`
    /// wherever it is typed.
    ///
    /// Returned with the matched positions, so the list can light the characters
    /// the query hit. A subsequence match whose reason cannot be seen reads as a
    /// random entry.
    fn matches(&self) -> Vec<(&str, Vec<usize>)> {
        let q = self.query.trim();
        if q.is_empty() {
            return self
                .items
                .iter()
                .map(|i| (i.as_str(), Vec::new()))
                .collect();
        }
        let mut scored: Vec<(i32, usize, &str, Vec<usize>)> = self
            .items
            .iter()
            .enumerate()
            .filter_map(|(ord, item)| {
                let (s, matched) = super::super::input::complete::score(q, item)?;
                Some((s, ord, item.as_str(), matched))
            })
            .collect();
        // Best first; ties in CATALOG order, so an equally-good pair does not
        // swap places between keystrokes for a reason nobody can see.
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        scored
            .into_iter()
            .map(|(_, _, item, matched)| (item, matched))
            .collect()
    }
}

/// The console application state.
pub struct App {
    pub tree: Tile,
    pub keymap: Keymap,
    pub pending: Pending,
    pub theme: Theme,
    line: (String, Severity),
    line_fresh: bool,
    buried: Vec<(String, Severity)>,
    pub help: bool,
    pub dirty: bool,
    pub quit: bool,
    /// Layout edits don't persist in read-only mode (another console owns the
    /// file, or the file is newer than this build).
    pub read_only: bool,
    mode: String,
    picker: Option<Picker>,
    keys_since: Option<Instant>,
    find: Option<Find>,
    slide_ms: u128,
    started: Instant,
    pub last_ok: Option<Instant>,
    cmdline: Option<String>,
    completion: Option<Completion>,
    floats: Vec<Float>,
    last_body: Option<Rect>,
    float_rects: Vec<Rect>,
    descriptions: super::super::input::command::Descriptions,
    perf: super::super::perf::Perf,
    default_actions: Vec<super::super::widget::action::Action>,
    last_workspace: Option<usize>,
    middleware: super::super::input::middleware::Stack,
    selected: Option<u64>,
    pane_scroll: std::collections::BTreeMap<u64, usize>,
    help_tab: usize,
    help_row: usize,
    help_view_rows: usize,
    help_query: String,
    help_scroll: usize,
    key_echo: bool,
    drag: Option<FloatDrag>,
    float_focus: Option<usize>,
    startup_health: Vec<(String, super::super::paint::row::Health)>,
    health: std::collections::BTreeMap<String, (super::super::paint::row::Health, Instant)>,
    last_heartbeat: Instant,
    progress: std::collections::BTreeMap<String, (String, Option<f64>, u64)>,
    panel: Option<super::chrome::Panel>,
    drawer: bool,
    /// The pane config editors — **one state per config pane**, keyed by the id
    /// of the pane the editor is DRAWN IN.
    ///
    /// This was a single `Option<ConfigEdit>` while `config` was already a
    /// placeable kind, and the two facts could not both be true. `$mod-d` put a
    /// config pane anywhere, but only whichever one happened to hold the slot
    /// had live state or took a single key; every other one drew a hard-coded
    /// default and was inert. A pane that looks placed and answers nothing is
    /// worse than a kind that cannot be placed at all — the operator has no way
    /// to tell the dead one from the live one, because they draw identically.
    /// The slot cost the other direction too: `$mod-c` with an editor already
    /// open overwrote its state rather than giving the new pane its own, so the
    /// first editor's tab, cursor and open dropdown vanished under a second one.
    ///
    /// Keyed by the EDITOR's pane and not by its target, because that is the
    /// identity both input and drawing already resolve through: the keyboard
    /// goes to the editor in the FOCUSED pane, and each pane draws from the
    /// entry under its own id. Two editors may perfectly well configure the same
    /// target, and keying by target would silently merge them.
    /// [`ConfigEdit`] has carried both ids since it stopped being an overlay —
    /// it was per-pane in everything but storage.
    ///
    /// Nothing inserts or removes outside [`reconcile_configs`](Self::reconcile_configs)
    /// and the `config` action, so an entry cannot outlive its pane. As one slot
    /// that outliving was a live [`Owner::Form`] holding the keyboard with
    /// nothing on screen — a frozen console, and the reason the guard that
    /// cleared the slot existed at all.
    configs: std::collections::BTreeMap<u64, ConfigEdit>,
    /// What is open, for the owners that have moved onto the focus stack.
    ///
    /// A STAGED migration, and this note is where its remaining work is
    /// recorded — a refactor whose progress lives only in a commit message is
    /// one nobody can pick up. `Rename` has moved. Still holding their own
    /// state in their own field: `App::help`, `App::find`, `App::cmdline`,
    /// `App::picker`, one each, and `App::configs`, which holds TWO — the pane
    /// config editor and the source dropdown nested inside it, whose "am I
    /// open" answers are one field apart rather than one variant apart.
    /// `App::row_menu` holds two the same way: the row-action menu and the
    /// parameter form nested inside it, and `App::topic_pick` is a third. That one nests rather than sits beside,
    /// which is deliberate — the form belongs to the menu that opened it, so
    /// there is exactly one answer to "which row is being acted on". Each of
    /// these is an owner whose "is it open" question is answered by a
    /// different field, which is exactly the drift [`Owner::ALL`] and
    /// `input_owner` exist to contain until they land here.
    ///
    /// Written as owning-type paths rather than bare names because the bare
    /// names are NOT unique: the source dropdown is `ConfigEdit::picker`, one
    /// word away from the widget picker's own field. A list that said only
    /// "picker" would read as covering whichever of the two you had in mind,
    /// and the test would take a sentence about the dropdown as proof that the
    /// widget picker had been recorded.
    ///
    /// Only the paragraph naming the fields is checked, so prose after it —
    /// this paragraph included — cannot satisfy the test on the list's behalf.
    ///
    /// `the_focus_doc_lists_the_owners_that_have_not_moved_yet` fails when an
    /// owner moves into [`Focus`] and this list is not updated — which is the
    /// moment the note would otherwise go stale.
    focus: FocusStack,
    /// Show the focused pane ALONE, filling the body — i3's `fullscreen`.
    ///
    /// A flag rather than a pane id. Held by id it would go stale the moment
    /// that pane closed, and every reader would need the "what if it is gone"
    /// branch; as a flag it means "zoom whatever has focus", which is what an
    /// operator presses it for, and moving focus while zoomed just zooms the
    /// next pane rather than silently dropping out.
    pub fullscreen: bool,
    layout_path: PathBuf,
    /// Every node's points, as the manager lands them.
    ///
    /// Shared with the reader threads, which is the whole design: they publish
    /// and the render loop reads, and neither waits on the other. The console
    /// takes this lock ONCE per frame — see `App::render` — so a feed is
    /// delayed by at most one frame's drawing and never loses a point.
    ///
    /// An `Arc<Mutex<_>>` on `App` rather than a channel because the bus keeps
    /// STATE, not a stream: a pane that opens after a thousand ticks wants the
    /// current value of every series, which a queue it never subscribed to
    /// cannot give it.
    pub bus: std::sync::Arc<std::sync::Mutex<super::super::super::node::Bus>>,
    /// The row-action menu, if one is open.
    ///
    /// At most one. It is a modal on the row it was opened on, and a second
    /// would be a menu the operator cannot see driving a pane they are not
    /// looking at — the defect the config editor's single-slot state had.
    row_menu: Option<super::super::widget::rowmenu::RowMenu>,
    /// Previous column orders, newest last, so `u` can walk back.
    ///
    /// Per pane and bounded: two table panes are two arrangements, and an undo
    /// stack in a process that runs for weeks is another unbounded buffer if
    /// nothing caps it.
    col_undo: std::collections::BTreeMap<u64, Vec<Vec<String>>>,
    /// The VIEW over each feed pane's table: cursor, filters, highlights,
    /// alerts, search, and the column window.
    ///
    /// `console-plugins.md` §6's other half — a pane is a subscription plus a
    /// view, and [`Grid`](super::super::widget::grid::Grid) is the view. It had
    /// no production caller at all while feed panes drew rows themselves, so
    /// live data could not be filtered or searched and the console was slowly
    /// re-growing what this already does.
    ///
    /// Rebuilt from the pane's config when that changes, so a column deleted
    /// with `dd` reaches the view; the INTERACTION (cursor, query, mode) is
    /// carried across by `adopt_interaction`, which exists for exactly that.
    grids: std::collections::BTreeMap<u64, (serde_json::Value, super::super::widget::grid::Grid)>,
    /// The yanked column, if any — vim's unnamed register, one column wide.
    ///
    /// One register shared by every pane on purpose: yanking in one table and
    /// pasting in another is the useful case, and a per-pane register would
    /// refuse it for no reason.
    yanked_col: Option<String>,
    /// The pane the operator has stepped INTO with `i`, if any.
    ///
    /// **This is what makes PANE a resting level.** Below it the levels belong
    /// to the widget and bare keys are its own; above it they are the console's,
    /// so `h` means "focus left" until an operator says otherwise. Holding the
    /// pane id rather than a bool is what lets moving the focus leave the widget
    /// on its own — a console still driving a grid the operator has navigated
    /// away from is the defect this shape prevents.
    entered: Option<u64>,
    /// Which feed an unbound table pane should draw, being chosen.
    ///
    /// The pane it belongs to, and the list. With several feeds running a pane
    /// can only be told to set `topic`, and before this there was no way to do
    /// that from the keyboard at all — the pane was a dead end that named its
    /// own fix and offered no way to apply it.
    topic_pick: Option<(u64, super::super::paint::ui::Menu)>,
    /// Where a chosen action is delivered — the running nodes' stdin.
    ///
    /// A handle, not the manager: the console owns the manager only inside
    /// `run`, and an action is chosen from wherever the menu is. Empty by
    /// default, so a console with no manager (every test) reports "not running"
    /// rather than pretending to deliver.
    node_inboxes: super::super::super::node::manager::Inboxes,
    tab_hits: Vec<(u16, u16, u16, u64)>,
    leaf_hits: Vec<super::render::LeafHit>,
    /// Where each config editor's controls landed this frame, by pane id.
    ///
    /// Kept beside `tab_hits`/`leaf_hits` and cleared with them, for the reason
    /// [`super::super::widget::config::Hits`] gives: the positions are a
    /// property of the frame just drawn, so a copy that outlives the frame is
    /// wrong the moment the terminal is resized.
    ///
    /// `config::render` has always RETURNED this and the call site read only
    /// `body_top`, which left every control in the editor mouse-dead: a tab, a
    /// SAVE, the source caret and a row of an open dropdown all drew a target
    /// and answered nothing. Appended in draw order, so it is searched from the
    /// end like the other two.
    config_hits: Vec<(u64, super::super::widget::config::Hits)>,
    last_click: Option<(u64, u16, Instant)>,
}

/// The which-key leader. Named rather than spelled out at the use site, so the
/// key the drawer opens on is one thing to change.
const SPACE: Chord = Chord {
    code: crossterm::event::KeyCode::Char(' '),
    ctrl: false,
    alt: false,
};

/// The `:` command-line leader — FIXED, and therefore not in the keymap.
///
/// Named for the same reason as [`SPACE`], and with one more: a hint that
/// mentions the command line has to spell the leader, and a hint spelling it
/// independently of the code that answers it is the drift this whole file keeps
/// paying for. `hint_keys` renders from this const; `handle_key_inner` compares
/// against it.
const CMDLINE: Chord = Chord {
    code: crossterm::event::KeyCode::Char(':'),
    ctrl: false,
    alt: false,
};

/// **The modifiers a widget never claims.**
///
/// `$mod` is the window manager's at every level, and that reservation is
/// exactly what lets a widget in a pane claim every BARE key there is: the pane
/// it is drawn in can still be zoomed, closed or split out from under it. The
/// guard in `handle_key_inner` reads this to decide whether a key an owner did
/// not use may run on to the keymap.
const WINDOW_LEADER: crossterm::event::KeyModifiers = crossterm::event::KeyModifiers::ALT
    .union(crossterm::event::KeyModifiers::CONTROL)
    .union(crossterm::event::KeyModifiers::SUPER);

/// **The opening hint, rendered from the keymap rather than written out.**
///
/// It named `Ctrl-w n add` for as long as the window leader has been single Alt
/// chords — the first line of every session advertising a chord that does
/// nothing — and `: search`, which is the command line and has never been a
/// search. Nothing failed, because a string literal has no relationship to the
/// bindings it claims to describe.
///
/// So it claims nothing. It names the ACTIONS worth knowing on the first frame
/// and asks the keymap what fires them, which makes it right for an operator who
/// set `mod_key = "ctrl"` or rebound anything, and makes it impossible for it to
/// outlive a binding: an action nobody has a key for is DROPPED from the line
/// rather than advertised.
///
/// The order is by what a new operator needs: how to reach a pane, how to make
/// one, how to ask for anything at all, and where the rest is written down.
fn opening_hint(keymap: &Keymap) -> String {
    let mut parts: Vec<String> = Vec::new();
    for (action, label) in [("find", "find"), ("add", "add")] {
        if let Some(k) = keymap.key_for("normal", action) {
            parts.push(format!("{k} {label}"));
        }
    }
    parts.push(format!("{} commands", CMDLINE.display()));
    if let Some(k) = keymap.key_for("normal", "help") {
        parts.push(format!("{k} help"));
    }
    parts.join(" · ")
}

/// Who owns the keyboard right now.
///
/// **This is the console's input-ownership rule, as a value.** It used to be an
/// implication of where each `if` happened to sit in `handle_key`: a chain of
/// twenty "does this want the key? then take it and return" blocks, correct only
/// because of their order, with nothing anywhere saying what the order meant.
///
/// Two bugs came out of exactly that. `E` (detach the editor) sat above the
/// rename buffer, so renaming a pane "Exchange" detached the editor and ate the
/// letter. The config rail's mnemonics sat above the key-sequence trie, so
/// `Ctrl-w h` meant "go to the HELP tab" instead of "focus the pane on the
/// left". In both cases a thief ran first and returned, the real owner never saw
/// the key, the compiler was happy, and every test passed.
///
/// Now ownership is decided ONCE, here, in precedence order — and every shortcut
/// lives under [`Owner::None`], so it is structurally unable to fire while
/// anything is typing. Adding a new owner means adding a variant and answering
/// the match, rather than guessing a line number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Owner {
    Help,
    Rename,
    Palette,
    CommandLine,
    Picker,
    /// A row-action menu, dropped on a table pane's cursor row.
    RowMenu,
    /// The topic picker: which feed an unbound table pane should draw.
    TopicPick,
    /// Its parameter form, ABOVE the menu: a list behind a form must not take
    /// the arrows, or the operator moves a selection under a form they thought
    /// they were typing into.
    RowForm,
    /// The pane config editor.
    Form,
    /// Its source dropdown, which owns the keyboard ABOVE the form: a list that
    /// is dropped down takes the arrows, or the operator moves the tab rail
    /// while looking at a list they thought they were moving through.
    Dropdown,
    None,
}

/// One column operation, on the column under a table's cursor.
///
/// Named rather than five booleans or five near-identical methods: they share
/// the read of the current order and the clamp of the cursor, and splitting them
/// is how two of the five come to disagree about which column `at` means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ColumnOp {
    Delete,
    Yank,
    PasteAfter,
    PasteBefore,
    Undo,
}

/// What the config editor is doing to the row under its cursor.
///
/// Named rather than a `bool` parameter: `edit_config_row(true)` at the call
/// site says nothing about which of the two it is, and the two are "switch this
/// off" and "remove this permanently".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConfigOp {
    Toggle,
    Delete,
}

/// ONE pane config editor's state.
///
/// Held by the app rather than by the renderer because all of it survives a
/// redraw: a dropdown that closed itself every frame would be unusable, and a
/// scroll offset recomputed per frame is a scrollbar the operator can see and
/// cannot move.
///
/// One VALUE per config pane, in [`App::configs`] under the pane's own id. It
/// hung off a single `Option` for a while, which is what made a second config
/// pane inert — see that field for what that cost. Nothing here changed to fix
/// it: `pane` and `target` were already the two ids a per-pane editor needs, so
/// the type was per-pane in everything but where it was kept.
///
/// This paragraph and the two above it used to sit on [`ConfigOp`], which is a
/// two-variant verb and not state at all — a doc block one blank line short of
/// its item, so rustdoc silently gave the editor's whole rationale to the enum
/// above it and left `ConfigEdit` undocumented.
#[derive(Debug, Clone)]
struct ConfigEdit {
    /// The config widget's OWN pane — where it is drawn, and what focusing it
    /// means. It is a widget in the tree like any other, not an overlay with a
    /// private draw site.
    pane: u64,
    /// The pane it is configuring. Separate from `pane` because a widget that
    /// lives somewhere and a widget that acts on something are two facts, and
    /// collapsing them is what made this an overlay: an editor drawn ON its
    /// subject can imply its target from where it sits, and one in its own pane
    /// cannot.
    target: u64,
    tab: super::super::widget::config::Tab,
    side: super::super::widget::config::Side,
    scroll: usize,
    /// Which of the tab's rows the cursor is on — an index into
    /// [`super::super::widget::config::rows`], not a line on screen, so a heading drawn
    /// between two lists cannot be selected and the marker cannot drift off the
    /// row `d` would delete.
    ///
    /// Clamped when it is READ rather than when the config changes: deleting the
    /// last rule shortens the list under the cursor, and a stored index that
    /// outlived its row is exactly how the wrong record gets deleted next.
    row: usize,
    /// Whether the body should scroll to the cursor this frame — true only just
    /// after it moved, so the scroll keys are not overwritten before the next
    /// draw. Same rule, and the same reason, as `View::follow_selection`.
    follow: bool,
    /// The source dropdown.
    picker: super::super::widget::config::Picker,
    /// The opening question's list: which node this pane configures.
    ///
    /// Per editor, and holding its own selection, because two config panes can
    /// be on screen and each is asking about a different pane. A list rebuilt
    /// from the registry every frame would draw fine and lose the highlight the
    /// moment a feed ticked.
    nodes: super::super::paint::ui::Menu,
    /// The param being edited, and the field holding what has been typed.
    ///
    /// One at a time: a form where several rows are half-edited has no answer
    /// to "what does Enter commit". The index is into the node's DECLARED
    /// params, so a manifest that changes under an open editor cannot leave the
    /// buffer attached to a different setting than the one on screen — the
    /// index is re-checked against the list when it commits.
    editing: Option<(usize, super::super::widget::form::Field)>,
}

impl ConfigEdit {
    fn new(pane: u64, target: u64) -> ConfigEdit {
        ConfigEdit {
            pane,
            target,
            tab: super::super::widget::config::Tab::default(),
            side: super::super::widget::config::Side::default(),
            scroll: 0,
            row: 0,
            follow: false,
            picker: super::super::widget::config::Picker::default(),
            nodes: super::super::paint::ui::Menu::default(),
            editing: None,
        }
    }
}

/// One open overlay, and its state.
///
/// [`Owner`] says who owns the keyboard; `Focus` is where that owner's payload
/// lives, and [`FocusStack`] is what holds them. Today most payloads are still
/// separate `Option` fields, so ownership is *derived* — illegal states are
/// unreachable but still representable, and the console has shipped bugs from
/// exactly that gap: a DETAIL buffer that outlived its editor owned every key
/// and every click and left only Ctrl-C.
///
/// **Migrated one owner at a time**, because the fields have about two hundred
/// references between them and a single sweep of that size is how a refactor
/// ships three regressions — this one already has. `Owner`/`overlay_active` stay
/// the one precedence rule throughout, so nothing else has to know which have
/// moved.
///
/// See `docs/planning/architecture-elm.md` §Migration step 1, including the
/// correction: the plan's flat one-slot `Focus` is the wrong shape.
enum Focus {
    Rename(super::render::Rename),
}

impl Focus {
    /// Which owner this payload belongs to — the stack's identity for it, so
    /// "close the rename" needs no second enum to say which one that is.
    fn owner(&self) -> Owner {
        match self {
            Focus::Rename(_) => Owner::Rename,
        }
    }
}

/// **What is open, and what is underneath it.**
///
/// A STACK, not a single slot. Overlays nest: help over a half-filled entity
/// form keeps the form, and closing help returns to it. The Elm plan sketched
/// one mutually exclusive value, which would have destroyed that form the moment
/// the operator pressed a key to dismiss the help they opened to check one
/// binding — see `an_overlay_over_another_does_not_destroy_it`.
///
/// Two questions, kept apart:
///
/// * **Who has the keyboard?** [`Owner::ALL`], a static precedence, read by the
///   keyboard, the painter and the pointer alike. Not this type.
/// * **What is open, and in what order?** This. Closing the top returns to what
///   was beneath, rather than to whatever else happened to still be `Some` —
///   which is how the console used to arrive in states nobody opened.
///
/// **At most one of each owner.** Opening a rename while one is open replaces
/// it; it does not stack a second, so there is no way to close one and find
/// another underneath that the operator never asked for.
#[derive(Default)]
struct FocusStack {
    open: Vec<Focus>,
}

impl FocusStack {
    /// Open an overlay, replacing any earlier one of the same owner.
    fn open(&mut self, f: Focus) {
        let owner = f.owner();
        self.open.retain(|x| x.owner() != owner);
        self.open.push(f);
    }

    /// Close this owner's overlay, wherever it is in the stack.
    ///
    /// By owner rather than "the top", because the thing being closed is not
    /// always what has the keyboard — `Esc` reaches the owner that asked for it.
    fn close(&mut self, owner: Owner) {
        self.open.retain(|x| x.owner() != owner);
    }

    /// Is this owner's overlay open — at any depth?
    ///
    /// At any depth, because that is what the `Option` fields it replaces meant:
    /// a rename under a help overlay is still a rename, and `Owner::ALL` is what
    /// decides which of the open ones has the keyboard.
    fn has(&self, owner: Owner) -> bool {
        self.open.iter().any(|x| x.owner() == owner)
    }

    fn find(&self, owner: Owner) -> Option<&Focus> {
        self.open.iter().find(|x| x.owner() == owner)
    }

    fn find_mut(&mut self, owner: Owner) -> Option<&mut Focus> {
        self.open.iter_mut().find(|x| x.owner() == owner)
    }

    /// Take this owner's overlay out of the stack, payload and all.
    fn take(&mut self, owner: Owner) -> Option<Focus> {
        let i = self.open.iter().position(|x| x.owner() == owner)?;
        Some(self.open.remove(i))
    }

    fn rename(&self) -> Option<&super::render::Rename> {
        match self.find(Owner::Rename) {
            Some(Focus::Rename(r)) => Some(r),
            _ => None,
        }
    }

    fn rename_mut(&mut self) -> Option<&mut super::render::Rename> {
        match self.find_mut(Owner::Rename) {
            Some(Focus::Rename(r)) => Some(r),
            _ => None,
        }
    }
}

/// Where an owner is DRAWN./// Where an owner is DRAWN.
///
/// Not one per owner: the config editor draws its own dropdown and its DETAIL
/// field, so three owners share that layer. Two are not overlays at all — a
/// rename is drawn in place on the tab strip or a pane border, and a widget
/// capturing raw text draws inside its own pane — and those paint with the
/// tree, wherever it happens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Layer {
    InPlace,
    CommandLine,
    Picker,
    Palette,
    Help,
}

impl Owner {
    /// **The console's input precedence, loudest first.**
    ///
    /// One list, and both halves of the console read it: [`App::input_owner`]
    /// takes the first active entry, and [`App::render`] paints the active
    /// layers in reverse. They were two independently written orderings of the
    /// same eleven overlays, and nothing tied them — an owner that is active but
    /// not drawn is a frozen console, and an owner drawn under something else is
    /// a keystroke going somewhere the operator cannot see. Both have shipped:
    /// the config dropdown could own input while neither draw site fired
    /// (f10f076), and a DETAIL buffer outliving its editor swallowed every key
    /// AND every click, leaving only Ctrl-C. Each was repaired at its own site.
    ///
    /// The two orderings also simply disagreed: `Form` outranked `Relations` and
    /// was drawn underneath it, `Picker` outranked `ActionMenu` and was drawn
    /// below it, and the config editor's dropdown ranked under three overlays it
    /// was painted over. Nothing reached two of those at once, so they were
    /// latent — which is what the two shipped freezes are the reachable end of.
    const ALL: [Owner; 10] = [
        Owner::Help,
        Owner::Rename,
        Owner::Palette,
        Owner::CommandLine,
        Owner::Picker,
        // The row-action FORM above its own MENU, for the reason `Dropdown`
        // sits above `Form` below: a list behind a form must not take the
        // arrows. Both are above the pane, which is what makes `Esc` step out
        // one level at a time — form, then menu, then back to the row cursor.
        Owner::RowForm,
        Owner::RowMenu,
        Owner::TopicPick,
        // ABOVE the form: while a list is dropped down it takes the arrows.
        // `Owner::ALL` is the precedence order `input_owner` walks, so putting
        // `Form` first here would silently make the form answer for its own
        // open dropdown — the two are ranked in one place precisely so they
        // cannot disagree.
        Owner::Dropdown,
        Owner::Form,
    ];

    pub(crate) fn typing(self) -> Option<&'static str> {
        match self {
            Owner::CommandLine => Some("CMD"),
            Owner::Palette => Some("FIND"),
            Owner::Rename => Some("RENAME"),
            // The HELP page and the pane PICKER both eat every letter into a
            // query while they are up — they were the two surfaces that
            // captured keys and said nothing anywhere.
            Owner::Help => Some("SEARCH"),
            Owner::Picker => Some("ADD"),
            // The form and its dropdown are NAVIGATED, not typed into — the
            // arrows move a rail and a list. A surface that says "typing" while
            // the letters are shortcuts teaches the operator the wrong thing.
            Owner::Form | Owner::Dropdown => None,
            // The MENU is navigated; its FORM is typed into, and says so — a
            // form that captures every letter while the bar shows the window
            // mode is the surface class this table exists to make impossible.
            Owner::RowMenu | Owner::TopicPick => None,
            Owner::RowForm => Some("ACTION"),
            // Nobody is typing; the bar shows the editing mode instead.
            Owner::None => None,
        }
    }

    /// The layer this owner is drawn on.
    fn layer(self) -> Layer {
        match self {
            Owner::Help => Layer::Help,
            Owner::Palette => Layer::Palette,
            Owner::CommandLine => Layer::CommandLine,
            Owner::Picker => Layer::Picker,
            // The editor draws OVER the pane it is editing, and its dropdown
            // over the editor. In place, not a centred float: you configure the
            // thing you are looking at.
            Owner::Form | Owner::Dropdown => Layer::InPlace,
            // All three are drawn inside the pane they belong to.
            Owner::RowMenu | Owner::RowForm | Owner::TopicPick => Layer::InPlace,
            Owner::Rename | Owner::None => Layer::InPlace,
        }
    }
}

impl App {
    pub fn new(mut tree: Tile) -> App {
        // The root IS the workspace container, whoever built it: numbered tabs,
        // pinned, and THE strip — the one node whose children are workspaces.
        // Enforced here rather than in `Tile::root` so a tree that came from a
        // saved layout — or from a test — cannot be a console whose workspace
        // strip is a column nobody can change back, and at the single funnel
        // every tiling tree passes through so a caller that built its root some
        // other way cannot forget it. A float never comes through here, which
        // is exactly why its root is not marked and gets the ordinary
        // invariants.
        //
        // One call, not the three setters it used to be: all three are no-ops
        // on a `Tile::Leaf` and all three were called for their effect, so a
        // bare leaf root — which a layout file can hold — passed through
        // untouched. See `Tile::make_workspace_root`.
        tree.make_workspace_root();
        // And SHAPED now, not at the first mutation: normalize is what wraps a
        // bare pane at the top level into a workspace. Leaving it until
        // something else happened to call it meant the console started with a
        // shape it would never return to.
        tree.normalize();
        // Built from the map the console will actually resolve against, so the
        // first line an operator reads names keys they can press. See
        // [`opening_hint`] for what the literal it replaced was still claiming.
        let keymap = Keymap::default();
        let line = opening_hint(&keymap);
        App {
            tree,
            keymap,
            pending: Pending::default(),
            theme: super::super::paint::theme::default_theme(),
            // The opening hint names the two ways IN — find a pane, add a pane
            // — before the ways to look things up. Reaching a pane leads,
            // because it is the most-used motion in a tiling console and a key
            // with no hint is a key nobody finds.
            line: (line, Severity::Info),
            line_fresh: false,
            buried: Vec::new(),
            help: false,
            dirty: true,
            quit: false,
            read_only: false,
            mode: "normal".into(),
            picker: None,
            keys_since: None,
            find: None,
            slide_ms: super::super::paint::ui::SLIDE_MS,
            started: Instant::now(),
            last_ok: None,
            cmdline: None,
            completion: None,
            floats: Vec::new(),
            last_body: None,
            float_rects: Vec::new(),
            descriptions: super::super::input::command::Descriptions::builtin(),
            perf: super::super::perf::Perf::new(),
            default_actions: Vec::new(),
            fullscreen: false,
            last_workspace: None,
            middleware: super::super::input::middleware::Stack::new(),
            selected: None,
            drag: None,
            key_echo: false,
            help_scroll: 0,
            help_query: String::new(),
            help_tab: 0,
            help_row: 0,
            help_view_rows: 10,
            pane_scroll: std::collections::BTreeMap::new(),
            float_focus: None,
            startup_health: Vec::new(),
            health: std::collections::BTreeMap::new(),
            last_heartbeat: Instant::now(),
            progress: std::collections::BTreeMap::new(),
            panel: None,
            drawer: false,
            configs: std::collections::BTreeMap::new(),
            focus: FocusStack::default(),
            // The default workspace's file. Under test it is a scratch path
            // instead: `App::new` is called by forty-odd tests, `run` overwrites
            // this for the real thing, and a test that reached a save — `:write`,
            // `:wq`, or SAVE in the config editor — would otherwise write over
            // the layout of whoever ran `cargo test`. Nothing warns about that
            // and the damage is silent, so the path is never the real one unless
            // the console is really running.
            #[cfg(not(test))]
            layout_path: layout_path(None),
            // A path PER APP, not one shared by the suite. Tests run in
            // parallel and several of them save; a single scratch file meant
            // one test's `:write` clobbering another's between its write and
            // its read — a flake that only appears under load, which is the
            // worst kind to chase.
            #[cfg(test)]
            layout_path: {
                use std::sync::atomic::{AtomicU64, Ordering};
                static N: AtomicU64 = AtomicU64::new(0);
                std::env::temp_dir().join(format!(
                    "quantui-test-{}-{}.json",
                    std::process::id(),
                    N.fetch_add(1, Ordering::Relaxed)
                ))
            },
            bus: std::sync::Arc::new(std::sync::Mutex::new(super::super::super::node::Bus::new())),
            row_menu: None,
            col_undo: std::collections::BTreeMap::new(),
            grids: std::collections::BTreeMap::new(),
            yanked_col: None,
            entered: None,
            topic_pick: None,
            node_inboxes: super::super::super::node::manager::Inboxes::new(),
            tab_hits: Vec::new(),
            leaf_hits: Vec::new(),
            config_hits: Vec::new(),
            last_click: None,
        }
    }

    // REMOVED: `push_alert`, which prepended a fired alert to a bounded log,
    // mirrored it into the snapshot for the Notices widget and flashed the
    // status line. Both ends of that path are gone — its producer
    // (`Grid::poll_alerts`, still live in `grid.rs`) has no caller, and its
    // consumer (the Notices widget) was deleted — so the log was written and
    // never read. `alert_log`/`alert_seq`/`ALERT_LOG_CAP`/`alert_severity` went
    // with it.
    //
    // When alerts return, the bound matters: a console left running for days
    // with a noisy rule is how an unbounded log becomes the reason the console
    // dies. And `poll_alerts` must NOT be pointed at a pane whose rows ARE the
    // alerts — a rule firing appends a row with a fresh key, which the next
    // poll reads as a new crossing: an unbounded loop.

    /// The frame counters as one line, for the status bar.
    ///
    /// Collection is ALWAYS on; displaying it is what `:perf` does. This used
    /// to publish the numbers into the snapshot for a `perf` widget to read,
    /// and when the widget layer was deleted the publish became a `let _ =`
    /// over a freshly-built JSON object: `:perf` still cost the work and showed
    /// nothing. The status line is the one surface that still draws, so the
    /// numbers go there rather than nowhere.
    ///
    /// Read off a rolling window, so the value is the recent past rather than
    /// the frame being drawn — a readout that updated inside the frame it is
    /// measuring would be measuring itself.
    fn perf_summary(&self) -> String {
        let ms = |d: std::time::Duration| d.as_secs_f64() * 1000.0;
        let mut s = format!(
            "frames: p50 {:.1}ms · p99 {:.1}ms · drawn {} · wasted {} · sampled {}",
            ms(self.perf.p50()),
            ms(self.perf.p99()),
            self.perf.drawn,
            self.perf.wasted,
            self.perf.sampled(),
        );
        if let Some(fps) = self.perf.fps() {
            s.push_str(&format!(" · {fps:.0} fps"));
        }
        s
    }

    /// Ask every component how it is doing, on a fixed cadence.
    ///
    /// Pulled here rather than left to each component to remember: a health
    /// check that only covers the components which implemented it never covers
    /// the ones that break.
    ///
    /// **Most of what it used to ask is gone with the data layer** — there are
    /// no widgets to poll and no sources to report. What survives is the half
    /// that matters at startup: the config files that failed to load. Those are
    /// reported before the first draw, into `startup_health`, and this is what
    /// moves them onto the live board where an operator can still find them ten
    /// minutes later.
    pub(crate) fn heartbeat(&mut self) {
        let now = Instant::now();
        for (who, health) in std::mem::take(&mut self.startup_health) {
            self.health.insert(who, (health, now));
        }

        // Messages that LOST THE STATUS LINE before anyone read them. `bury`
        // collects them for exactly this; when this block was cut, `buried`
        // kept collecting and nothing ever read it, so a diagnosis displaced by
        // the next message was gone for good — which is the failure the burial
        // was written to prevent. One entry for the lot, not one per message:
        // the board is a summary, and this is bounded either way.
        if !self.buried.is_empty() {
            let worst = self
                .buried
                .iter()
                .map(|(_, s)| *s)
                .max()
                .unwrap_or(Severity::Warn);
            let list: Vec<&str> = self.buried.iter().map(|(m, _)| m.as_str()).collect();
            let what = format!(
                "{} message{} you did not see: {}",
                list.len(),
                if list.len() == 1 { "" } else { "s" },
                list.join(" · ")
            );
            let health = if worst >= Severity::Error {
                super::super::paint::row::Health::Down(what)
            } else {
                super::super::paint::row::Health::Degraded(what)
            };
            self.health
                .insert("status:overwritten".to_string(), (health, now));
        }

        // The LAYOUT: a second console on the same profile runs read-only, so
        // every `:w` it does silently changes nothing. Announced once at
        // startup before this, which is exactly when an operator is least
        // likely to be reading the status line.
        let layout = if self.read_only {
            super::super::paint::row::Health::Degraded(
                "read-only — another console holds this profile".into(),
            )
        } else {
            super::super::paint::row::Health::Ok
        };
        self.health.insert("layout".into(), (layout, now));

        self.last_heartbeat = now;
    }

    /// The board, worst first, with a stale component reported as degraded.
    ///
    /// Worst first because the board exists to answer "is anything wrong", and
    /// that answer must never be below the fold. And a component that has
    /// STOPPED answering reads `degraded`, not `ok`: silence is the failure mode
    /// a periodic health check exists to catch, and one that is not known to be
    /// fine must not be drawn as fine.
    pub(crate) fn health_board(&self) -> Vec<(String, super::super::paint::row::Health, bool)> {
        let mut out: Vec<(String, super::super::paint::row::Health, bool)> = self
            .health
            .iter()
            .map(|(who, (h, at))| {
                let stale = at.elapsed() > HEALTH_STALE;
                let shown = if stale && *h == super::super::paint::row::Health::Ok {
                    super::super::paint::row::Health::Degraded(format!(
                        "no report for {}s",
                        at.elapsed().as_secs()
                    ))
                } else {
                    h.clone()
                };
                (who.clone(), shown, stale)
            })
            .collect();
        out.sort_by(|a, b| b.1.rank().cmp(&a.1.rank()).then_with(|| a.0.cmp(&b.0)));
        out
    }

    pub(crate) fn heartbeat_due(&self) -> bool {
        self.last_heartbeat.elapsed() >= HEARTBEAT
    }

    /// What the board would DRAW, as one comparable value.
    ///
    /// The run loop redraws after a heartbeat only when this changes. The
    /// timestamps move every beat and the staleness verdict is derived from
    /// them, so comparing the raw map would mark the screen dirty every few
    /// seconds forever — a wasted redraw the perf counters would then dutifully
    /// count. This compares what an operator can see instead.
    fn health_fingerprint(&self) -> Vec<(String, super::super::paint::row::Health)> {
        self.health_board()
            .into_iter()
            .map(|(who, h, _)| (who, h))
            .collect()
    }

    /// What the status bar draws for progress: the most recently updated
    /// reporter, and how many others are live.
    ///
    /// Most RECENT rather than first-by-name, because the map is ordered by
    /// reporter name and the alphabet has nothing to do with what the operator
    /// is waiting on.
    fn progress_view(&self) -> Option<super::chrome::Progress> {
        let (who, (label, frac, _)) = self.progress.iter().max_by_key(|(_, (_, _, seq))| *seq)?;
        let _ = who;
        Some(super::chrome::Progress {
            label: label.clone(),
            frac: *frac,
            others: self.progress.len() - 1,
            // A phase from wall-clock time, so an indeterminate spinner turns
            // at the same rate on every machine rather than at whatever rate
            // this terminal happens to deliver events.
            phase: (self.started.elapsed().as_millis() / Self::SPINNER_MS as u128) as usize,
        })
    }

    /// Whether anything is asking for a repaint on its own — an indeterminate
    /// spinner has to keep turning even when nothing else is happening.
    fn progress_animating(&self) -> bool {
        self.progress.values().any(|(_, frac, _)| frac.is_none())
    }

    pub(crate) fn show_keys(&mut self) {
        self.help = true;
        self.help_scroll = 0;
        self.help_query.clear();
        self.help_tab = 0;
        self.help_row = 0;
        self.keys_since = Some(Instant::now());
        self.dirty = true;
    }

    /// Whether an animation is still in progress, so the run loop knows to keep
    /// redrawing instead of blocking on the next input event.
    /// Whether anything is asking for its own repaints. A thin reading of
    /// [`repaint_interval`](Self::repaint_interval), kept because "is it
    /// animating" is the question tests ask.
    #[cfg(test)]
    pub(crate) fn animating(&self) -> bool {
        self.repaint_interval().is_some()
    }

    pub(crate) fn repaint_interval(&self) -> Option<Duration> {
        let sliding = self.slide_ms > 0
            && self
                .keys_since
                .is_some_and(|t| t.elapsed().as_millis() < self.slide_ms);
        if sliding {
            return Some(Duration::from_millis(16));
        }
        // A spinner has to keep turning with no input — one that froze the
        // moment the operator stopped typing reads as the work having hung,
        // which is the opposite of what it is for.
        if self.progress_animating() {
            return Some(Duration::from_millis(Self::SPINNER_MS));
        }
        None
    }

    /// How often an indeterminate spinner advances a frame. Matches the divisor
    /// in [`progress_view`](Self::progress_view), so the console repaints
    /// exactly when the glyph changes and never merely to redraw it identically.
    const SPINNER_MS: u64 = 120;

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
                    description: widget
                        .config
                        .get("description")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string(),
                }),
                Tile::Split { children, .. } => {
                    for c in children {
                        walk(c, out);
                    }
                }
            }
        }
        walk(&self.tree, &mut out);
        // Placeable KINDS, after the open panes. From `kind::catalog` and
        // nowhere else — the same list the picker offers, so a kind cannot be
        // placeable from one and invisible to the other. Panes come first
        // because finding something already open is the common case; placing a
        // new one is the fallback.
        out.extend(
            super::super::widget::kind::catalog()
                .iter()
                .map(|k| FindItem::Widget {
                    kind: k.name.to_string(),
                    description: k.about.to_string(),
                }),
        );
        out
    }

    /// The items matching the current query, best first.
    ///
    /// FUZZY, on the same [`score`](super::super::input::complete::score) the `:` line's
    /// completion uses — one matcher for the console, so `ordfl` finds
    /// `order flow` in both places and ranks it the same way. A substring
    /// match, which this was, meant the operator had to know where in the name
    /// their letters fell.
    ///
    /// The NAME and the DESCRIPTION are both searched. A name match outranks a
    /// description match of equal quality, because the name is what the
    /// operator is most likely to be aiming at — but a pane found only by its
    /// description is still found, which is the whole reason descriptions are
    /// worth typing.
    ///
    /// An empty query lists everything, in tree order, so the palette doubles
    /// as a directory of what is open.
    fn find_matches(&self) -> Vec<FindHit> {
        let Some(f) = &self.find else {
            return Vec::new();
        };
        let q = f.query.trim();
        if q.is_empty() {
            return self
                .find_items()
                .into_iter()
                .map(|item| FindHit {
                    item,
                    matched: Vec::new(),
                })
                .collect();
        }
        // How much a description match is discounted by. Enough that an equal
        // match on the name always wins, small enough that a strong description
        // match still beats a weak name one.
        const IN_DESCRIPTION: i32 = 12;
        let mut scored: Vec<(i32, usize, FindHit)> =
            self.find_items()
                .into_iter()
                .enumerate()
                .filter_map(|(ord, item)| {
                    let on_label = super::super::input::complete::score(q, item.label());
                    let on_desc = match item.description() {
                        "" => None,
                        d => super::super::input::complete::score(q, d)
                            .map(|(s, _)| s - IN_DESCRIPTION),
                    };
                    // A match in the description lights no label positions, so it
                    // claims none — the popup would otherwise draw characters
                    // bright that the query never touched.
                    let (score, matched) = match (on_label, on_desc) {
                        (Some((s, _)), Some(d)) if d > s => (d, Vec::new()),
                        (Some((s, matched)), _) => (s, matched),
                        (None, Some(d)) => (d, Vec::new()),
                        (None, None) => return None,
                    };
                    Some((score, ord, FindHit { item, matched }))
                })
                .collect();
        // Best first; ties in TREE ORDER rather than alphabetically, so a list
        // of equally-good matches does not reshuffle itself relative to the
        // layout the operator is looking at.
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        scored.into_iter().map(|(_, _, hit)| hit).collect()
    }

    pub(crate) fn open_find(&mut self, query: &str) {
        self.find = Some(Find {
            query: query.to_string(),
            sel: 0,
            top: 0,
        });
        self.help = false;
        self.keys_since = Some(Instant::now());
        self.dirty = true;
    }

    /// Route a key while the palette is open. Returns false if it is not open.
    ///
    /// Takes the whole EVENT, not just the code. Given the code alone every
    /// control chord arrived stripped of its modifier and fell into the insert
    /// arm: `Ctrl-W` typed a `w` into the query and `Ctrl-U` a `u`, so the two
    /// universal ways to clear a prompt were the two fastest ways to corrupt it.
    fn find_key(&mut self, k: &KeyEvent) -> bool {
        use crossterm::event::KeyCode;
        if self.find.is_none() {
            return false;
        }
        let chord = Chord::from_event(k);
        let n = self.find_matches().len();
        let f = self.find.as_mut().expect("open");
        // `Ctrl-N`/`Ctrl-P` browse, as they do on the `:` line — plain `j`/`k`
        // cannot, being letters the operator is typing.
        let down =
            matches!(chord.code, KeyCode::Down) || (chord.ctrl && chord.code == KeyCode::Char('n'));
        let up =
            matches!(chord.code, KeyCode::Up) || (chord.ctrl && chord.code == KeyCode::Char('p'));
        if down {
            f.sel = if n == 0 { 0 } else { (f.sel + 1) % n };
        } else if up {
            f.sel = if n == 0 { 0 } else { (f.sel + n - 1) % n };
        } else {
            match chord.code {
                KeyCode::Esc => {
                    self.find = None;
                    self.keys_since = None;
                }
                KeyCode::Enter => self.find_confirm(),
                // The shared line editor, so the palette answers `Ctrl-W` and
                // `Ctrl-U` the way every other prompt in the console does.
                _ => {
                    if super::super::paint::ui::edit_end(&mut f.query, chord) {
                        // The selection is an index into the FILTERED list, so
                        // it has to reset when the filter changes or it would
                        // point at whatever now happens to sit at that position.
                        f.sel = 0;
                    }
                }
            }
        }
        self.dirty = true;
        true
    }

    /// Act on the selected item and close.
    fn find_confirm(&mut self) {
        let matches = self.find_matches();
        let sel = self.find.as_ref().map(|f| f.sel).unwrap_or(0);
        let Some(item) = matches.get(sel).map(|h| h.item.clone()) else {
            self.say("nothing matched", Severity::Warn);
            self.find = None;
            self.keys_since = None;
            return;
        };
        self.find = None;
        self.keys_since = None;
        match item {
            FindItem::Pane { id, label, .. } => {
                if self.tree.focus_leaf(id) {
                    self.say(format!("focused {label}"), Severity::Info);
                }
            }
            FindItem::Widget { kind, .. } => {
                // Selecting always NAVIGATES to the thing selected: an existing
                // pane is focused, and a new one is focused after being placed.
                // Adding a widget and leaving the operator somewhere else would
                // make the palette feel like it had ignored them.
                //
                // In the FOCUSED LAYER: a floated pane is not in the tree, so
                // placing into `self.tree` while a float has focus puts the new
                // pane behind the one the operator is looking at and then
                // reports success.
                let mut before = Vec::new();
                self.focused_layer().leaf_ids(&mut before);
                let selected = self.selected;
                self.focused_layer_mut()
                    .add_widget(selected, spec_from_pick(&kind));
                // Focus whichever pane is new — found by diffing, so it does
                // not depend on where `add_widget` chose to put it.
                let mut after = Vec::new();
                self.focused_layer().leaf_ids(&mut after);
                if let Some(id) = after.into_iter().find(|id| !before.contains(id)) {
                    self.focused_layer_mut().focus_leaf(id);
                }
                self.say(format!("added {kind}"), Severity::Info);
            }
        }
    }

    /// Whether something owns the pointer, the way [`Owner`] says who owns the
    /// keyboard.
    ///
    /// DERIVED from `input_owner`, not listed again. It used to be its own list
    /// of `is_some()` checks, and the two drifted the moment a new buffer was
    /// added: the rename and DETAIL fields owned every KEY but no clicks, so a
    /// click moved focus out from under a half-typed description and the text
    /// committed to whichever widget was clicked. One question, two devices.
    ///
    /// Three owners deliberately do not take the pointer:
    /// - `Help` is a lightweight overlay, dismissed by any interaction.
    /// - `Dropdown` and `WidgetRaw` draw INSIDE a pane whose chrome stays
    ///   clickable — closing a menu by clicking elsewhere is what a menu is
    ///   supposed to do.
    fn modal_open(&self) -> bool {
        matches!(
            self.input_owner(),
            Owner::Rename | Owner::Palette | Owner::CommandLine | Owner::Picker
        )
        // `Form` and `Dropdown` are deliberately NOT here, for the same reason
        // they no longer swallow window chords: the config editor is a widget
        // in a pane, so a click must be able to reach the tree and focus
        // something else. A modal that owned the pointer too could not be
        // clicked out of, and its own pane could not be focused away from.
        //
        // This comment used to say the opposite — it claimed both were listed —
        // while the `matches!` above had already dropped them. The prose was
        // the half left behind when the editor stopped being an overlay.
    }

    /// **Which LEVEL the keyboard is resolving at** — the console's half of the
    /// scope stack, as a keymap mode.
    ///
    /// DERIVED, never stored. The level is a reading of state that already
    /// exists — a container is selected, or it is not — and a second field
    /// saying the same thing is a second field to disagree. That is the same
    /// reason `fullscreen` is a flag rather than a pane id.
    ///
    /// An explicit mode (`resize`) outranks the level: it was entered
    /// deliberately and leaves deliberately, so it is not something the
    /// selection should silently change out from under.
    ///
    /// Every level inherits `normal`, which is where the global `$mod` chords
    /// live — see `Keymap::in_mode`. So this decides only what the BARE keys
    /// mean.
    fn level(&self) -> String {
        if self.mode != "normal" {
            return self.mode.clone();
        }
        // INSIDE a widget, its keys are its own — `notes.md` rule 2: bare key =
        // whoever owns this level. Checked before the selection because
        // stepping into a pane is a deliberate act and a stale container
        // selection must not outrank it.
        if self.inside().is_some() {
            return "widget".to_string();
        }
        if self.selected.is_some() {
            "container".to_string()
        } else {
            "pane".to_string()
        }
    }

    /// Step INTO the focused pane's widget.
    ///
    /// Refused, with a reason, when there is nothing in there to drive. A pane
    /// showing a placeholder has no levels of its own, and `i` silently doing
    /// nothing would be indistinguishable from `i` being unbound.
    fn enter_widget(&mut self) {
        let Some(pane) = self.focused_pane().map(Tile::id) else {
            return;
        };
        let (kind, _) = self.pane_config(pane);
        if !super::super::widget::kind::takes_a_feed(&kind) {
            self.say(format!("{kind} has no levels to enter"), Severity::Info);
            return;
        }
        match self.focused_feed() {
            Some((topic, ..)) => {
                self.entered = Some(pane);
                // Named, because `i` changes what every bare key does and the
                // only other sign of it is the breadcrumb.
                self.say(format!("in {topic} — esc to leave"), Severity::Ok);
            }
            None => self.say("nothing to enter — this pane has no feed", Severity::Info),
        }
        self.dirty = true;
    }

    /// Step OUT of a widget, back to the resting level.
    fn leave_widget(&mut self) {
        self.entered = None;
        self.dirty = true;
    }

    /// Drop an `entered` that names a pane no longer focused.
    ///
    /// Same reason `reconcile_row_menu` exists: a level the console is resolving
    /// keys in must not outlive the pane it belongs to, or bare `h` keeps
    /// driving a grid the operator navigated away from.
    fn reconcile_entered(&mut self) {
        let focused = self.focused_pane().map(Tile::id);
        if self.entered.is_some() && self.entered != focused {
            self.entered = None;
            self.dirty = true;
        }
    }

    /// The pane the operator is inside, if it is still the focused one.
    ///
    /// The same per-pane rule the row menu follows: state that names a pane is
    /// only in force while that pane has the keyboard, so navigating away
    /// cannot leave the console driving a widget nobody is looking at.
    fn inside(&self) -> Option<u64> {
        let id = self.focused_pane().map(Tile::id)?;
        self.entered.filter(|e| *e == id)
    }

    /// Decide who owns the keyboard. The ORDER of this function is the console's
    /// input precedence, stated in one place instead of spread across twenty
    /// early-returns.
    fn input_owner(&self) -> Owner {
        Owner::ALL
            .into_iter()
            .find(|o| self.overlay_active(*o))
            .unwrap_or(Owner::None)
    }

    /// Is this overlay up?
    ///
    /// The per-owner half of the precedence rule — [`Owner::ALL`] is the order,
    /// this is the predicate, and `input_owner` and `render` are the two readers.
    /// Split apart so the painter can ask about a layer without re-deriving who
    /// owns the keyboard.
    fn overlay_active(&self, o: Owner) -> bool {
        // A partial key sequence (`Ctrl-w …`) is not ownership — it is a leader
        // mid-flight, and the trie must get its second key. So the two owners
        // that would otherwise swallow it stand aside while one is pending.
        let pending = self.pending.is_active();
        match o {
            Owner::Help => self.help,
            Owner::Rename => self.focus.has(Owner::Rename),
            Owner::Palette => self.find.is_some(),
            Owner::CommandLine => self.cmdline.is_some(),
            // A picker stands aside while a key sequence is building, so the
            // trie gets its second key rather than the picker eating it.
            Owner::Picker => self.picker.is_some() && !pending,
            // The dropdown outranks the form: while a list is down, the arrows
            // move the LIST. Otherwise the operator moves the tab rail while
            // looking at a list they thought they were scrolling.
            //
            // Both ask the FOCUSED pane, not a global slot. Asked of the slot,
            // an editor in some pane the operator was not even looking at owned
            // every bare key — and with several config panes placed, whichever
            // one held the slot answered for all of them.
            // A row menu belongs to the pane it was opened on: if the focus has
            // moved elsewhere it owns nothing, so a menu can never drive a pane
            // the operator is not looking at.
            Owner::RowForm => self.row_menu_here().is_some_and(|m| m.form.is_some()) && !pending,
            Owner::RowMenu => self.row_menu_here().is_some() && !pending,
            Owner::TopicPick => self.topic_pick_here().is_some() && !pending,
            Owner::Dropdown => self.focused_config().is_some_and(|c| c.picker.open) && !pending,
            Owner::Form => self.focused_config().is_some() && !pending,
            Owner::None => false,
        }
    }

    /// The layers to paint, back to front — [`Owner::ALL`] reversed, so whoever
    /// holds the keyboard is painted LAST and nothing covers them.
    ///
    /// Derived from the same list the keyboard uses rather than hand-ordered
    /// beside it. Drawing used to be its own sequence of `if …is_some()` calls
    /// whose order WAS the z-order, with nothing tying it to the precedence
    /// list, and the two disagreed in three places. An owner active but not
    /// drawn is a frozen console; an owner drawn under something else is a
    /// keystroke going somewhere the operator cannot see. Both have shipped.
    fn overlay_layers(&self) -> Vec<Layer> {
        let mut out: Vec<Layer> = Vec::new();
        for o in Owner::ALL.into_iter().rev() {
            let l = o.layer();
            if l == Layer::InPlace || out.contains(&l) {
                continue;
            }
            if self.overlay_active(o) || self.layer_up(l) {
                out.push(l);
            }
        }
        out
    }

    /// Whether a layer is up for reasons of its own, beyond an owner on it
    /// having the keyboard.
    ///
    /// One case, and it is the reason a layer is not simply "an owner is
    /// active": the config editors are drawn whenever any widget is in edit
    /// mode, and its owner — the query box — is only sometimes among them. The
    /// pass also CLEARS the tab and button hit maps and re-derives which editor
    /// is focused, so skipping it would leave click targets pointing into an
    /// editor that has closed.
    fn layer_up(&self, _l: Layer) -> bool {
        false
    }

    pub fn handle_key(&mut self, k: KeyEvent) {
        self.dirty = true;
        self.handle_key_inner(k);
    }

    fn handle_key_inner(&mut self, k: KeyEvent) {
        // Echoed FIRST, before any handler can consume the key, so what is
        // reported is what actually arrived rather than what survived routing.
        if self.key_echo {
            let chord = Chord::from_event(&k);
            let bound = match self
                .keymap
                .resolve_preview(&self.level(), &self.pending, chord)
            {
                Some(action) => format!("→ {action}"),
                None => "(no binding)".to_string(),
            };
            self.say(
                format!("key: {} {bound}   — `:keys` to stop", chord.display()),
                Severity::Info,
            );
        }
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
        // WHO OWNS THE KEYBOARD. Decided once, in `input_owner`, and dispatched
        // here — so a shortcut cannot fire out of what somebody is typing. EVERY
        // arm `return`s, which is what makes that a structural guarantee rather
        // than a convention about the order of the code.
        //
        // `Form` and `Dropdown` briefly did not, while the config editor
        // followed the focused pane and therefore had to let the focus keys
        // past. It is pinned to one pane now, so there is nothing left for a
        // window chord to usefully do through it — moving the focus underneath
        // an open editor only creates the state where it is writing into a pane
        // the operator is not looking at. The one chord it still answers is
        // `Alt-c`, its own toggle, handled INSIDE the arm rather than by falling
        // through to the keymap.
        //
        // `no_shortcut_fires_while_anything_owns_the_keyboard` asserts this over
        // every owner. It once passed while `Form` broke the rule, because its
        // own probe keys left a key sequence half-built and the pending trie ate
        // the chord before the editor was ever asked.
        //
        // BEFORE ownership is decided, because `Owner::Form` is now "the focused
        // pane is a config pane with state", and a config pane placed since the
        // last frame has no state yet. Deciding first would hand the key to
        // `Owner::None`, and the operator's first keystroke into a freshly
        // placed editor would be a window-manager shortcut instead.
        self.reconcile_configs();
        self.reconcile_pane_state();
        self.reconcile_grids();
        self.reconcile_row_menu();
        self.reconcile_topic_pick();
        self.reconcile_entered();
        match self.input_owner() {
            // INSIDE A WIDGET the bare keys are the widget's — and they are
            // resolved by the TRIE, under mode `widget`, like every other
            // binding in the console. There is no intercept here any more:
            // `level()` returns `widget` only once an operator has stepped in
            // with `i`, and that is the whole gate.
            //
            // The keys used to be a `match` right here, which is what made them
            // unrebindable, invisible to the help page and impossible for a
            // plugin widget to add to. See the `widget` block in `trie.rs`.
            //
            // At PANE: the one key a feed-drawing pane answers before it is
            // entered — see `pane_key`.
            Owner::None if self.inside().is_none() && self.pane_key(&k) => {
                self.dirty = true;
                return;
            }

            // THE TOPIC PICKER — which feed this pane draws.
            Owner::TopicPick => {
                use super::super::paint::ui::Picked;
                let Some((pane, menu)) = self.topic_pick.as_mut() else {
                    return;
                };
                let pane = *pane;
                match menu.handle(k.code) {
                    Picked::Cancelled => self.topic_pick = None,
                    Picked::Moved => {}
                    Picked::Chosen(i) => {
                        let name = menu.options.get(i).cloned();
                        self.topic_pick = None;
                        if let Some(t) = name {
                            // Through the single write path, so the binding
                            // survives a restart like any other pane config.
                            self.set_leaf_config(pane, &serde_json::json!({ "topic": t }));
                            self.say(format!("showing {t}"), Severity::Ok);
                        }
                    }
                    // Modal over its pane: a stray letter must not reach the
                    // pane underneath.
                    Picked::Ignored => {}
                }
                self.dirty = true;
                return;
            }

            // THE ROW MENU and its FORM. Both resolve through `row_menu_here`,
            // so a menu whose pane lost the focus owns nothing.
            //
            // One arm for the two owners because `RowMenu::handle` already
            // routes to the form when one is open — splitting it here would be
            // a second copy of that precedence, in a file that has shipped bugs
            // from exactly that.
            Owner::RowMenu | Owner::RowForm => {
                use super::super::widget::rowmenu::Outcome;
                let Some(menu) = self.row_menu.as_mut() else {
                    return;
                };
                match menu.handle(&k) {
                    Outcome::Ignored => {}
                    Outcome::Consumed => {
                        self.dirty = true;
                        return;
                    }
                    Outcome::Closed => {
                        self.row_menu = None;
                        self.dirty = true;
                        return;
                    }
                    Outcome::Run(sub) => {
                        self.row_menu = None;
                        self.run_row_action(sub);
                        self.dirty = true;
                        return;
                    }
                }
            }

            // THE DROPDOWN, above the form: while a list is down the arrows
            // move the LIST. Checked first because `input_owner` ranks it
            // above `Form`, and the two must agree.
            Owner::Dropdown => {
                use crossterm::event::KeyCode as K;
                let Some(c) = self.focused_config_mut() else {
                    return;
                };
                let n = c.picker.options.len();
                match k.code {
                    K::Esc => c.picker.open = false,
                    K::Down if n > 0 => c.picker.sel = (c.picker.sel + 1) % n,
                    K::Up if n > 0 => c.picker.sel = (c.picker.sel + n - 1) % n,
                    K::Enter => {
                        let sel = c.picker.sel;
                        let what = c.picker.what;
                        self.config_pick_option(sel, what);
                    }
                    _ => {}
                }
                self.dirty = true;
            }

            // THE PANE CONFIG EDITOR — a widget, in a pane.
            //
            // Arrows and bare letters, in [`Self::form_key`], which SAYS
            // whether it took the key. A key it answered stops here: the editor
            // is pinned to the pane it opened on, so a window chord that moved
            // the focus would only strand it editing a pane the operator is no
            // longer looking at, and a key acted on twice — once by the editor
            // and once by the keymap underneath it — is the same bug wearing a
            // different hat.
            //
            // What it does NOT answer falls through, which is how `Alt-c`, its
            // own toggle, still closes it: a toggle whose key cannot close it is
            // not a toggle.
            Owner::Form => {
                if self.form_key(&k) {
                    return;
                }
            }

            // The overlay is dismissed by any key, as it is by any click.
            // Help SCROLLS. Any other key still dismisses it — the overlay is
            // something you glance at and leave — but a page that closed on the
            // very keys used to read it could not be read at all.
            Owner::Help => {
                use crossterm::event::KeyCode as K;
                let page = 10;
                let chord = Chord::from_event(&k);
                match k.code {
                    // Esc closes — and the key that OPENED it toggles, which is
                    // what a toggle means. Nothing else does: the page has a
                    // search box, so every other key is a search term, and a
                    // reference that vanished on the keys used to read it could
                    // not be read.
                    K::Esc | K::F(1) => {
                        self.help = false;
                        self.keys_since = None;
                    }
                    // The ARROWS walk the RAIL, exactly as they do in the
                    // widget config editor — `↑`/`↓` along it as it is drawn,
                    // `←`/`→` as a horizontal spelling of the same step. One
                    // rail, one set of motions, wherever it appears.
                    // `←`/`→` walk the RAIL — horizontal motion, across tabs.
                    // `↑`/`↓` move the ROW — vertical motion, down the list.
                    // The config editor gives all four to its rail because its
                    // body has `j`/`k`; here the body has a cursor and the
                    // search box owns every letter, so the arrows split.
                    K::Right => {
                        self.help_tab = (self.help_tab + 1) % HELP_TABS.len();
                        self.help_row = 0;
                        self.help_scroll = 0;
                    }
                    K::Left => {
                        self.help_tab = (self.help_tab + HELP_TABS.len() - 1) % HELP_TABS.len();
                        self.help_row = 0;
                        self.help_scroll = 0;
                    }
                    K::Down => self.help_move_row(1),
                    K::Up => self.help_move_row(-1),
                    K::PageDown => self.help_move_row(page as isize),
                    K::PageUp => self.help_move_row(-(page as isize)),
                    K::Home => self.help_move_row(isize::MIN / 2),
                    K::End => self.help_move_row(isize::MAX / 2),
                    // Run what is highlighted — see `help_take_command`.
                    K::Enter => self.help_take_command(),
                    // An UPPERCASE mnemonic jumps straight to a tab. Lowercase
                    // cannot: the search box claims every ordinary letter, and
                    // the rail is one keystroke away by arrow anyway. Same rule
                    // the config editor follows.
                    K::Char(c)
                        if c.is_ascii_uppercase()
                            && super::super::paint::ui::rail_mnemonic(&HELP_TABS, c).is_some() =>
                    {
                        self.help_tab = super::super::paint::ui::rail_mnemonic(&HELP_TABS, c)
                            .expect("just matched");
                        self.help_scroll = 0;
                    }
                    // Everything else is the search box — the shared line
                    // editor, so `Ctrl-W` and `Ctrl-U` work here exactly as
                    // they do in every other prompt in the console.
                    _ => {
                        if super::super::paint::ui::edit_end(&mut self.help_query, chord) {
                            // A changed filter shows a different list, so a
                            // cursor into the old one means nothing.
                            self.help_scroll = 0;
                            self.help_row = 0;
                        }
                    }
                }
                self.dirty = true;
                return;
            }
            Owner::Rename => {
                self.rename_key(&k);
                return;
            }
            Owner::Palette => {
                self.find_key(&k);
                return;
            }
            Owner::CommandLine => {
                self.cmdline_key(&k);
                return;
            }
            Owner::Picker => {
                self.picker_key(&k);
                return;
            }
            // Nobody is typing. Everything below is a shortcut.
            Owner::None => {}
        }
        // A BARE KEY BELONGS TO WHOEVER OWNS THE KEYBOARD. Decided once, here,
        // rather than by every arm above remembering to `return`.
        //
        // The arms that reach this line are the widgets IN a pane: they claim
        // bare keys only and let `$mod` chords past, so their own pane can
        // still be zoomed, closed or split. Two of them leaked a bare key —
        // `Owner::Dropdown` had no `return` at all, and `Owner::RowMenu` falls
        // through on `Ignored` — so bare `j`, the natural "next item", ran on
        // to the keymap and moved the FOCUS to the pane below while the list
        // stayed open on the pane the operator had left, holding a keyboard it
        // could no longer be given. `:` opened the command line over it.
        //
        // Guarding here is what makes "no shortcut fires out of what somebody
        // is typing" structural: an arm added later cannot forget it, and an
        // arm that wants a key STILL just returns. Esc is included on purpose —
        // an in-pane widget dismisses itself (`form_key`, `RowMenu::handle`),
        // and an Esc that stepped out of the widget UNDER an open list would
        // leave the list drawn with nothing owning it.
        if self.input_owner() != Owner::None && !k.modifiers.intersects(WINDOW_LEADER) {
            self.dirty = true;
            return;
        }
        // The rail's mnemonics: the highlighted letter jumps straight to its
        // tab, in EITHER case — pressing the lit character is the whole point of
        // lighting it.
        //
        // Lowercase yields to the tab it is ON. The grid's editor spends those
        // same letters where they belong — `f` adds a filter on FILTERS, `a` an
        // alert and `h` a highlight rule on ALERTS — so the tab showing keeps
        // its own letters and every other letter navigates.
        //
        // The result is press-to-go-then-press-to-act: `a` from anywhere opens
        // ALERTS, and `a` again adds one. Nothing became unreachable, which a
        // plain "lowercase always navigates" would have done to highlight rules
        // (`h` would have meant HELP everywhere, forever).
        //
        // Uppercase always navigates, and neither fires while the grid is
        // capturing text — typing a rule's value must never move the tab out
        // from under it.
        // A MODIFIED key is never a mnemonic. The rail claimed bare letters,
        // and with the window leader moved to a single Alt chord, `Alt-h` is
        // "focus left" — reading it as HELP meant the editor swallowed a
        // navigation key whenever it happened to be open, which is most of the
        // time an operator is configuring something.
        //
        // The test of it went with the config editor's rail. Whatever draws the
        // next rail — the generated form's tab strip is the obvious candidate —
        // must apply the same rule: claim BARE letters only.
        // In a non-normal mode, Esc returns to normal (i3/vim convention),
        // unless a key sequence is mid-build (then it cancels the sequence).
        if self.mode != "normal"
            && k.code == crossterm::event::KeyCode::Esc
            && !self.pending.is_active()
        {
            self.mode = "normal".into();
            return;
        }
        // Esc INSIDE a widget steps out to PANE — one level, which is the rule
        // `notes.md` gives `Esc` everywhere: it has a knowable end. Checked
        // before the container rule because the widget is the deeper level and
        // a single press must not skip past it.
        //
        // Here rather than in the keymap because `Esc` is reserved:
        // `Binding::parse` refuses it outright, so every Esc rule lives in code.
        if self.mode == "normal"
            && self.inside().is_some()
            && k.code == crossterm::event::KeyCode::Esc
            && !self.pending.is_active()
        {
            self.leave_widget();
            return;
        }
        // Esc at CONTAINER level drops the selection — the same "go outward"
        // rule one step further in, and the only way back to PANE. Here rather
        // than in the keymap because `Esc` is reserved: `Binding::parse` refuses
        // it outright, so every Esc rule in the console lives in code.
        if self.mode == "normal"
            && self.selected.is_some()
            && k.code == crossterm::event::KeyCode::Esc
            && !self.pending.is_active()
        {
            self.do_action("level-clear", None);
            return;
        }
        let chord = Chord::from_event(&k);
        // The `:` command-line leader (fixed, i3/vim-style) when idle in a
        // normal mode and no key sequence is mid-build.
        if self.mode == "normal" && !self.pending.is_active() && chord == CMDLINE {
            self.cmdline = Some(String::new());
            self.refresh_completion();
            return;
        }
        // The drawer owns the keys while it is up — it is showing you what they
        // do, so pressing one has to mean "go there", not "do whatever the
        // focused widget makes of it".
        if self.drawer {
            self.drawer_key(chord);
            return;
        }
        match self.keymap.resolve(&self.level(), &mut self.pending, chord) {
            Resolve::Action { name, count } => self.do_action(&name, count),
            Resolve::Pending => {}
            // A key the tile layer didn't claim goes to the focused widget.
            Resolve::None => {
                // Space opens the drawer on the whole keymap — a leader that
                // SHOWS you the map, which is the standard answer to a keyboard
                // app having more bindings than anyone remembers.
                //
                // It is a FALLBACK, taken only once the focused widget has
                // declined: a grid in edit mode uses Space to toggle a column,
                // and a leader that outranked it would silently break that.
                if self.mode == "normal" && chord == SPACE {
                    self.drawer = true;
                    self.pending.reset();
                }
            }
        }
    }

    /// Keys while the `:` command line is open: type to build, Tab completes,
    /// Enter runs it, Esc cancels, Backspace on an empty line closes it (vim
    /// convention).
    fn cmdline_key(&mut self, k: &KeyEvent) {
        use crossterm::event::{KeyCode, KeyModifiers};
        let code = k.code;
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        // Browse the offer list without disturbing the line. `↓`/`↑` are the
        // obvious keys; `Ctrl-N`/`Ctrl-P` are the j/k of a text field — plain
        // `j`/`k` cannot be used here because they are LETTERS the operator is
        // typing (`:new team` needs its `k`… and every other character), and
        // Ctrl-J is byte-identical to Enter in a terminal.
        if matches!(code, KeyCode::Down | KeyCode::Up)
            || (ctrl && matches!(code, KeyCode::Char('n') | KeyCode::Char('p')))
        {
            let down = matches!(code, KeyCode::Down | KeyCode::Char('n'));
            if let Some(c) = &mut self.completion {
                c.select(if down { 1 } else { -1 });
            }
            self.dirty = true;
            return;
        }
        let Some(buf) = &mut self.cmdline else { return };
        match code {
            KeyCode::Esc => {
                self.cmdline = None;
                self.completion = None;
            }
            KeyCode::Enter => {
                let cmd = self.cmdline.take().unwrap_or_default();
                self.completion = None;
                self.run_command(cmd.trim());
            }
            // Tab takes the highlighted offer and puts it on the line;
            // Shift-Tab (BackTab) walks the other way. Both cycle against what
            // was TYPED, so the list does not collapse after the first press.
            KeyCode::Tab | KeyCode::BackTab => {
                let delta = if code == KeyCode::Tab { 1 } else { -1 };
                let line = buf.clone();
                if let Some(c) = &mut self.completion {
                    let next = c.cycle(&line, delta);
                    self.cmdline = Some(next);
                }
            }
            // Deleting past the leader (empty line) closes it (vim); a
            // non-empty line falls through to the shared editor below and just
            // loses its last character.
            KeyCode::Backspace if buf.is_empty() => {
                self.cmdline = None;
                self.refresh_completion();
            }
            // Everything else that is text: the ONE line editor, so `Ctrl-W`
            // and `Ctrl-U` mean here what they mean in the palette, in a
            // rename, and in a grid's search.
            _ => {
                if super::super::paint::ui::edit_end(buf, Chord::from_event(k)) {
                    self.refresh_completion();
                }
            }
        }
        self.dirty = true;
    }

    /// The focused pane's widget kind — the status bar's right-hand label, the
    /// same role a file type plays in an editor's.
    /// The focused widget's kind, plus its INTERACTION MODE when it is in one.
    ///
    /// The mode has to be somewhere. It used to ride on the pane border and was
    /// taken off in 3c3258d, whose message claimed "the status bar carries the
    /// mode, in one fixed place" — that was wrong. The status bar's mode block
    /// is the KEYMAP's mode (`N`/`R`), which is a different thing; the widget's
    /// was nowhere. Pressing `v` then produced no visible change at all, while
    /// `y`, `d` and `e` all silently did something else.
    ///
    /// Here rather than back on the border: the border is per-pane chrome that
    /// redrew its own title on every keystroke, and only the FOCUSED widget can
    /// be in a mode anyway.
    fn focused_kind(&self) -> String {
        match self.focused_pane() {
            Some(Tile::Leaf { widget, .. }) => widget.kind.clone(),
            _ => String::new(),
        }
    }

    /// Where you are: the active root tab.
    /// **The breadcrumb** — where the keyboard is, as a path.
    ///
    /// `1 monitor › cols › [rows] › health`, root to leaf, with the SELECTED
    /// container in brackets.
    ///
    /// A mode letter was enough while there were three fixed levels. The stack
    /// has no fixed depth — a widget contributes as many levels as it declares
    /// — so what an operator needs is a path: how deep they are, and therefore
    /// how many `Esc` presses are left. "Press Esc twice" was never a promise
    /// this design could keep; "hold Esc until the path is short" is.
    ///
    /// Marking the selection rather than merely showing it is the point. The
    /// selection border says a container is selected; only the path says WHICH
    /// of the nested ones, which is exactly the question `o` and `i` are
    /// answering.
    ///
    /// **Widget levels extend it to the right**, from what the widget reports —
    /// the console does not name them. A table contributes its row cursor, so
    /// an operator who has stepped in can see that they are one `Esc` from the
    /// resting level rather than counting presses.
    fn focused_context(&self) -> String {
        let layer = self.focused_layer();
        let path = layer.focus_path();
        let mut parts: Vec<String> = Vec::new();
        let mut node = layer;
        for (depth, &i) in path.iter().enumerate() {
            let Tile::Split {
                layout, children, ..
            } = node
            else {
                break;
            };
            let Some(child) = children.get(i) else { break };
            // The ROOT's children are workspaces, and a workspace is named by
            // its number — that is how it is reached. Deeper containers have no
            // number, so they are named by what they are.
            let mut label = if depth == 0 && layout.orientation() == super::tile::Orientation::Stack
            {
                super::render::tab_label(child, i)
            } else {
                Self::crumb(child)
            };
            if Some(child.id()) == self.selected {
                label = format!("[{label}]");
            }
            parts.push(label);
            node = child;
        }
        if parts.is_empty() {
            parts.push(Self::crumb(node));
        }
        // The WIDGET-OWNED tail, only while the operator is inside one. It is
        // what makes the path say how many `Esc` presses are left: at PANE the
        // path ends at the leaf, and one step deeper it does not.
        if let Some(pane) = self.inside() {
            if let Some((_, _, rows)) = self.focused_feed() {
                let n = rows.len().saturating_sub(1);
                if n > 0 {
                    parts.push(format!("row {}/{n}", self.row_cursor(pane) + 1));
                }
            }
        }
        parts.join(" › ")
    }

    /// One step of the breadcrumb: a container's name or its layout, a pane's
    /// name or its kind — bracketed when it is the selected container.
    fn crumb(t: &Tile) -> String {
        match t {
            Tile::Split { name, layout, .. } => {
                name.clone().unwrap_or_else(|| layout.as_str().to_string())
            }
            Tile::Leaf { name, widget, .. } => name.clone().unwrap_or_else(|| widget.kind.clone()),
        }
    }

    /// Recompute the offers for the command line as it now reads.
    ///
    /// Done on every edit rather than only on Tab, so the popup is a running
    /// commentary on what you are typing — which is what makes it teach the
    /// command set rather than merely save keystrokes.
    fn refresh_completion(&mut self) {
        let src = self.completion_sources();
        self.completion = match &self.cmdline {
            Some(line) => Completion::compute(line, &src),
            None => None,
        };
    }

    /// **What the console knows, for the completer to offer.**
    ///
    /// The one production caller of `Completion::compute` passed
    /// `&Default::default()` — an EMPTY `Sources` — so every context-sensitive
    /// pool in `complete.rs` was fed nothing, and the module's own tests could
    /// not see it because they build a `Sources` by hand. `:workspace ` then
    /// offered `src.tabs`, which was `[]`: `compute` returned `None`, no popup
    /// was drawn and Tab did nothing on a console with workspaces on screen.
    /// `:rename tab ` was worse — the pool is `vec![focused_tab]` unconditionally,
    /// so it offered ONE BLANK ROW (`score("", "")` matches) and Tab replaced the
    /// token with the empty string.
    ///
    /// Every field the app can answer is answered here, and each answer is the
    /// one the corresponding command DISPATCHES on, so nothing Tab inserts can
    /// fail to resolve:
    ///
    /// * `tabs` — what `:workspace <name>` matches, which is a workspace's
    ///   stored name; an unnamed one is reachable only by its NUMBER, so that is
    ///   what it is offered as. Never a blank, which would be an offer that
    ///   inserts nothing and resolves to nothing.
    /// * `focused_tab` / `focused_pane` — through `current_name`, the same
    ///   answer the in-place rename editor seeds from, so `:rename` by command
    ///   and `:rename` by editor start from identical text.
    fn completion_sources(&self) -> super::super::input::complete::Sources {
        let tabs: Vec<String> = match &self.tree {
            Tile::Split { children, .. } => children
                .iter()
                .enumerate()
                .map(|(i, c)| match super::render::tab_name(c, i) {
                    n if n.is_empty() => (i + 1).to_string(),
                    n => n,
                })
                .collect(),
            Tile::Leaf { .. } => Vec::new(),
        };
        super::super::input::complete::Sources {
            tabs,
            focused_tab: self
                .focused_root_tab()
                .map(|id| self.current_name(super::render::RenameTarget::Tab(id)))
                .unwrap_or_default(),
            focused_pane: self
                .focused_pane()
                .map(Tile::id)
                .map(|id| self.current_name(super::render::RenameTarget::Pane(id)))
                .unwrap_or_default(),
        }
    }

    /// Keys while the which-key drawer is open. The drawer does not have its own
    /// key handling so much as it SHOWS the pending key sequence: every key
    /// still goes to the keymap, and the drawer follows it down.
    fn drawer_key(&mut self, chord: Chord) {
        use crossterm::event::KeyCode;
        match chord.code {
            KeyCode::Esc => {
                self.drawer = false;
                self.pending.reset();
            }
            // Up one level, the way `which-key` does it — so a wrong turn costs
            // one key rather than starting over.
            KeyCode::Backspace => {
                if self.pending.chords.pop().is_none() {
                    // The COUNT is pending state too. Popping only the chords
                    // left a `5` armed with nothing on screen saying so: the
                    // drawer stayed drawn (it renders on `pending.is_active()`)
                    // while no longer taking keys, and the next action ran five
                    // times — a resize five times as far — with no visible
                    // cause. Esc already resets both.
                    self.pending.reset();
                    self.drawer = false;
                }
            }
            // `level()`, not `self.mode` — the drawer is documented as showing
            // the keymap rather than having its own, and resolving at the raw
            // mode made that false: every bare level key (`o`, `i`, `hjkl`, the
            // layout verbs) is bound in `pane`/`container` and in no other mode,
            // so pressing one with the drawer up closed it and did nothing.
            _ => match self.keymap.resolve(&self.level(), &mut self.pending, chord) {
                Resolve::Action { name, count } => {
                    self.drawer = false;
                    self.do_action(&name, count);
                }
                Resolve::Pending => {}
                // A key with nothing under it closes the drawer rather than
                // falling through to the focused widget: the operator was
                // browsing bindings, not driving a grid.
                Resolve::None => self.drawer = false,
            },
        }
        self.dirty = true;
    }

    /// Parse and run a `:` command. Unknown verbs report to the status line.
    ///
    /// Aliases resolve through [`resolve`](super::super::input::command::resolve) BEFORE
    /// dispatch, so the
    /// match below only ever sees canonical names and an alias is never a
    /// second thing to keep in step.
    fn run_command(&mut self, cmd: &str) {
        let mut parts = cmd.split_whitespace();
        let Some(verb) = parts.next() else { return };
        let rest: Vec<&str> = parts.collect();
        let Some(c) = super::super::input::command::resolve(verb) else {
            self.say(
                format!("unknown command: {verb} (`:commands` lists them)"),
                Severity::Warn,
            );
            return;
        };
        self.run_action(c, &rest);
    }

    /// Run a resolved command. Reached from `:` and from a key binding, so the
    /// two can never diverge.
    fn run_action(&mut self, c: &'static super::super::input::command::Command, rest: &[&str]) {
        match c.name {
            "quit" => self.quit = true,
            "write" => self.save_layout_now(),
            "wq" => {
                self.save_layout_now();
                self.quit = true;
            }
            "close" => self.close_focused_pane(),
            "workspace" => self.cmd_tab(rest),
            "rename" => self.cmd_rename(rest, c),
            "search" => self.cmd_search(rest),
            "find" => self.open_find(&rest.join(" ")),
            // i3's `move container to workspace <n|next|prev|back>`. The
            // relative ones matter because moving a pane one workspace over is
            // the common case and naming the number is the part you have to stop
            // and work out.
            "move" => {
                let here = match &self.tree {
                    Tile::Split { focused, .. } => *focused + 1,
                    Tile::Leaf { .. } => 1,
                };
                let n = match &self.tree {
                    Tile::Split { children, .. } => children.len().max(1),
                    Tile::Leaf { .. } => 1,
                };
                match rest.first().copied() {
                    Some("next") => self.move_to_workspace(here % n + 1),
                    Some("prev") => {
                        self.move_to_workspace(if here == 1 { n } else { here - 1 });
                    }
                    Some("back") => match self.last_workspace {
                        Some(w) => self.move_to_workspace(w),
                        None => self.say("no workspace to go back to", Severity::Info),
                    },
                    _ => match rest.first().and_then(|a| a.parse::<usize>().ok()) {
                        Some(n) => self.move_to_workspace(n),
                        None => self.say(format!("usage: {}", c.usage()), Severity::Warn),
                    },
                }
            }
            "theme" => self.cmd_container_theme(rest, c),
            "fixed" => self.set_container_fixed(true),
            "dynamic" => self.set_container_fixed(false),
            "events" => self.show_widget("health", "health"),
            "perf" => match rest.first() {
                Some(&"reset") => {
                    self.perf.reset();
                    self.say("frame counters reset", Severity::Ok);
                    self.dirty = true;
                }
                _ => {
                    let s = self.perf_summary();
                    self.say(s, Severity::Info);
                }
            },
            "keys" => {
                self.key_echo = !self.key_echo;
                let (m, sv): (String, Severity) = if self.key_echo {
                    (
                        "key echo ON — press a key to see how it arrived".into(),
                        Severity::Ok,
                    )
                } else {
                    ("key echo off".into(), Severity::Info)
                };
                self.say(m, sv);
            }
            "commands" => self.cmd_commands(),
            "help" => self.show_keys(),
            // Unreachable while the table and this match agree; reported rather
            // than ignored so a command added to one and not the other is
            // visible instead of silently doing nothing.
            other => self.say(
                format!("command '{other}' is registered but not implemented"),
                Severity::Warn,
            ),
        }
    }

    /// The focused pane, whichever LAYER has it.
    ///
    /// ONE accessor, because there are fourteen places that ask and a floating
    /// layer that only some of them knew about would be a console where the
    /// config editor edits one pane while the keyboard types into another.
    fn focused_pane(&self) -> Option<&Tile> {
        match self.focused_float() {
            Some(f) => f.tile.focused_leaf(),
            None => self.tree.focused_leaf(),
        }
    }

    /// The root of the layer that has FOCUS — a float's subtree, or the tree.
    ///
    /// Every window verb goes through this. They addressed `self.tree`
    /// directly, so with a float focused `alt-q` closed a tiled pane the
    /// operator could not even see while the float they were looking at
    /// survived, and resize/layout/focus keys silently rearranged the layer
    /// behind the one in front of them. Only `move` had noticed, and it had
    /// noticed four times — one guard per direction.
    fn focused_layer_mut(&mut self) -> &mut Tile {
        match self.float_focus {
            Some(i) if i < self.floats.len() => &mut self.floats[i].tile,
            _ => &mut self.tree,
        }
    }

    /// Every layer's root — the tiling tree, then each float's.
    ///
    /// One iterator, because "do this to every layer" was written out four
    /// times and one of the copies forgot the floats.
    #[allow(dead_code)]
    fn layer_roots_mut(&mut self) -> impl Iterator<Item = &mut Tile> {
        std::iter::once(&mut self.tree).chain(self.floats.iter_mut().map(|f| &mut f.tile))
    }

    /// A pane's kind and its stored config, as the editor wants them.
    ///
    /// The config is a `Value` because that is what a generated form will read:
    /// `WidgetSpec` holds a map, and wrapping it here rather than changing the
    /// spec keeps the layout file's shape stable while the editor's input
    /// becomes manifest-shaped.
    fn pane_config(&self, id: u64) -> (String, serde_json::Value) {
        fn find(t: &Tile, id: u64) -> Option<&super::tile::WidgetSpec> {
            match t {
                Tile::Leaf {
                    id: lid, widget, ..
                } if *lid == id => Some(widget),
                Tile::Split { children, .. } => children.iter().find_map(|c| find(c, id)),
                Tile::Leaf { .. } => None,
            }
        }
        let spec = find(&self.tree, id).or_else(|| {
            // Both layers: a floated pane is configurable too, and an editor
            // that drew an empty form for one would look like a pane with no
            // settings rather than a lookup that missed.
            self.floats.iter().find_map(|f| find(&f.tile, id))
        });
        match spec {
            Some(w) => (
                w.kind.clone(),
                serde_json::Value::Object(w.config.clone().into_iter().collect()),
            ),
            None => (String::new(), serde_json::Value::Null),
        }
    }

    /// Every pane holding a config editor, across BOTH layers, in tree order.
    ///
    /// One walk, because "which panes are config panes" is asked by the
    /// reconciler, by the painter and by the `config` action, and three
    /// recursions that each decide what counts is how one of them comes to miss
    /// the floats — which `set_leaf_config` and `pane_config` had both already
    /// been caught doing.
    fn config_panes(&self) -> Vec<u64> {
        fn walk(t: &Tile, out: &mut Vec<u64>) {
            match t {
                Tile::Leaf { id, widget, .. } if widget.kind == "config" => out.push(*id),
                Tile::Leaf { .. } => {}
                Tile::Split { children, .. } => {
                    for c in children {
                        walk(c, out);
                    }
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.tree, &mut out);
        for f in &self.floats {
            walk(&f.tile, &mut out);
        }
        out
    }

    /// Every pane in the tree and the floating layer.
    fn all_panes(&self) -> Vec<u64> {
        fn walk(t: &Tile, out: &mut Vec<u64>) {
            match t {
                Tile::Leaf { id, .. } => out.push(*id),
                Tile::Split { children, .. } => {
                    for c in children {
                        walk(c, out);
                    }
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.tree, &mut out);
        for f in &self.floats {
            walk(&f.tile, &mut out);
        }
        out
    }

    /// The view for `pane`, built from its config and kept in step with it.
    ///
    /// **Rebuilt when the config changes, interaction carried across.** A column
    /// deleted with `dd` is a config change, and the view has to see it; but
    /// rebuilding naively would also throw away the cursor, the search and the
    /// mode, so a keystroke that hid a column would jump the operator back to
    /// row zero. `Grid::adopt_interaction` exists for precisely that and this is
    /// its caller.
    fn grid_for(&mut self, pane: u64) -> &mut super::super::widget::grid::Grid {
        use super::super::widget::grid::Grid;
        let (_, config) = self.pane_config(pane);
        // Keyed on the CONFIG it was built from, so a rebuild happens when that
        // changes and not once per frame. Rebuilding every frame would be
        // correct — `adopt_interaction` carries the cursor — but it would
        // reallocate the rule set on every tick of a 5,000/s feed.
        let stale = self
            .grids
            .get(&pane)
            .is_none_or(|(built_from, _)| *built_from != config);
        if stale {
            let map: std::collections::BTreeMap<String, serde_json::Value> = config
                .as_object()
                .map(|o| o.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
                .unwrap_or_default();
            let mut fresh = Grid::from_config(&map);
            fresh.set_default_actions(&self.default_actions);
            if let Some((_, prev)) = self.grids.get(&pane) {
                fresh.adopt_interaction(prev);
            }
            // WHAT THE NODE DECLARES, off the manifest the bus is holding. The
            // grid cannot read the bus and should not — it is a view over a
            // table, and this is the app handing it the other half.
            if let Some((node, specs)) = self.node_actions_for(pane) {
                fresh.set_node_actions(&node, specs);
            }
            self.grids.insert(pane, (config, fresh));
        }
        &mut self
            .grids
            .get_mut(&pane)
            .expect("just inserted if it was missing")
            .1
    }

    /// The node behind a pane, and the actions its manifest declares.
    fn node_actions_for(
        &self,
        pane: u64,
    ) -> Option<(String, Vec<crate::node::schema::ActionSpec>)> {
        use super::super::widget::feed;
        let (_, config) = self.pane_config(pane);
        let bus = self.bus.lock().ok()?;
        let topic = feed::bind(&bus, &config).topic()?.to_string();
        let node = topic.split_once('.').map(|(n, _)| n.to_string())?;
        let specs = bus.topic(&topic).map(|t| t.schema.actions.clone())?;
        Some((node, specs))
    }

    /// Build or refresh the view for every pane that draws a feed.
    ///
    /// **The render path cannot do this itself.** `grid_for` needs `&mut self`
    /// and the walk borrows the app; without this the renderer fell back to an
    /// empty grid for any pane whose view had never been built by a keystroke,
    /// so a pane the operator had not touched showed unfiltered rows while its
    /// config said otherwise. Run beside the other reconciles, on every key and
    /// every frame, so "what is configured" and "what is drawn" cannot differ
    /// by a frame.
    fn reconcile_grids(&mut self) {
        for pane in self.all_panes() {
            let (kind, _) = self.pane_config(pane);
            if super::super::widget::kind::takes_a_feed(&kind) {
                let _ = self.grid_for(pane);
            }
        }
    }

    /// Drop per-pane state belonging to panes that are gone.
    ///
    /// **A map keyed by pane id must be pruned with the panes.** Ids come from
    /// a monotonic counter and are never reused, so every closed pane left an
    /// entry in `pane_scroll`, `col_undo` and `grids` that
    /// nothing would ever look at again and nothing would ever remove. In a
    /// process this codebase says runs for weeks, opening and closing panes is
    /// ordinary work, and `col_undo` leaks up to `COL_UNDO_CAP` column orders
    /// per pane on top of it.
    ///
    /// `configs` had this rule and the four that came after it did not — which
    /// is the shape of the mistake rather than any one of them being careless.
    /// They are pruned together HERE so there is one place to add the next one,
    /// and `every_per_pane_map_is_pruned_when_its_pane_closes` fails if a map is
    /// added and forgotten.
    fn reconcile_pane_state(&mut self) {
        let live = self.all_panes();
        let keep = |id: &u64| live.contains(id);
        self.pane_scroll.retain(|id, _| keep(id));
        self.col_undo.retain(|id, _| keep(id));
        self.grids.retain(|id, _| keep(id));
    }

    /// Bring [`App::configs`] back in line with the tree: **a state for every
    /// config pane, and no state for anything else.**
    ///
    /// The generalisation of a guard that used to sit in `render` and clear the
    /// single slot when its pane was gone. That guard existed because state
    /// outliving its pane is an [`Owner::Form`] holding the keyboard with
    /// nothing on screen — a console the operator can only leave with Ctrl-C.
    /// One slot needed one guard; a map keyed by pane needs this, or every
    /// closed editor leaks an entry that the next pane to reuse the id would
    /// inherit.
    ///
    /// It CREATES too, which is the half the slot could not have. A config pane
    /// may arrive by any route that puts a widget in the tree — the picker,
    /// `$mod-d`, a layout file loaded from disk, a workspace coming back — and
    /// only one of those went through the `config` action. Every other route
    /// used to produce a pane with no state, which drew a default and answered
    /// no keys. Created lazily HERE rather than at each of those call sites, so
    /// a route added later cannot forget.
    ///
    /// A pane created here targets ITSELF, which is the only honest answer when
    /// nothing said otherwise: the alternative is an editor pointed at whatever
    /// pane happened to be focused when a layout file was read. `$mod-c` knows
    /// better and inserts its own entry with the pane it was opened on.
    fn reconcile_configs(&mut self) {
        // The opening list, refreshed with the registry. Only when it would
        // CHANGE, so the operator's highlight survives a redraw.
        let menu = self.node_menu();
        for c in self.configs.values_mut() {
            if c.nodes.options != menu.options {
                let sel = c.nodes.sel.min(menu.options.len().saturating_sub(1));
                c.nodes = menu.clone();
                c.nodes.sel = sel;
            }
        }
        let panes = self.config_panes();
        self.configs.retain(|id, _| panes.contains(id));
        for id in panes {
            self.configs
                .entry(id)
                .or_insert_with(|| ConfigEdit::new(id, id));
        }
    }

    /// Every registered node, as the config pane's opening list.
    ///
    /// Read from the registry rather than from the bus, deliberately: an
    /// operator configuring a node that is registered but not running is doing
    /// something ordinary, and a picker that only offered live feeds would hide
    /// exactly the node they most need to fix.
    fn node_menu(&self) -> super::super::paint::ui::Menu {
        let mut names = Vec::new();
        let mut details = Vec::new();
        for (name, entry) in super::super::super::node::registry::all() {
            match entry {
                Ok(e) => {
                    details.push(format!(
                        "{} · {}",
                        e.kind,
                        if e.enabled { "enabled" } else { "disabled" }
                    ));
                    names.push(name);
                }
                // A node whose FILE will not parse is still offered, marked —
                // it is the one an operator most needs to reach, and leaving it
                // out makes a broken registration look like a missing one.
                Err(_) => {
                    details.push("unreadable".to_string());
                    names.push(name);
                }
            }
        }
        super::super::paint::ui::Menu::new(names, details)
    }

    /// The topic picker, but only if it belongs to the FOCUSED pane.
    fn topic_pick_here(&self) -> Option<&super::super::paint::ui::Menu> {
        let id = self.focused_pane().map(Tile::id)?;
        self.topic_pick
            .as_ref()
            .filter(|(p, _)| *p == id)
            .map(|(_, m)| m)
    }

    /// Offer the running feeds to a table pane that is not drawing one.
    ///
    /// **Whenever there is something to offer**, which is the fix for a
    /// dead-end: it used to open only from [`feed::Bound::Ambiguous`], so a pane
    /// whose stored `topic` named a node that is no longer running — a renamed
    /// script, a service disabled, a typo — drew "no such topic" and answered
    /// nothing. The one state where the operator most needs to re-point a pane
    /// was the one state that offered no way to, and the config editor was the
    /// only way back.
    ///
    /// Still refused when there is genuinely no choice: a pane already drawing a
    /// feed has chosen (and `Enter` there is the row menu), and an empty bus has
    /// nothing to list. Returns whether it opened, so `table_key` can let the
    /// key fall through when it did not.
    fn open_topic_pick(&mut self, pane: u64) -> bool {
        use super::super::widget::feed;
        let (_, config) = self.pane_config(pane);
        let names: Vec<String> = {
            let Ok(bus) = self.bus.lock() else {
                return false;
            };
            match feed::bind(&bus, &config) {
                feed::Bound::Ambiguous(names) => names,
                // The pane asked for a topic that is not there. Everything that
                // IS there is the answer to that.
                feed::Bound::Missing(_) => bus.topics().map(|(t, _)| t.clone()).collect(),
                _ => return false,
            }
        };
        if names.is_empty() {
            return false;
        }
        self.topic_pick = Some((pane, super::super::paint::ui::Menu::new(names, Vec::new())));
        true
    }

    /// Drop a picker whose pane is no longer focused, for the reason
    /// `reconcile_row_menu` gives: open, owns-input and drawn must agree.
    fn reconcile_topic_pick(&mut self) {
        let focused = self.focused_pane().map(Tile::id);
        if self
            .topic_pick
            .as_ref()
            .is_some_and(|(p, _)| Some(*p) != focused)
        {
            self.topic_pick = None;
            self.dirty = true;
        }
    }

    /// Drop a row menu whose pane is no longer the focused one.
    ///
    /// **Open, owns-input and drawn must agree.** `row_menu_here` already
    /// refuses to give the keyboard to a menu on an unfocused pane, so without
    /// this the menu stayed on screen taking no keys — a list the operator can
    /// see, cannot drive, and has no way to dismiss because `Esc` never reaches
    /// it. That is the state the config editor's single slot used to reach with
    /// two config panes, and it is why this reconciles centrally rather than at
    /// each of the three places focus can move.
    fn reconcile_row_menu(&mut self) {
        let focused = self.focused_pane().map(Tile::id);
        if self
            .row_menu
            .as_ref()
            .is_some_and(|m| Some(m.pane) != focused)
        {
            self.row_menu = None;
            self.dirty = true;
        }
    }

    /// A node's declared params, and the answers stored for it.
    ///
    /// The manifest comes from the BUS — it is what the running node said about
    /// itself — and the answers from the database, which is where the generated
    /// form writes them. A node that is registered but not running has no
    /// manifest yet, and an empty list is the honest answer: the console cannot
    /// know what it takes until it says so.
    fn node_settings(
        &self,
        config: &serde_json::Value,
    ) -> (
        Vec<crate::node::schema::ParamSpec>,
        serde_json::Map<String, serde_json::Value>,
    ) {
        let Some(node) = super::super::widget::feed::node_of(config) else {
            return (Vec::new(), Default::default());
        };
        let params = self
            .bus
            .lock()
            .ok()
            .and_then(|b| {
                let prefix = format!("{node}.");
                b.topics()
                    .find(|(t, _)| t.starts_with(&prefix))
                    .map(|(_, t)| t.schema.params.clone())
            })
            .unwrap_or_default();
        let values = super::super::widget::store::Store::open(&crate::client::paths::config_dir())
            .ok()
            .and_then(|s| s.node_config(&node).ok().flatten())
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();
        (params, values)
    }

    /// Offer the visualizations this pane's node supports.
    fn open_view_picker(&mut self) {
        use super::super::widget::config::Pick;
        let Some(target) = self.config_target() else {
            return;
        };
        let (_, config) = self.pane_config(target);
        let Some(node) = super::super::widget::feed::node_of(&config) else {
            self.say("choose a node first", Severity::Info);
            return;
        };
        let views: Vec<(String, String)> = self
            .bus
            .lock()
            .ok()
            .and_then(|b| {
                let prefix = format!("{node}.");
                b.topics()
                    .find(|(t, _)| t.starts_with(&prefix))
                    .map(|(_, t)| t.schema.views())
            })
            .unwrap_or_default()
            .into_iter()
            // MARKED, not hidden. What the node supports and what this build can
            // draw are different facts, and an operator choosing between them
            // deserves both — a list silently missing five entries reads as a
            // node that supports one view.
            .map(|v| {
                (
                    v.as_str().to_string(),
                    if v.is_drawn() {
                        String::new()
                    } else {
                        "not drawn yet".into()
                    },
                )
            })
            .collect();
        if views.is_empty() {
            self.say(
                format!("{node} has not declared a schema yet"),
                Severity::Info,
            );
            return;
        }
        if let Some(c) = self.focused_config_mut() {
            c.picker.options = views.iter().map(|(n, _)| n.clone()).collect();
            c.picker.details = views.iter().map(|(_, d)| d.clone()).collect();
            c.picker.what = Pick::View;
            c.picker.open = true;
            c.picker.sel = 0;
            c.picker.top = 0;
        }
        self.dirty = true;
    }

    /// Is a param being typed into?
    fn config_editing_param(&self) -> bool {
        self.focused_config().is_some_and(|c| c.editing.is_some())
    }

    /// One key, with a param field open.
    ///
    /// `Enter` commits and SAVES; `Esc` abandons what was typed and leaves the
    /// stored answer alone. Anything else goes to the field.
    fn param_edit_key(&mut self, k: &KeyEvent) -> bool {
        use crossterm::event::KeyCode as K;
        match k.code {
            K::Esc => {
                if let Some(c) = self.focused_config_mut() {
                    c.editing = None;
                }
                self.dirty = true;
                true
            }
            K::Enter => {
                let taken = self.focused_config_mut().and_then(|c| c.editing.take());
                if let Some((_, field)) = taken {
                    self.save_param(&field);
                }
                self.dirty = true;
                true
            }
            _ => {
                if let Some(c) = self.focused_config_mut() {
                    if let Some((_, field)) = c.editing.as_mut() {
                        field.handle_key(k);
                    }
                }
                self.dirty = true;
                true
            }
        }
    }

    /// Open the field for the param under the cursor.
    fn edit_param(&mut self) -> bool {
        let Some(target) = self.config_target() else {
            return false;
        };
        let (_, config) = self.pane_config(target);
        let (params, values) = self.node_settings(&config);
        let row = self.focused_config().map_or(0, |c| c.row);
        let Some(spec) = params.get(row) else {
            return false;
        };
        // Pre-filled with what it is RUNNING with — the stored answer, else the
        // declared default. A field that opened empty would invite an operator
        // to retype a value that was already right, or to commit a blank.
        let mut spec = spec.clone();
        if let Some(v) = values.get(&spec.id) {
            spec.default = Some(v.clone());
        }
        let field = super::super::widget::form::Field::new(&spec);
        if let Some(c) = self.focused_config_mut() {
            c.editing = Some((row, field));
        }
        self.dirty = true;
        true
    }

    /// Write one answer to the database, and tell a running node about it.
    ///
    /// **Saved and DELIVERED.** The manager sends a node its config when it
    /// starts, so a value stored while the node is already running would not
    /// reach it until a restart — and an operator who set a rate and saw
    /// nothing change would reasonably conclude the form does not work. What
    /// each half did is reported, because "stored" and "stored and applied" are
    /// different facts.
    fn save_param(&mut self, field: &super::super::widget::form::Field) {
        let Some(target) = self.config_target() else {
            return;
        };
        let (_, config) = self.pane_config(target);
        let Some(node) = super::super::widget::feed::node_of(&config) else {
            return;
        };
        let (_, mut values) = self.node_settings(&config);
        let id = field.spec.id.clone();
        // A field cleared to nothing REMOVES the answer rather than storing an
        // empty one, so the manifest's default applies again. Storing `""`
        // would overwrite a default with nothing, which is not what clearing a
        // box means.
        if field.is_blank() {
            values.remove(&id);
        } else {
            values.insert(id.clone(), field.value());
        }
        let stored = super::super::widget::store::Store::open(&crate::client::paths::config_dir())
            .and_then(|s| s.save_node_config(&node, &serde_json::Value::Object(values.clone())));
        if let Err(e) = stored {
            self.say(format!("could not save: {e}"), Severity::Error);
            return;
        }
        let line = serde_json::json!({
            "id": format!("config-{id}"),
            "event": "config.set",
            "data": values,
        });
        match self.node_inboxes.send(&node, &line) {
            Ok(()) => self.say(format!("{id} saved and sent to {node}"), Severity::Ok),
            // Not an error: a node that is not running will be started with it.
            Err(_) => self.say(
                format!("{id} saved — {node} gets it when it next starts"),
                Severity::Ok,
            ),
        }
    }

    /// Is the focused editor still on its opening question?
    ///
    /// One answer, read by the key path and the draw path, so what the keys
    /// drive and what is on screen cannot disagree.
    fn config_pick_node(&self) -> bool {
        let Some(target) = self.config_target() else {
            return false;
        };
        let (kind, config) = self.pane_config(target);
        super::super::widget::kind::takes_a_feed(&kind)
            && super::super::widget::feed::node_of(&config).is_none()
    }

    /// The row menu, but only if it belongs to the FOCUSED pane.
    ///
    /// The read side of the same per-pane rule the config editors follow: input
    /// ownership resolves through here rather than through a slot that answers
    /// for whichever pane last opened one.
    fn row_menu_here(&self) -> Option<&super::super::widget::rowmenu::RowMenu> {
        let id = self.focused_pane().map(Tile::id)?;
        self.row_menu.as_ref().filter(|m| m.pane == id)
    }

    /// Which row a pane's cursor is on, clamped to what it currently draws.
    ///
    /// CLAMPED where it is READ. A feed that shrinks under a stored index is
    /// how the marker ends up on one row while the menu acts on another — the
    /// same rule, and the same reason, as the config editor's row cursor.
    /// Which row a pane's cursor is on, from the VIEW that owns it.
    ///
    /// One accessor, so nothing reads a second cursor. `pane_cursor` used to be
    /// that second one and is gone: the grid knows which rows a filter is
    /// hiding, and a cursor kept beside it would select rows the operator
    /// cannot see the moment a filter is up.
    pub(crate) fn row_cursor(&self, pane: u64) -> usize {
        let Some((columns, rows)) = self.grid_input(pane) else {
            return 0;
        };
        self.grids
            .get(&pane)
            .map(|(_, g)| g.cursor_at(&columns, &rows))
            .unwrap_or(0)
    }

    /// The editor in the FOCUSED pane, if the focused pane is one.
    ///
    /// The read side of the per-pane rule: input ownership, the cursor, the
    /// target and every edit resolve through here rather than through a slot
    /// that answered for whichever editor last wrote to it. With several config
    /// panes placed, the slot meant the keys reached one editor while the
    /// operator was looking at another — and nothing on screen said which.
    fn focused_config(&self) -> Option<&ConfigEdit> {
        let id = self.focused_pane().map(Tile::id)?;
        self.configs.get(&id)
    }

    /// The write side of [`focused_config`](Self::focused_config).
    ///
    /// Deliberately does NOT create: a pane that is not a config pane must not
    /// grow editor state just because a key arrived while it was focused.
    /// Creation is [`reconcile_configs`](Self::reconcile_configs)' job alone, so
    /// there is one answer to "which panes have state" instead of two.
    fn focused_config_mut(&mut self) -> Option<&mut ConfigEdit> {
        let id = self.focused_pane().map(Tile::id)?;
        self.configs.get_mut(&id)
    }

    /// The pane the focused config editor is editing: **the one it was opened
    /// on**.
    ///
    /// Captured when the editor opens and fixed for its lifetime. It briefly
    /// followed the FOCUS instead — a roving inspector — which meant the panel
    /// changed subject underneath whatever the operator was part-way through.
    /// Configuring a pane is a job you finish, not a view you sweep, and nothing
    /// else in the console changes what it acts on without being told to.
    ///
    /// Read off the FOCUSED editor, because with several config panes placed
    /// there is no such thing as "the" target — each pane carries its own, and a
    /// single answer would have `d` delete a row out of a list the operator is
    /// not looking at.
    ///
    /// `None` when the focused pane is not a config pane. The TARGET going away
    /// while an editor is open is handled where it is drawn, by falling back to
    /// the editor's own pane.
    fn config_target(&self) -> Option<u64> {
        self.focused_config().map(|c| c.target)
    }

    /// Every action the focused pane knows about, and whether it is switched on.
    ///
    /// Derived THROUGH the grid rather than read off the config here: the merged
    /// set is this pane's own actions overlaid on `actions.toml`, and a second
    /// implementation of that merge is how the editor comes to list a different
    /// set from the menu it is configuring.
    fn pane_actions(&self, id: u64) -> Vec<(super::super::widget::action::Action, bool)> {
        let (_, config) = self.pane_config(id);
        let map: std::collections::BTreeMap<String, serde_json::Value> = config
            .as_object()
            .map(|o| o.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
            .unwrap_or_default();
        let mut g = super::super::widget::grid::Grid::from_config(&map);
        g.set_default_actions(&self.default_actions);
        g.all_actions()
    }

    /// Which row the config editor's cursor is on, as the list it is in and its
    /// index within that list.
    ///
    /// CLAMPED here, where it is read, rather than fixed up wherever the config
    /// changes. Deleting the last rule shortens the list under the cursor, and
    /// an index that outlives its row is how the marker ends up on one record
    /// while `d` deletes another.
    fn config_selection(&self) -> Option<(super::super::widget::grid::EditSection, usize)> {
        let pane = self.focused_pane().map(Tile::id)?;
        self.config_selection_of(pane)
    }

    /// [`config_selection`](Self::config_selection) for ANY config pane, not
    /// only the focused one.
    ///
    /// Split out because the painter draws every config pane and each shows its
    /// own cursor. Drawn from one selection they all marked the focused pane's
    /// row — the marker sitting on a row of a list that editor was not even
    /// showing, which is how the wrong record gets deleted by an operator who
    /// trusted the marker.
    fn config_selection_of(
        &self,
        pane: u64,
    ) -> Option<(super::super::widget::grid::EditSection, usize)> {
        let c = self.configs.get(&pane)?;
        let id = c.target;
        let (_, config) = self.pane_config(id);
        let rows = super::super::widget::config::rows(c.tab, &config, &self.pane_actions(id));
        rows.get(c.row.min(rows.len().checked_sub(1)?)).copied()
    }

    /// One key at the pane config editor. **`true` when the editor took it.**
    ///
    /// The return value is the point. This was the `Owner::Form` arm's body,
    /// inline in `handle_key_inner`, ending in `_ => {}` — so from the outside
    /// the editor swallowed every key and answered no question about any of
    /// them. That is what let [`config::KEYMAP`] publish `F5`, `e`, `^E`, `E`
    /// and `+ -` for years after the query box those keys belonged to was
    /// deleted: there was nothing to ask.
    ///
    /// Now the caller returns on `true` (so a key the editor answered is not
    /// also acted on by the keymap beneath it) and the class test in this
    /// module's tests presses every published label and requires `true`.
    /// Publishing a key without an arm here fails the build.
    ///
    /// [`config::KEYMAP`]: super::super::widget::config::KEYMAP
    fn form_key(&mut self, k: &KeyEvent) -> bool {
        use super::super::widget::config::{Side, Tab};
        use crossterm::event::KeyCode as K;
        // BARE KEYS ONLY — which the arms below have always claimed to mean and
        // never checked. Each of them matched on the CODE alone, so `Ctrl-d`
        // deleted a row and `Alt-d` (add a widget) did too, and every window
        // chord the operator's mod key spells with a letter this editor uses
        // was swallowed by the editor instead. SHIFT is not a modifier here: it
        // is how an uppercase tab mnemonic arrives.
        const CLAIMED_BY_THE_WINDOW_LAYER: crossterm::event::KeyModifiers =
            crossterm::event::KeyModifiers::CONTROL
                .union(crossterm::event::KeyModifiers::ALT)
                .union(crossterm::event::KeyModifiers::SUPER);
        if k.modifiers.intersects(CLAIMED_BY_THE_WINDOW_LAYER) {
            return false;
        }
        let close = k.code == K::Esc;
        // No editor state means no editor: the key is not this surface's.
        if self.focused_config_mut().is_none() {
            return false;
        }
        // **THE OPENING QUESTION OWNS THE KEYS.** While a pane has no node
        // there is exactly one thing to do, so every key drives that list and
        // none reaches tabs that are not on screen.
        if self.config_pick_node() {
            use super::super::paint::ui::Picked;
            let Some(c) = self.focused_config_mut() else {
                return false;
            };
            let picked = match c.nodes.handle(k.code) {
                Picked::Chosen(i) => c.nodes.options.get(i).cloned(),
                // Esc leaves the editor entirely: there is no level to step
                // back to, and an Esc that did nothing here would be the one
                // key an operator tries when they change their mind.
                Picked::Cancelled => {
                    self.do_action("config", None);
                    return true;
                }
                Picked::Moved | Picked::Ignored => None,
            };
            if let Some(node) = picked {
                self.set_config_key("node", serde_json::Value::String(node));
            }
            self.dirty = true;
            return true;
        }
        // **A PARAM BEING EDITED OWNS THE KEYS.** Everything else on this
        // screen is navigation, and a tab mnemonic firing out of a half-typed
        // value is the class `no_shortcut_fires_while_anything_owns_the_keyboard`
        // exists to catch.
        if self.config_editing_param() {
            return self.param_edit_key(k);
        }
        let c = self.focused_config_mut().expect("just checked");
        let consumed = match k.code {
            // Closing goes through the `config` ACTION, which closes
            // the editor's PANE. Dropping the state here instead left
            // the pane behind — an empty config widget nothing owned,
            // and the exact bug that having two ways to dismiss it
            // caused when it was an overlay.
            _ if close => {
                self.do_action("config", None);
                true
            }
            K::Left => {
                c.side = Side::Rail;
                true
            }
            K::Right => {
                c.side = Side::Body;
                true
            }
            // On the RAIL the arrows walk the tabs; in the BODY they
            // walk the tab's ROWS. One pair of keys, two meanings
            // decided by which side has the keyboard — which is why the
            // side is drawn rather than merely tracked.
            K::Down if c.side == Side::Rail => {
                c.tab = c.tab.cycle(1);
                true
            }
            K::Up if c.side == Side::Rail => {
                c.tab = c.tab.cycle(-1);
                true
            }
            K::Down => {
                self.move_config_row(1);
                true
            }
            K::Up => {
                self.move_config_row(-1);
                true
            }
            // `j`/`k` move the body cursor FROM EITHER SIDE, which is what the
            // KEYMAP tab has always said they do and what the tab mnemonics are
            // chosen around — KEYMAP is reached by `M` and not `K` precisely
            // because `k` is this. The arms went missing with the old data
            // layer and nothing noticed, because the list that promised them
            // was prose.
            K::Char('j') => {
                self.move_config_row(1);
                true
            }
            K::Char('k') => {
                self.move_config_row(-1);
                true
            }
            K::PageDown => {
                self.move_config_row(10);
                true
            }
            K::PageUp => {
                self.move_config_row(-10);
                true
            }
            // SPACE switches the selected row on or off, and `d`
            // deletes it — the same two gestures, on the same lists,
            // that the grid's own edit mode spends them on. BARE keys,
            // which the editor may claim: a modified chord is a
            // window-manager shortcut and passes through.
            K::Char(' ') => {
                self.edit_config_row(ConfigOp::Toggle);
                true
            }
            K::Char('d') => {
                self.edit_config_row(ConfigOp::Delete);
                true
            }
            // An UPPERCASE mnemonic jumps to a tab, the same rule the
            // help page follows. Lowercase cannot: see above.
            //
            // Through [`Tab::from_key`], which is what the RAIL lights
            // and therefore the only correct answer to "which tab does
            // this letter mean". This matched the label's first letter
            // instead — a second, silent mnemonic table that disagreed
            // with the drawn one: `C` matched nothing at all, and `A`
            // found ALERTS first, so a`C`tions was unreachable by the
            // very letter the rail underlines. `M` for KEYMAP likewise.
            //
            // An uppercase letter that names NO tab is not consumed. It used to
            // be — the arm matched every uppercase char and then did nothing
            // with the ones `from_key` refused — which is a handler reporting
            // that it answers keys it does not answer, and would have let this
            // table publish any capital letter at all.
            K::Char(ch) if ch.is_ascii_uppercase() && Tab::from_key(ch).is_some() => {
                self.config_set_tab(Tab::from_key(ch).expect("just matched"));
                true
            }
            // The refresh interval, as a spinner — which is how a terminal
            // spells a number field with no room for a text cursor. The
            // interval field's own doc has always said `+`/`-` step it and
            // nothing did: it was drawn as a live control, answered no key,
            // and the click that was supposed to be its other half was never
            // routed either.
            K::Char('+') => {
                self.config_step_interval(1);
                true
            }
            K::Char('-') => {
                self.config_step_interval(-1);
                true
            }
            // `v` on SOURCE drops the VISUALIZATION list down.
            //
            // What is OFFERED is the node's own answer: `Schema::views` derives
            // it from the declared shape, so a feed of text is not offered a
            // gauge. A fixed `table/bar/line` menu would be.
            K::Char('v') if c.tab == Tab::Source => {
                self.open_view_picker();
                true
            }
            // Enter on PARAMS opens the field for the row under the cursor.
            K::Enter if c.tab == Tab::Params => {
                self.edit_param();
                true
            }
            // Enter on the SOURCE tab drops the node list down.
            K::Enter if c.tab == Tab::Source => {
                self.config_open_source_picker();
                true
            }
            _ => false,
        };
        self.dirty = true;
        consumed
    }

    /// Show `tab` in the focused config editor.
    ///
    /// **The verb behind both the uppercase mnemonic and a click on the rail.**
    /// One body, so the two cannot drift — which is the failure this crate keeps
    /// producing, and the reason the mnemonic once matched a label's first
    /// letter while the rail underlined something else.
    fn config_set_tab(&mut self, tab: super::super::widget::config::Tab) {
        let Some(c) = self.focused_config_mut() else {
            return;
        };
        c.tab = tab;
        // A different tab is a different list, so a row index into the old one
        // means nothing.
        c.scroll = 0;
        c.row = 0;
        c.follow = true;
        self.dirty = true;
    }

    /// Drop the SOURCE tab's node list down.
    ///
    /// The verb behind `Enter` on SOURCE and behind a click on the caret. A
    /// caret that says "this opens" and does not open when clicked is a control
    /// that lies — which is verbatim what `Hits::dropdown` exists to prevent,
    /// and what it could not prevent while nothing read it.
    fn config_open_source_picker(&mut self) {
        let mut options = Vec::new();
        let mut details = Vec::new();
        for (name, entry) in super::super::super::node::registry::all() {
            if let Ok(e) = entry {
                details.push(format!(
                    "{} · {}",
                    e.kind,
                    if e.enabled { "enabled" } else { "disabled" }
                ));
                options.push(name);
            }
        }
        let empty = options.is_empty();
        if let Some(c) = self.focused_config_mut() {
            c.picker.options = options;
            c.picker.details = details;
            if !empty {
                c.picker.open = true;
                c.picker.sel = 0;
                c.picker.top = 0;
            }
        }
        if empty {
            self.say(
                "no nodes registered — `quantui service add <script>`",
                Severity::Warn,
            );
        }
        self.dirty = true;
    }

    /// Commit choice `i` from the open source dropdown and shut the list.
    ///
    /// The verb behind `Enter` in the list and behind a click on one of its
    /// rows. Clicking a choice is how a dropdown is used; without a caller for
    /// `Hits::options` the list opened, drew, and could only be answered with
    /// the keyboard.
    ///
    /// An index past the end shuts the list and writes nothing, rather than
    /// panicking on a stale hit map — the options can change between the frame
    /// a click was aimed at and the frame it arrives in.
    fn config_pick_option(&mut self, i: usize, what: super::super::widget::config::Pick) {
        let Some(c) = self.focused_config_mut() else {
            return;
        };
        let picked = c.picker.options.get(i).cloned();
        c.picker.open = false;
        if let Some(v) = picked {
            // WHICH KEY depends on what the list was choosing. One picker
            // serves both, and a dropdown that could not say which it was would
            // write a node name into `view` the first time the tab changed
            // under an open list.
            let key = match what {
                super::super::widget::config::Pick::Source => "node",
                super::super::widget::config::Pick::View => "view",
            };
            self.set_config_key(key, serde_json::Value::String(v));
        }
        self.dirty = true;
    }

    /// Step the target's refresh interval one rung, up or down.
    ///
    /// The verb behind `+`/`-` and behind a click on the interval field. The
    /// field is drawn as a live control and documents both halves; neither
    /// existed, so it was a number nothing could change.
    ///
    /// Through [`super::super::widget::config::step_interval`], which clamps at
    /// the ends rather than wrapping — a spinner that ran from `1h` back to `1s`
    /// would turn one press too many into the fastest possible poll.
    fn config_step_interval(&mut self, delta: i32) {
        use super::super::widget::config;
        let Some(id) = self.config_target() else {
            return;
        };
        let (_, cfg) = self.pane_config(id);
        let next = config::step_interval(config::interval_in(&cfg), delta);
        self.set_config_key("refresh", serde_json::Value::String(next.to_string()));
    }

    /// Act on one of the config editor's buttons.
    ///
    /// SAVE goes through [`Self::save_layout_now`] — the very same verb `:write`
    /// runs, so the button honours read-only mode and reports through the status
    /// bar exactly as the command does, rather than being a second way to write
    /// the layout that could disagree with the first.
    fn config_button(&mut self, which: super::super::widget::config::Btn) {
        use super::super::widget::config::Btn;
        match which {
            Btn::Save => self.save_layout_now(),
            Btn::Interval => self.config_step_interval(1),
            // **There is no QUERY to run.** Not, any longer, because the node
            // layer is inert: `node::Manager` spawns nodes and their points
            // reach panes. What is missing is narrower and this now says which
            // — this pane's `View` is built with `query: None` and
            // `activity: &[]` hardcoded, so there is no query for a runtime to
            // be given. The old wording ("the node layer does not execute")
            // described a state that has passed, and would have sent an
            // operator looking for the wrong thing.
            //
            // Saying so at all is the point: a button that silently does
            // nothing is the same lie as a caret that will not open, and the
            // operator has no other way to tell the two apart.
            Btn::Run => self.say(
                "nothing to run — this pane has no query, only a source",
                Severity::Warn,
            ),
        }
        self.dirty = true;
    }

    /// What the focused pane is drawing, if it is a table bound to a feed.
    ///
    /// Returns the topic name and its rows, so the cursor, the menu and the
    /// renderer all agree about what row `n` IS. Derived rather than cached
    /// because the feed moves under it: a cached row list is a cursor pointing
    /// at a row that has gone.
    #[allow(clippy::type_complexity)]
    fn focused_feed(&self) -> Option<(String, Vec<String>, Vec<super::super::paint::row::Row>)> {
        use super::super::widget::feed;
        let pane = self.focused_pane().map(Tile::id)?;
        let (kind, config) = self.pane_config(pane);
        if !super::super::widget::kind::takes_a_feed(&kind) {
            return None;
        }
        let bus = self.bus.lock().ok()?;
        let name = feed::bind(&bus, &config).topic()?.to_string();
        let topic = bus.topic(&name)?;
        let cols = feed::columns(topic, &config);
        Some((name, cols.clone(), feed::rows(topic, &cols)))
    }

    /// One bare key at PANE level, for a pane that draws feeds. `true` if taken.
    ///
    /// **Binding a feed is a PANE concern, not a widget one.** An operator
    /// cannot step into a pane that has no feed — there are no levels in there
    /// to enter — so the key that attaches one has to work from the resting
    /// level, which is where the pane's own message tells them to press it.
    ///
    /// Everything else a table answers is behind `i`. This is the one exception
    /// and it exists because of that ordering, not in spite of it.
    fn pane_key(&mut self, k: &KeyEvent) -> bool {
        use crossterm::event::KeyCode as K;
        use crossterm::event::KeyModifiers as M;
        if k.modifiers.intersects(M::ALT | M::CONTROL | M::SUPER) || k.code != K::Enter {
            return false;
        }
        let Some(pane) = self.focused_pane().map(Tile::id) else {
            return false;
        };
        let (kind, _) = self.pane_config(pane);
        if !super::super::widget::kind::takes_a_feed(&kind) {
            return false;
        }
        // Only when it is NOT already drawing one: a bound pane's `Enter`
        // belongs to the widget, reached with `i`.
        if self.focused_feed().is_some() {
            return false;
        }
        self.open_topic_pick(pane)
    }

    /// How many column arrangements one pane may remember.
    ///
    /// Bounded because this process runs for weeks. Deep enough that `u` walks
    /// back through a session's worth of rearranging, not so deep that a pane
    /// keeps every state it has ever been in.
    const COL_UNDO_CAP: usize = 64;

    /// Write a new column order, remembering the one it replaces.
    ///
    /// **Every column operation goes through here**, which is what makes `u`
    /// work for all of them rather than for the ones somebody remembered to
    /// wire. Persisted through `set_leaf_config`, the single write path for a
    /// pane's config, so an arrangement survives a restart.
    fn set_columns(&mut self, pane: u64, was: Vec<String>, now: Vec<String>) {
        if was == now {
            return;
        }
        let stack = self.col_undo.entry(pane).or_default();
        stack.push(was);
        if stack.len() > Self::COL_UNDO_CAP {
            stack.remove(0);
        }
        self.set_leaf_config(pane, &serde_json::json!({ "columns": now.to_vec() }));
    }

    /// Move the row cursor by `by`, clamped. `isize::MIN`/`MAX` are first/last.
    ///
    /// Clamped where it is APPLIED and again where it is read, because the feed
    /// moves underneath it: a cursor stored against three rows and read against
    /// one is how a menu opens on a row the operator never selected.
    fn move_row(&mut self, by: isize) {
        let Some(pane) = self.focused_pane().map(Tile::id) else {
            return;
        };
        let Some((columns, rows)) = self.grid_input(pane) else {
            return;
        };
        // THE GRID'S cursor, not a second one beside it. It is the thing that
        // knows which rows a filter is hiding, and a cursor that did not would
        // select rows the operator cannot see.
        let g = self.grid_for(pane);
        match by {
            isize::MIN => g.cursor_to_end(false, &columns, &rows),
            isize::MAX => g.cursor_to_end(true, &columns, &rows),
            _ => g.move_cursor(by, &columns, &rows),
        }
        self.dirty = true;
    }

    /// Move the row cursor by `by` PAGES — the pane's own height, per page.
    fn move_page(&mut self, by: isize) {
        let Some(pane) = self.focused_pane().map(Tile::id) else {
            return;
        };
        let Some((columns, rows)) = self.grid_input(pane) else {
            return;
        };
        let g = self.grid_for(pane);
        // THE GRID'S idea of a page, not a constant here. It is the widget that
        // knows how many rows its pane draws, and a page that did not match the
        // screenful in front of the operator is not a page.
        let step = g.page() as isize;
        g.move_cursor(by.saturating_mul(step), &columns, &rows);
        self.dirty = true;
    }

    /// A pane's table, as the grid's two inputs.
    #[allow(clippy::type_complexity)]
    fn grid_input(
        &self,
        pane: u64,
    ) -> Option<(
        Vec<super::super::widget::grid::Column>,
        Vec<super::super::widget::grid::GridRow>,
    )> {
        use super::super::widget::feed;
        let (kind, config) = self.pane_config(pane);
        if !super::super::widget::kind::takes_a_feed(&kind) {
            return None;
        }
        let bus = self.bus.lock().ok()?;
        let name = feed::bind(&bus, &config).topic()?.to_string();
        let topic = bus.topic(&name)?;
        let cols = feed::columns(topic, &config);
        Some(feed::table(topic, &cols))
    }

    /// Move the column cursor by `by`, clamped.
    fn move_col(&mut self, by: isize) {
        let Some(pane) = self.focused_pane().map(Tile::id) else {
            return;
        };
        let Some((columns, rows)) = self.grid_input(pane) else {
            return;
        };
        // THE GRID'S column cursor, not a second one beside it — and moving it
        // marks the column, which is what draws the selection down the grid.
        self.grid_for(pane).move_col(by, &columns, &rows);
        self.dirty = true;
    }

    /// Enter or leave a visual row range.
    fn toggle_visual(&mut self) {
        let Some(pane) = self.focused_pane().map(Tile::id) else {
            return;
        };
        let Some((columns, rows)) = self.grid_input(pane) else {
            return;
        };
        let on = {
            let g = self.grid_for(pane);
            g.toggle_visual(&columns, &rows);
            g.is_visual()
        };
        self.say(if on { "visual" } else { "visual off" }, Severity::Info);
        self.dirty = true;
    }

    /// Open the action menu on the row the cursor is on.
    fn open_row_actions(&mut self) {
        let Some(pane) = self.focused_pane().map(Tile::id) else {
            return;
        };
        let Some((columns, rows)) = self.grid_input(pane) else {
            return;
        };
        // THE ROW THE GRID HAS THE CURSOR ON, from its FILTERED view — acting
        // on a row a filter is hiding is the bug a second cursor would cause.
        let g = self.grid_for(pane);
        let marked = g.marked();
        let Some(key) = g.selected_key(&columns, &rows) else {
            // WHICH of the three reasons it is. A grid marks one axis at a
            // time, so with a column marked there is no selected row to act on
            // — and "no rows to act on" would be a lie about a table full of
            // them, leaving the operator pressing Enter at a list that never
            // opens with nothing on screen saying why.
            use super::super::widget::grid::Highlight;
            self.say(
                match marked {
                    Highlight::Col => "a column is marked — j marks a row",
                    Highlight::None => "nothing is marked — j marks a row",
                    Highlight::Row => "no rows to act on",
                },
                Severity::Warn,
            );
            return;
        };
        self.open_row_menu_for(pane, key);
    }

    /// One column operation, on the column under the cursor.
    fn column_op(&mut self, op: ColumnOp) {
        let Some(pane) = self.focused_pane().map(Tile::id) else {
            return;
        };
        let Some((_, cols, _)) = self.focused_feed() else {
            return;
        };
        let n = cols.len();
        if n == 0 {
            return;
        }
        // WHICH COLUMN, from the grid — the same answer the mark on screen is
        // drawn from, so what `dd` takes is what the operator can see is
        // selected.
        let Some((columns, _)) = self.grid_input(pane) else {
            return;
        };
        let selected = self.grid_for(pane).selected_column(&columns);
        let at = selected
            .as_deref()
            .and_then(|k| cols.iter().position(|c| c == k))
            .unwrap_or(0)
            .min(n.saturating_sub(1));

        match op {
            ColumnOp::Delete => {
                if n <= 1 {
                    // The LAST column is refused rather than deleted. An empty
                    // table is not a view of anything, and there would be
                    // nothing left to move the cursor to.
                    self.say("the last column stays", Severity::Warn);
                    return;
                }
                let mut now = cols.clone();
                let gone = now.remove(at);
                self.set_columns(pane, cols, now);
                // The mark follows: after `dd` it sits on the column that
                // slid into the gap.
                self.grid_for(pane).set_col(at.min(n - 2));
                self.say(format!("deleted {gone} — u to undo"), Severity::Ok);
            }
            ColumnOp::Yank => {
                self.yanked_col = cols.get(at).cloned();
                if let Some(c) = self.yanked_col.clone() {
                    self.say(format!("yanked {c} — p to paste"), Severity::Ok);
                }
            }
            ColumnOp::PasteAfter | ColumnOp::PasteBefore => {
                let Some(col) = self.yanked_col.clone() else {
                    self.say("nothing yanked", Severity::Warn);
                    return;
                };
                if !cols.contains(&col) {
                    self.say(format!("{col} is not a column here"), Severity::Warn);
                    return;
                }
                // MOVED, not copied: a table with one column twice has two
                // columns that cannot be told apart, and no way to say which
                // one to delete.
                let from = cols.iter().position(|c| *c == col).expect("just checked");
                let mut now: Vec<String> = cols.iter().filter(|c| **c != col).cloned().collect();
                // Where the cursor is AFTER the removal — taking `at` straight
                // would land one place too far right whenever the yanked column
                // was left of the cursor.
                let mut to = at.min(now.len());
                if from < at {
                    to = to.saturating_sub(1);
                }
                if op == ColumnOp::PasteAfter {
                    to = (to + 1).min(now.len());
                }
                now.insert(to, col.clone());
                self.set_columns(pane, cols, now);
                // The mark travels WITH the column that just moved.
                self.grid_for(pane).set_col(to);
                self.say(format!("moved {col}"), Severity::Ok);
            }
            ColumnOp::Undo => match self.col_undo.get_mut(&pane).and_then(Vec::pop) {
                Some(was) => {
                    // NOT through `set_columns`: an undo that pushed its own
                    // undo would make `u` alternate between two states forever
                    // instead of walking back.
                    let len = was.len();
                    self.set_leaf_config(pane, &serde_json::json!({ "columns": was }));
                    self.grid_for(pane).set_col(at.min(len.saturating_sub(1)));
                    self.say("undone", Severity::Ok);
                }
                None => self.say("nothing to undo", Severity::Warn),
            },
        }
        self.dirty = true;
    }

    /// Drop the action menu on the row the cursor is on.
    fn open_row_menu_for(&mut self, pane: u64, row_key: String) {
        use super::super::widget::rowmenu;
        // **ASK THE GRID.** It is the view over this table and it owns what can
        // be done to a row: the node's declared verbs, the console-wide ones,
        // merged by id, minus anything switched off in the ACTIONS tab. This
        // used to be re-derived here from the bus and the pane config, which is
        // why the tab could not see a node's actions and an operator could not
        // turn one off.
        let offers = self.grid_for(pane).row_offers();
        if offers.is_empty() {
            // Said rather than silent: an Enter that opens nothing reads as a
            // broken key, not as a row with nothing to do to it.
            self.say("no actions for this row", Severity::Warn);
            return;
        }
        self.row_menu = Some(rowmenu::RowMenu::open(pane, row_key, 0, offers));
    }

    /// Perform a chosen row action.
    ///
    /// **Through the middleware stack**, which is the console's one event seam:
    /// the same `Stack` a pane's own actions publish through, already carrying
    /// the JSONL `FileSink`. Adding a second way to emit an action event is how
    /// two of them come to disagree about what was emitted.
    ///
    /// The event carries the ROW it was chosen on and the params the form
    /// collected, so a consumer has everything without asking back.
    ///
    /// And DELIVERED down the node's own stdin when a node declared it —
    /// `task-manager.md` build step 8. Whether it arrived is reported either
    /// way: an action that silently did not land is exactly what a menu of verbs
    /// must never allow.
    fn run_row_action(&mut self, sub: super::super::widget::rowmenu::Submission) {
        let mut data = serde_json::Map::new();
        data.insert("row".into(), serde_json::Value::String(sub.row_key.clone()));
        if let Some(n) = &sub.node {
            data.insert("node".into(), serde_json::Value::String(n.clone()));
        }
        if !sub.params.is_empty() {
            data.insert(
                "params".into(),
                serde_json::Value::Object(sub.params.clone()),
            );
        }
        self.middleware
            .event(serde_json::json!({ "event": sub.event, "data": data.clone() }));

        // DELIVERED to the node that offered it, as one JSONL line carrying an
        // `id`. The id is what lets an error coming back be attached to this
        // action rather than floating in a log — `wire::Inbound`'s rule, and the
        // reason every inbound line has one.
        //
        // Only for an offer a NODE declared. An `actions.toml` entry belongs to
        // no process; publishing it is the whole of what it means.
        let delivery = sub.node.as_ref().map(|n| {
            let line = serde_json::json!({
                "id": format!("{}-{}", sub.action, sub.row_key),
                "event": sub.event,
                "data": data,
            });
            (n.clone(), self.node_inboxes.send(n, &line))
        });

        let shown = if sub.params.is_empty() {
            sub.action.clone()
        } else {
            let mut kv: Vec<String> = sub
                .params
                .iter()
                .map(|(k, v)| {
                    let v = v
                        .as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| v.to_string());
                    format!("{k}={v}")
                })
                .collect();
            kv.sort();
            format!("{} {}", sub.action, kv.join(" "))
        };
        match delivery {
            // A refusal is LOUD. An action that silently did not arrive is the
            // failure this menu exists to avoid: the operator saw a verb, chose
            // it, and has no way to tell that nothing happened.
            Some((n, Err(why))) => self.say(format!("{shown}: {n} {why}"), Severity::Error),
            Some((n, Ok(()))) => self.say(format!("{shown} -> {n}"), Severity::Ok),
            None => self.say(format!("{shown} emitted"), Severity::Ok),
        }
    }

    /// Move the config editor's cursor, or scroll a tab that has no rows.
    ///
    /// SOURCE and KEYMAP have nothing to select, so the arrows do the only
    /// other thing they could mean there — a tab whose keys went dead because
    /// it had no list would just read as broken.
    fn move_config_row(&mut self, by: isize) {
        let Some(pane) = self.focused_pane().map(Tile::id) else {
            return;
        };
        let Some(id) = self.config_target() else {
            return;
        };
        let Some(c) = self.configs.get(&pane) else {
            return;
        };
        let (_, config) = self.pane_config(id);
        // PARAMS rows are the node's declared settings, not grid rules, so the
        // count comes from the manifest. Without this the cursor had nothing to
        // move over and `j` silently scrolled the body instead.
        let n = if c.tab == super::super::widget::config::Tab::Params {
            self.node_settings(&config).0.len()
        } else {
            super::super::widget::config::rows(c.tab, &config, &self.pane_actions(id)).len()
        };
        let Some(c) = self.configs.get_mut(&pane) else {
            return;
        };
        if n == 0 {
            c.scroll = c.scroll.saturating_add_signed(by);
            return;
        }
        c.row = c.row.min(n - 1).saturating_add_signed(by).min(n - 1);
        c.follow = true;
    }

    /// Apply one edit to the row under the config editor's cursor.
    ///
    /// Goes through a [`super::super::widget::grid::Grid`] built from the pane's stored config
    /// and writes the whole of `config_json` back, so the rule arrays the
    /// operator never touched — including the ones the console could not parse
    /// and kept verbatim — survive the round trip. Editing the one array by hand
    /// here would drop them.
    fn edit_config_row(&mut self, op: ConfigOp) {
        let Some(id) = self.config_target() else {
            return;
        };
        let Some((section, i)) = self.config_selection() else {
            return;
        };
        let (_, config) = self.pane_config(id);
        let map: std::collections::BTreeMap<String, serde_json::Value> = config
            .as_object()
            .map(|o| o.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
            .unwrap_or_default();
        let mut g = super::super::widget::grid::Grid::from_config(&map);
        g.set_default_actions(&self.default_actions);
        let changed = match op {
            ConfigOp::Toggle => g.toggle_at(section, i),
            ConfigOp::Delete => g.delete_at(section, i),
        };
        if !changed {
            // Said rather than silent: a key that does nothing on the row under
            // the marker reads as a broken editor, not as a row that has no
            // such edit.
            self.say(
                match op {
                    ConfigOp::Toggle => "nothing to switch on this row",
                    ConfigOp::Delete => "this row is not yours to delete",
                },
                Severity::Warn,
            );
            return;
        }
        self.set_leaf_config(id, &g.config_json());
        self.dirty = true;
    }

    /// Set ONE key in the FOCUSED editor's target config, and persist it.
    ///
    /// Goes through `set_leaf_config`, which walks both layers — a floated pane
    /// still accepts config, and an edit that silently did not apply is the
    /// worst kind of no-op.
    ///
    /// The target comes from the focused editor, so the pane the operator is
    /// looking at is the pane that changes. Off a single slot this wrote into
    /// whichever editor last claimed it, which with two config panes placed is
    /// an edit landing in a pane nobody asked about.
    fn set_config_key(&mut self, key: &str, value: serde_json::Value) {
        let Some(id) = self.config_target() else {
            return;
        };
        self.set_leaf_config(id, &serde_json::json!({ key: value }));
        self.say(format!("{key} = {value}"), Severity::Ok);
        self.dirty = true;
    }

    /// Merge `config`'s keys into a leaf's widget config.
    ///
    /// The config editor is BACK, so this has a production caller again — the
    /// SOURCE tab's node dropdown, through [`Self::set_config_key`]. It spent a
    /// while with none, every writer of a pane's config having gone out with the
    /// deleted editor, and was kept then because it is the only route by which a
    /// pane's stored config can be changed at all and the finder still SEARCHES
    /// that config (`description`) — `the_finder_searches_descriptions_as_well_as_names`
    /// is what kept it honest meanwhile.
    ///
    /// Still the single write path, which is the point: the generated form of
    /// `docs/planning/console-plugins.md` §5 lands as another caller here rather
    /// than as a second way to reach a leaf's config.
    ///
    /// Walks BOTH layers: a floated pane still accepts config, and an edit that
    /// silently did not apply is the worst kind of no-op.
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
        // Both layers: a floated pane still accepts config, and an edit that
        // silently did not apply is the worst kind of no-op.
        if self.layer_roots_mut().any(|r| walk(r, id, config)) {
            self.dirty = true;
        }
    }

    /// Read side of [`focused_layer_mut`](Self::focused_layer_mut).
    fn focused_layer(&self) -> &Tile {
        match self.float_focus {
            Some(i) if i < self.floats.len() => &self.floats[i].tile,
            _ => &self.tree,
        }
    }

    /// Close the focused pane, in whichever layer holds it.
    ///
    /// A float holding a single pane IS that pane, and `Tile::close_focused`
    /// cannot remove a root — so closing the last pane of a float closes the
    /// float. Anything else would leave an empty frame floating with no way to
    /// get rid of it.
    fn close_focused_pane(&mut self) {
        let Some(i) = self.float_focus.filter(|&i| i < self.floats.len()) else {
            let _ = self.tree.close_focused();
            return;
        };
        // `close_focused` refuses at a root — and a float holding one pane IS
        // a root leaf, which is the common case. So a refusal means "the float
        // is the pane", not "nothing to close".
        let closed_within = self.floats[i].tile.close_focused();
        let emptied = self.floats[i].tile.focused_leaf().is_none();
        if !closed_within || emptied {
            self.floats.remove(i);
            // Stay in the floating layer if there is any of it left — closing
            // one of three floats should not throw the operator back down to
            // the tiling layer.
            self.float_focus = (!self.floats.is_empty()).then(|| self.floats.len() - 1);
            self.say("float closed", Severity::Info);
        }
        self.dirty = true;
    }

    /// The root of every layer: the tiling tree, then each float.
    ///
    /// Anything that walks "all the panes" — building widget instances, writing
    /// a config, finding a pane by id — walks THIS, not `self.tree`. A floated
    /// pane is still a pane: one that fell out of `sync_store` would have its
    /// widget instance dropped and render nothing, and one that fell out of
    /// `set_leaf_config` would accept an edit that silently did not apply.
    fn layer_roots(&self) -> impl Iterator<Item = &Tile> {
        std::iter::once(&self.tree).chain(self.floats.iter().map(|f| &f.tile))
    }

    /// Move the focused pane between the tiling layer and the floating one —
    /// i3's `floating toggle`.
    ///
    /// Floating takes the pane OUT of the tree, so the panes that remain
    /// re-split to fill the space; returning it puts it back beside whatever is
    /// focused. The leaf keeps its identity across both, so the widget instance
    /// — its cursor, its mode, its search — survives the move. A pane that
    /// forgot where you were every time you floated it would not be worth
    /// floating.
    fn toggle_floating(&mut self) {
        match self.float_focus.take() {
            // Floating → tiled.
            Some(i) if i < self.floats.len() => {
                let Float { tile, home, .. } = self.floats.remove(i);
                let id = tile.id();
                // BACK WHERE IT CAME FROM. Pop out, push back into the same
                // place.
                //
                // This reverses ab88a0c, which put it in the active container on
                // the reasoning that the origin might be somewhere the operator
                // is no longer looking. In use that was wrong twice over: the
                // slot is what an operator means by toggling, and
                // `insert_beside_focus` did not even do what its name says — it
                // PUSHED, so the pane came back at the far right of whatever
                // container had focus, which is neither where it left nor beside
                // anything.
                //
                // The fallback is still the active container, for a home that no
                // longer exists — its container closed while the pane was
                // floating — and it says so, because a pane arriving somewhere
                // unexpected without explanation is the thing being fixed.
                // The LEAF to land on, read before the tile moves: floating a
                // container gives a tile whose own id is not a leaf, and
                // `focus_leaf` would silently do nothing with it.
                let focus_on = tile.focused_leaf().map(Tile::id).unwrap_or(id);
                let mut orphan = Some(tile);
                let mut landed = false;
                if let Some(h) = home {
                    // Next to the SIBLING first, since the container it left may
                    // have been flattened away when it did. Each of these hands
                    // the tile BACK when its anchor is gone — dropping that
                    // return value would lose the pane outright.
                    // Each anchor is tried in turn and every one HANDS THE TILE
                    // BACK when it cannot place it, so `node` is only ever taken
                    // when there is somewhere to try — a `take()` evaluated
                    // beside a condition that turns out false drops the pane.
                    let mut node = orphan.take();
                    if let Some(sib) = h.sibling {
                        if let Some(n) = node.take() {
                            match self.tree.insert_next_to(sib, h.after, n) {
                                None => landed = true,
                                Some(back) => node = Some(back),
                            }
                        }
                    }
                    if let Some(n) = node.take() {
                        match self.tree.insert_into(h.container, h.index, n) {
                            None => landed = true,
                            Some(back) => orphan = Some(back),
                        }
                    }
                }
                if let Some(t) = orphan {
                    self.tree.insert_beside_focus(t);
                }
                self.tree.focus_leaf(focus_on);
                self.say(
                    if landed {
                        "tiled"
                    } else {
                        "tiled — its container is gone"
                    },
                    Severity::Info,
                );
            }
            Some(_) => {}
            // Tiled → floating.
            None => {
                let sel = self.selected;
                // WHERE IT IS, before it is taken — the container it sits in and
                // the index it sits at, so `toggle` can put it back in the same
                // place. Read first: taking it is what makes the answer
                // unavailable.
                let home = self.tree.home_of(sel);
                let Some(tile) = self.tree.take_focused(sel) else {
                    // The root split IS the tiling layer; floating it would
                    // leave nothing to float over.
                    self.say("nothing to float", Severity::Warn);
                    return;
                };
                let mut place = super::tile::FloatRect::default();
                // Offset each new float so they do not land exactly on top of
                // one another — two floats in the same place look like one.
                let step = (self.floats.len() as u16 % 5) * 40;
                place.x = place.x.saturating_add(step);
                place.y = place.y.saturating_add(step);
                place.clamp();
                self.floats.push(Float { tile, place, home });
                self.float_focus = Some(self.floats.len() - 1);
                self.say("floating", Severity::Info);
            }
        }
        self.dirty = true;
    }

    /// The focused float, if the floating layer has focus.
    fn focused_float(&self) -> Option<&Float> {
        self.float_focus.and_then(|i| self.floats.get(i))
    }

    /// Cycle focus between the floating layer and the tiling one — i3's
    /// `focus mode_toggle`.
    ///
    /// With several floats it walks them first, then returns to the tree, so one
    /// key reaches everything rather than needing a second for "which float".
    fn cycle_float_focus(&mut self) {
        if self.floats.is_empty() {
            self.say("no floating panes", Severity::Info);
            return;
        }
        self.float_focus = match self.float_focus {
            None => Some(0),
            Some(i) if i + 1 < self.floats.len() => Some(i + 1),
            Some(_) => None, // back to the tiling layer
        };
        // Focusing a float RAISES it: the one being worked in is the one that
        // should be on top, or the operator is typing into something they
        // cannot see.
        if let Some(i) = self.float_focus {
            let f = self.floats.remove(i);
            self.floats.push(f);
            self.float_focus = Some(self.floats.len() - 1);
        }
        self.dirty = true;
    }

    /// Nudge or resize the focused float, in ppt.
    ///
    /// Floats are not laid out by a parent, so the tree's resize verbs have
    /// nothing to act on — a float needs its own. Same keys, in the same resize
    /// mode; the layer decides which meaning applies.
    fn move_float(&mut self, dx: i16, dy: i16, dw: i16, dh: i16) -> bool {
        let Some(i) = self.float_focus else {
            return false;
        };
        let Some(f) = self.floats.get_mut(i) else {
            return false;
        };
        let step = |v: u16, d: i16| -> u16 {
            crate::clamped(v as i32 + d as i32, 0, super::tile::PPT as i32) as u16
        };
        f.place.x = step(f.place.x, dx);
        f.place.y = step(f.place.y, dy);
        f.place.w = step(f.place.w, dw);
        f.place.h = step(f.place.h, dh);
        f.place.clamp();
        self.dirty = true;
        true
    }

    /// Pin or unpin the focused pane's CONTAINER.
    ///
    /// Every container can be fixed or dynamic. A frame built on purpose should
    /// not be one keystroke from becoming something else — but the default is
    /// dynamic, because a container the operator made by splitting is theirs to
    /// keep changing, and having to unlock every new split would make the flag
    /// a tax rather than a guarantee.
    fn set_container_fixed(&mut self, on: bool) {
        // The workspace container is not the operator's to unpin. It is the
        // root, so the focused pane's parent IS the root whenever a pane sits
        // directly under it — and `:dynamic` there would turn the whole
        // workspace strip into a split, which is not a thing `:dynamic` was
        // ever meant to be able to do.
        if !on && self.tree.focus_path().len() <= 1 {
            self.say("the workspace container is always fixed", Severity::Warn);
            self.dirty = true;
            return;
        }
        let sel = self.selected;
        let ok = self.focused_layer_mut().set_parent_fixed(sel, on);
        {
            let (m, sv): (String, Severity) = if ok {
                (
                    if on {
                        "container fixed — layout changes refused".into()
                    } else {
                        "container dynamic — layout changes allowed".into()
                    },
                    Severity::Ok,
                )
            } else {
                ("nothing to fix here".into(), Severity::Warn)
            };
            self.say(m, sv);
        }
        self.dirty = true;
    }

    /// `:theme <key> <value>` / `:theme clear` — override theme tokens for the
    /// focused pane's CONTAINER, and so for everything inside it.
    ///
    /// Container-scoped for the same reason `:fixed` is: an i3 command acts on
    /// the container you are in. Tinting one workspace, or one column of panes,
    /// is the thing an operator actually wants — a global re-tint is what
    /// `theme.toml` is for.
    fn cmd_container_theme(&mut self, rest: &[&str], c: &super::super::input::command::Command) {
        match rest {
            ["clear"] | ["reset"] | ["none"] => {
                let had = self
                    .focused_layer()
                    .acting_config(self.selected)
                    .is_some_and(|cfg| cfg.contains_key("theme"));
                let sel = self.selected;
                let ok = self.focused_layer_mut().with_container_config(sel, |cfg| {
                    cfg.remove("theme");
                });
                {
                    let (m, sv): (String, Severity) = match (ok, had) {
                        (false, _) => ("no container here to theme".into(), Severity::Warn),
                        (true, false) => (
                            "this container had no theme override".into(),
                            Severity::Info,
                        ),
                        (true, true) => ("theme override cleared".into(), Severity::Ok),
                    };
                    self.say(m, sv);
                }
            }
            [key, value @ ..] if !value.is_empty() => {
                let raw = value.join(" ");
                self.set_container_theme_key(key, &raw);
            }
            _ => self.say(format!("usage: {}", c.usage()), Severity::Warn),
        }
        // NOT saved here. `save_layout_now` reports "layout saved", which would
        // land on top of the message this command just wrote — including the
        // one explaining why a key was refused. A theme override is a layout
        // change like `:fixed`, and persists the same way: on `:write` and on
        // exit.
        self.dirty = true;
    }

    /// Set one key of the focused container's theme override, VALIDATING it
    /// first so a typo is answered now rather than by a subtree that quietly
    /// keeps the colour it had.
    fn set_container_theme_key(&mut self, key: &str, raw: &str) {
        // The value's type is the file's: `true`/`false` and bare numbers mean
        // what they mean in TOML, anything else is a string. Guessing here is
        // what lets `:theme accent #56aaff` and `:theme drawer_pct 40` both be
        // typed the obvious way.
        let value = match raw {
            "true" => serde_json::Value::Bool(true),
            "false" => serde_json::Value::Bool(false),
            _ => match raw.parse::<u64>() {
                Ok(n) => serde_json::Value::from(n),
                Err(_) => serde_json::Value::String(raw.to_string()),
            },
        };

        // Merge onto what is already there, then check the WHOLE thing parses:
        // `deny_unknown_fields` is what catches a misspelt token, and it can
        // only speak for a complete object.
        let mut merged: serde_json::Map<String, serde_json::Value> = self
            .focused_layer()
            .acting_config(self.selected)
            .and_then(|cfg| cfg.get("theme"))
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();
        merged.insert(key.to_string(), value);
        let candidate = serde_json::Value::Object(merged);

        let over = match serde_json::from_value::<super::super::paint::theme::Overlay>(
            candidate.clone(),
        ) {
            Ok(o) => o,
            Err(_) => {
                self.say(
                    format!("{key:?} is not a theme key — see console/theme.toml"),
                    Severity::Warn,
                );
                return;
            }
        };
        // Parsed as a key, but is the VALUE usable? `apply_reporting` is the
        // same check the theme file gets, so `#gg0000` is refused here for the
        // same reason and with the same words.
        let (_, problems) = over.apply_reporting(self.theme);
        if let Some(first) = problems.first() {
            self.say(first.clone(), Severity::Warn);
            return;
        }

        let sel = self.selected;
        let ok = self.focused_layer_mut().with_container_config(sel, |cfg| {
            cfg.insert("theme".into(), candidate);
        });
        {
            let (m, sv): (String, Severity) = if ok {
                (
                    format!("theme.{key} = {raw} for this container"),
                    Severity::Ok,
                )
            } else {
                ("no container here to theme".into(), Severity::Warn)
            };
            self.say(m, sv);
        }
    }

    /// Report container theme overrides the renderer cannot use.
    ///
    /// The render walk skips a bad override SILENTLY — it runs every frame, and
    /// a complaint there would either scribble over the console or repeat
    /// forever. So the complaint is made once, here, after the layout loads:
    /// hand-editing `tree.json` is the way a bad override gets in, and a
    /// subtree that quietly renders with its parent's colours is exactly the
    /// kind of thing an operator would otherwise stare at.
    fn check_container_themes(&mut self) {
        fn walk(t: &Tile, out: &mut Vec<String>) {
            if let Some(spec) = t.container_config().and_then(|c| c.get("theme")) {
                let label = super::render::tab_name(t, 0);
                let who = if label.is_empty() {
                    "a container".to_string()
                } else {
                    format!("container {label:?}")
                };
                match serde_json::from_value::<super::super::paint::theme::Overlay>(spec.clone()) {
                    Ok(o) => {
                        for p in o.apply_reporting(Theme::dark()).1 {
                            out.push(format!("{who}: {p}"));
                        }
                    }
                    Err(e) => out.push(format!("{who}: theme override unreadable — {e}")),
                }
            }
            if let Tile::Split { children, .. } = t {
                for c in children {
                    walk(c, out);
                }
            }
        }
        let mut problems = Vec::new();
        walk(&self.tree, &mut problems);
        let Some(first) = problems.first() else {
            return;
        };
        // Say how many, not just the first — a count is the difference between
        // "one typo" and "this file is wrong throughout".
        {
            let (m, sv): (String, Severity) = if problems.len() == 1 {
                (first.clone(), Severity::Warn)
            } else {
                (
                    format!("{first} (+{} more)", problems.len() - 1),
                    Severity::Warn,
                )
            };
            self.say(m, sv);
        }
        self.health.insert(
            "config:theme".into(),
            (
                super::super::paint::row::Health::Degraded(format!(
                    "{} container theme override(s) unusable",
                    problems.len()
                )),
                Instant::now(),
            ),
        );
    }

    /// Go to workspace `n` (1-based), creating it if it is not there yet.
    ///
    /// Created ON DEMAND, the way i3 does: switching to a workspace that does
    /// not exist is how you make one. Refusing would mean adding a container
    /// first and then finding it — two steps for the thing the number was
    /// supposed to name.
    ///
    /// Only the NEXT one can be created, so the numbers stay dense. Jumping to
    /// 7 from 2 would otherwise conjure four empty workspaces the operator did
    /// not ask for and now has to close.
    fn goto_workspace(&mut self, n: usize) {
        let Tile::Split {
            children, focused, ..
        } = &self.tree
        else {
            self.say("no workspaces here", Severity::Warn);
            return;
        };
        let have = children.len();
        // Where we are LEAVING, so `back` can return to it. Recorded only on a
        // real move: switching to the workspace you are already on would
        // otherwise make `back` a no-op that points at itself.
        let from = *focused + 1;
        if n <= have {
            if from != n {
                self.last_workspace = Some(from);
            }
            if let Tile::Split { focused, .. } = &mut self.tree {
                *focused = n - 1;
            }
            self.say(format!("workspace {n}"), Severity::Info);
            return;
        }
        if n == have + 1 && n <= MAX_WORKSPACES {
            // A fresh workspace holds one empty pane rather than nothing: an
            // empty SPLIT draws the splash, which reads as "the console has no
            // layout" rather than "this workspace is new".
            if let Tile::Split {
                children,
                weights,
                focused,
                ..
            } = &mut self.tree
            {
                children.push(Tile::split(SplitLayout::Cols, vec![Tile::leaf("empty")]));
                *weights = vec![super::tile::PPT / children.len() as u16; children.len()];
                *focused = children.len() - 1;
            }
            self.tree.normalize();
            self.say(format!("workspace {n} — new"), Severity::Ok);
            return;
        }
        self.say(
            format!("workspace {n} does not exist — {} is next", have + 1),
            Severity::Warn,
        );
    }

    /// `focus parent` — select the container ABOVE the current selection.
    ///
    /// i3's `$mod+a`. The selection is what `:fixed`, `:theme` and the layout
    /// keys act on, so this is how an operator says "I mean this column, not
    /// this pane". It stops at the WORKSPACE: above that is the workspace strip,
    /// which is pinned and is not the operator's to rearrange.
    fn focus_parent(&mut self) {
        let layer = self.focused_layer();
        let path = layer.focus_path();
        let here = layer.container_path(self.selected);
        // The strip is `[]` in the tiling layer and a workspace is `[i]`, so a
        // container path of one element is as far up as this goes. A float is
        // its own root and has no strip, so it goes to `[]`.
        let floor = usize::from(self.float_focus.is_none());
        if here.len() <= floor || path.is_empty() {
            self.say("already the outermost container", Severity::Info);
            return;
        }
        let up = &here[..here.len() - 1];
        let Some(node) = (if up.is_empty() {
            Some(self.focused_layer())
        } else {
            self.focused_layer().at_path(up)
        }) else {
            return;
        };
        self.selected = Some(node.id());
        self.announce_selection();
    }

    /// `focus child` — step the selection back down toward the focused pane.
    fn focus_child(&mut self) {
        let Some(_) = self.selected else {
            self.say("no container selected", Severity::Info);
            return;
        };
        let layer = self.focused_layer();
        let path = layer.focus_path();
        let here = layer.container_path(self.selected);
        // One step down the focus path. Reaching the pane's own parent is the
        // bottom: below that is the pane, which is not a container.
        if here.len() + 1 >= path.len() {
            self.selected = None;
            self.say(
                "selection cleared — commands act on this pane",
                Severity::Info,
            );
            self.dirty = true;
            return;
        }
        let down = &path[..here.len() + 1];
        let Some(node) = self.focused_layer().at_path(down) else {
            return;
        };
        self.selected = Some(node.id());
        self.announce_selection();
    }

    /// Move the SELECTION directionally — CONTAINER level's `hjkl`.
    ///
    /// Moves the FOCUS with `focus_dir` and then re-selects at the same DEPTH.
    /// That is not a shortcut: `container_path` finds the selection by walking
    /// the focus path, so a selection that is not an ancestor of the focused
    /// pane is not a selection the rest of the console can resolve. Moving the
    /// two independently would let them come apart, and every container verb —
    /// `add_widget` included — reads the pair.
    ///
    /// So the selection keeps its depth and the focus finds the neighbour,
    /// which is also what an operator means: "the container beside this one, at
    /// the level I am working at".
    fn select_dir(&mut self, dir: super::tile::Dir) {
        let depth = self.focused_layer().container_path(self.selected).len();
        if !self.focused_layer_mut().focus_dir(dir) {
            self.say("nothing that way", Severity::Info);
            return;
        }
        let path = self.focused_layer().focus_path();
        let depth = depth.min(path.len());
        self.selected = self
            .focused_layer()
            .at_path(&path[..depth])
            .map(super::tile::Tile::id);
        self.announce_selection();
    }

    /// Say what the selection now covers — a border alone does not say how many
    /// panes are inside it when they are off screen.
    fn announce_selection(&mut self) {
        let layer = self.focused_layer();
        let (kind, panes) = match layer.container_at(self.selected) {
            Some(t @ Tile::Split { layout, .. }) => (layout.as_str(), t.pane_count()),
            _ => ("container", 0),
        };
        self.say(
            format!("selected: {kind} container, {panes} pane(s)"),
            Severity::Info,
        );
        self.dirty = true;
    }

    /// Place a bare DATA GRID beside the focused pane — no picker.
    ///
    /// `source` is the console's generic grid: it holds the whole grid contract
    /// (cursor, search, filters, highlights, alerts, visual mode) and is pointed
    /// at its data on the SOURCE tab of its own config editor. Unconfigured it
    /// says so rather than drawing an empty box, which is what makes adding one
    /// before deciding where its rows come from a reasonable thing to do.
    ///
    /// Straight to placement rather than through `Ctrl-w n`'s picker: the picker
    /// exists to choose AMONG kinds, and this key already names the one it wants.
    /// Into the focused LAYER, so it lands in a float when a float has focus.
    fn add_data_grid(&mut self) {
        self.focused_layer_mut()
            .add_widget(None, super::tile::WidgetSpec::new("table"));
        self.say(
            "table added — `e` to configure it".to_string(),
            Severity::Ok,
        );
        self.dirty = true;
    }

    /// What is on the status line — its text and its severity.
    pub fn status(&self) -> (&str, Severity) {
        (&self.line.0, self.line.1)
    }

    /// Say something on the status line — the answer to what the operator just
    /// did.
    ///
    /// **Every write goes through here or through [`note`](Self::note).** The
    /// line is one slot and had ninety-five writers, none of which asked whether
    /// it was already carrying something, so two messages between draws meant one
    /// destroyed with no trace.
    ///
    /// This one always WINS, because the operator is waiting for it: they
    /// pressed a key, and the response to that key is the thing to show. What
    /// changes is that the message it displaces is no longer gone — if it had
    /// not been drawn yet and was worth reading, it is
    /// kept rather than dropped, and surfaced on the health board.
    ///
    /// The other half of the rule is [`note`](Self::note), for messages nobody
    /// asked for.
    pub fn say(&mut self, msg: impl Into<String>, sev: Severity) {
        // A message nobody repaints for is a message nobody reads — and it would
        // leave `line_fresh` set, so the next frame's writes would arbitrate
        // against something that was never on screen.
        self.dirty = true;
        let loser = std::mem::replace(&mut self.line, (msg.into(), sev));
        if self.line_fresh {
            self.bury(loser);
        }
        self.line_fresh = true;
    }

    /// Say something the operator did not ask for — background progress.
    ///
    /// Unlike [`say`](Self::say) this one YIELDS to a louder message that has
    /// not been drawn yet. That asymmetry is the fix: the run loop reported a
    /// route failure as `Error` and then wrote `reconnecting…` as `Warn` over it
    /// in the same iteration, with no draw between, and the failure is
    /// deduplicated inside the fetcher — so it was never said again until that
    /// route succeeded. The operator got a spinner and no reason for it, which
    /// is the exact silence the route-failure message exists to end.
    ///
    /// It yields only to something UNREAD. Once a message has been drawn the
    /// contest is over, which is what lets the quiet `reconnected` clear the
    /// louder `reconnecting…` banner it replaces — a banner that outlives its
    /// condition is its own bug.
    pub fn note(&mut self, msg: impl Into<String>, sev: Severity) {
        self.dirty = true;
        if self.line_fresh && sev < self.line.1 {
            self.bury((msg.into(), sev));
            return;
        }
        let loser = std::mem::replace(&mut self.line, (msg.into(), sev));
        if self.line_fresh {
            self.bury(loser);
        }
        self.line_fresh = true;
    }

    /// Keep a message nobody got to read, if it was worth reading.
    ///
    /// `Warn` and above only — an overwritten `Ok` is not a loss. Deduplicated,
    /// because a loop reporting the same failure every tick would otherwise fill
    /// the board with one sentence.
    fn bury(&mut self, (msg, sev): (String, Severity)) {
        /// Enough to explain a burst at startup; small enough that nothing here
        /// grows without bound.
        const KEEP: usize = 20;
        if sev < Severity::Warn || self.buried.iter().any(|(m, _)| *m == msg) {
            return;
        }
        self.buried.push((msg, sev));
        let over = self.buried.len().saturating_sub(KEEP);
        if over > 0 {
            self.buried.drain(..over);
        }
    }

    /// `:move <n>` — i3's `move container to workspace n`.
    ///
    /// The pane LEAVES and focus STAYS, which is what i3 does: moving something
    /// out of the way should not take you with it. The status line says where
    /// it went, since the operator cannot see it land.
    fn move_to_workspace(&mut self, n: usize) {
        if !(1..=MAX_WORKSPACES).contains(&n) {
            self.say(format!("workspaces are 1-{MAX_WORKSPACES}"), Severity::Warn);
            return;
        }
        // Where we are NOW, by id — not by index. Taking the pane can empty the
        // workspace it left, and an empty workspace is removed, so every index
        // after it shifts.
        let home = self.tree.parent_container_id(self.selected);

        // Out of whichever layer holds it, the same question `close` asks.
        // Where it came FROM, so a refusal can put it back there. Taking a
        // float and then "putting it back" into the TREE destroyed the float
        // while the status line said the move had not happened.
        let from_float = self.float_focus.filter(|&i| i < self.floats.len());
        let node = match from_float {
            Some(i) => {
                self.float_focus = None;
                let f = self.floats.remove(i);
                // Its HOME travels with it, so a refusal below can restore the
                // float exactly as it was — a float put back without one would
                // have forgotten where it came from, which is the bug this whole
                // change is about.
                Some((f.tile, Some((f.place, f.home))))
            }
            // The SELECTED container, if one is — `move` addresses the same
            // node `float` and `split` do.
            None => self.tree.take_focused(self.selected).map(|t| (t, None)),
        };
        let Some((node, place)) = node else {
            self.say("nothing to move", Severity::Warn);
            return;
        };
        let moved = node.id();

        let have = match &self.tree {
            Tile::Split { children, .. } => children.len(),
            _ => 0,
        };
        if n > have {
            // Only the NEXT one can be conjured, as with switching — jumping to
            // 7 from 2 would otherwise make four empty workspaces nobody asked
            // for. Created EMPTY here, unlike a switch: the pane about to land
            // is what fills it, and the `empty` placeholder a switch adds would
            // have to be closed by hand afterwards.
            if n != have + 1 {
                self.say(
                    format!("workspace {n} does not exist — {} is next", have + 1),
                    Severity::Warn,
                );
                // Put it back WHERE IT WAS. A float returned to the tiling
                // tree is a float destroyed, and the message above says the
                // move did not happen — so the layout must not have changed.
                match place {
                    Some((place, was_home)) => {
                        // A refusal restores the float exactly as it was, home
                        // included — the move did not happen, so nothing about
                        // it may have changed.
                        self.floats.push(Float {
                            tile: node,
                            place,
                            home: was_home,
                        });
                        self.float_focus = Some(self.floats.len() - 1);
                    }
                    None => {
                        self.tree.insert_beside_focus(node);
                        self.tree.focus_leaf(moved);
                    }
                }
                return;
            }
            if let Tile::Split {
                children, weights, ..
            } = &mut self.tree
            {
                children.push(Tile::split(SplitLayout::Cols, Vec::new()));
                *weights = super::tile::equal_weights(children.len());
            }
        }

        // Into workspace n's own active container: point the root at it, insert
        // where a new pane would go, then put the focus back where it was.
        if let Tile::Split { focused, .. } = &mut self.tree {
            *focused = n - 1;
        }
        self.tree.insert_beside_focus(node);
        self.tree.normalize();
        match home.filter(|_| self.tree.focus_container(home.unwrap_or(0))) {
            Some(_) => {}
            None => {
                // The workspace we were in is gone — it held only the pane that
                // just left. Follow the pane rather than land somewhere
                // arbitrary: there is nothing to stay on.
                self.tree.focus_leaf(moved);
            }
        }
        self.say(format!("moved to workspace {n}"), Severity::Ok);
        self.dirty = true;
    }

    /// Focus a pane of `kind`, adding one if there is none.
    ///
    /// Focus-or-create rather than always-create: a command run twice should
    /// take the operator to the thing, not litter the layout with copies of it.
    /// That is what makes `:events` safe to reach for repeatedly, which is how
    /// a health board is actually used.
    /// Searches and places in the FOCUSED LAYER, not `self.tree`.
    ///
    /// A floated pane is not in the tree. Addressing the tree directly meant
    /// that with a float focused, `:events` could not see a `health` pane
    /// inside it, so it opened a second one behind the float and reported
    /// "opened" — and in the mirror case it focused a pane in the layer the
    /// operator was not looking at and reported "here" while nothing visible
    /// changed. Every other window verb goes through `focused_layer_mut`; this
    /// one was restored from a baseline written before that accessor existed.
    fn show_widget(&mut self, kind: &str, what: &str) {
        // Already open somewhere in this layer? Go there.
        let existing = {
            let mut found = None;
            fn walk(t: &Tile, kind: &str, found: &mut Option<u64>) {
                match t {
                    Tile::Leaf { id, widget, .. } if widget.kind == kind && found.is_none() => {
                        *found = Some(*id);
                    }
                    Tile::Split { children, .. } => {
                        for c in children {
                            walk(c, kind, found);
                        }
                    }
                    _ => {}
                }
            }
            walk(self.focused_layer(), kind, &mut found);
            found
        };
        let selected = self.selected;
        match existing {
            Some(id) => {
                self.focused_layer_mut().focus_leaf(id);
                self.say(format!("{what}: here"), Severity::Info);
            }
            None => {
                self.focused_layer_mut()
                    .add_widget(selected, spec_from_pick(kind));
                self.say(format!("{what}: opened"), Severity::Ok);
            }
        }
        // The board is assembled on a heartbeat; asking for it should not mean
        // waiting up to one for the pane to fill.
        self.heartbeat();
        self.dirty = true;
    }

    /// `:search [term]` — set the focused pane's row search; no term clears it.
    ///
    /// **Currently inoperative.** It set the query on the focused pane's grid,
    /// reached through the widget trait's one grid accessor; the widget layer
    /// was deleted, so there is no grid behind a pane to set it on. It says so
    /// rather than reporting a search it did not perform — a `:search` that
    /// answered `search: btc` while showing every row is worse than one that
    /// admits it did nothing.
    ///
    /// Restore the body when a pane owns a grid again: take the focused pane,
    /// `set_query(&term)`, and report what the GRID holds rather than what was
    /// typed, so the status line shows the truth if the two ever differ.
    fn cmd_search(&mut self, _rest: &[&str]) {
        if self.focused_pane().is_none() {
            self.say("nothing focused", Severity::Warn);
            return;
        }
        self.say(
            "search needs the data layer, which is not built yet",
            Severity::Warn,
        );
    }

    /// `:commands` — every command and what it does, from the registry, so the
    /// list cannot fall behind what dispatch accepts.
    fn cmd_commands(&mut self) {
        let list = super::super::input::command::listing(&self.descriptions)
            .into_iter()
            .map(|(usage, help)| format!("{usage} — {help}"))
            .collect::<Vec<_>>()
            .join(" · ");
        self.say(list, Severity::Info);
    }

    fn cmd_rename(&mut self, rest: &[&str], c: &'static super::super::input::command::Command) {
        let (what, name) = match rest.first().copied() {
            Some("tab") | Some("widget") | Some("pane") => (rest[0], rest[1..].join(" ")),
            _ => ("widget", rest.join(" ")),
        };
        let target = if what == "tab" {
            let Some(id) = self.focused_root_tab() else {
                self.say("no tab to rename", Severity::Warn);
                return;
            };
            super::render::RenameTarget::Tab(id)
        } else {
            let Some(id) = self.focused_pane().map(Tile::id) else {
                self.say("nothing focused", Severity::Warn);
                return;
            };
            super::render::RenameTarget::Pane(id)
        };
        if name.trim().is_empty() {
            // No name given: edit in place, starting from what it is called now.
            self.focus.open(Focus::Rename(super::render::Rename {
                buf: self.current_name(target),
                target,
            }));
            self.say(
                format!("rename — Enter saves, Esc cancels ({})", c.usage()),
                Severity::Info,
            );
        } else {
            self.commit_rename(target, name.trim());
        }
        self.dirty = true;
    }

    /// Which root tab is showing, if the root is a tab strip at all.
    /// The ID of the workspace the strip is showing — what `:rename tab` acts on.
    ///
    /// An id, not the index it used to be: an index is unique to one container
    /// and the render walk compared it against every tabbed split's own local
    /// indices, so a rename drew its cursor on a nested container's first tab
    /// too.
    fn focused_root_tab(&self) -> Option<u64> {
        match &self.tree {
            Tile::Split {
                layout: SplitLayout::Tabbed | SplitLayout::Stacked,
                children,
                focused,
                ..
            } => children.get(*focused).map(Tile::id),
            _ => None,
        }
    }

    /// What `target` is called now — the label it is DRAWN with, so an in-place
    /// edit starts from exactly the text it replaces.
    fn current_name(&self, target: super::render::RenameTarget) -> String {
        match target {
            // The STORED name, not the shouted label: seeding from the strip
            // retyped `monitor` as `MONITOR` and persisted it.
            super::render::RenameTarget::Tab(id) => match &self.tree {
                Tile::Split { children, .. } => children
                    .iter()
                    .enumerate()
                    .find(|(_, c)| c.id() == id)
                    .map(|(i, c)| super::render::tab_name(c, i))
                    .unwrap_or_default(),
                _ => String::new(),
            },
            super::render::RenameTarget::Pane(id) => {
                match self.layer_roots().find_map(|r| Self::leaf_by_id(r, id)) {
                    Some(Tile::Leaf { name, widget, .. }) => {
                        super::render::leaf_label(name.as_deref(), widget)
                    }
                    _ => String::new(),
                }
            }
        }
    }

    /// Write the new name onto the tree. An EMPTY name clears it, which puts the
    /// node back on its derived label (the widget's kind, or `tab N`) rather
    /// than leaving a blank thing nobody can name in `:tab`.
    fn commit_rename(&mut self, target: super::render::RenameTarget, name: &str) {
        fn set(t: &mut Tile, name: Option<String>) {
            match t {
                Tile::Leaf { name: slot, .. } | Tile::Split { name: slot, .. } => *slot = name,
            }
        }
        fn walk(t: &mut Tile, id: u64, name: Option<String>) -> bool {
            match t {
                Tile::Leaf { id: lid, .. } if *lid == id => {
                    set(t, name);
                    true
                }
                Tile::Split { children, .. } => {
                    children.iter_mut().any(|c| walk(c, id, name.clone()))
                }
                Tile::Leaf { .. } => false,
            }
        }
        let name = name.trim();
        let slot = (!name.is_empty()).then(|| name.to_string());
        let done = match target {
            super::render::RenameTarget::Tab(id) => match &mut self.tree {
                Tile::Split { children, .. } => match children.iter_mut().find(|c| c.id() == id) {
                    Some(child) => {
                        set(child, slot);
                        true
                    }
                    None => false,
                },
                _ => false,
            },
            super::render::RenameTarget::Pane(id) => walk(&mut self.tree, id, slot),
        };
        {
            let (m, sv): (String, Severity) = if done {
                self.dirty = true;
                let now = self.current_name(target);
                (format!("renamed: {now}"), Severity::Ok)
            } else {
                ("nothing to rename".into(), Severity::Warn)
            };
            self.say(m, sv);
        }
    }

    /// Keys while a rename is in progress. Returns whether it took the key.
    ///
    /// Owns every key while it is open, the way the `:` line does: a rename is a
    /// text prompt, and a binding firing from what is being typed would rename
    /// the wrong thing — or split the window mid-word.
    fn rename_key(&mut self, k: &KeyEvent) -> bool {
        use crossterm::event::KeyCode;
        let Some(r) = self.focus.rename_mut() else {
            return false;
        };
        match k.code {
            KeyCode::Esc => {
                self.focus.close(Owner::Rename);
                self.say("rename cancelled", Severity::Info);
            }
            KeyCode::Enter => {
                // Taken OUT of the stack, so committing cannot leave the buffer
                // behind it — the shape that orphaned a DETAIL field.
                let Some(Focus::Rename(r)) = self.focus.take(Owner::Rename) else {
                    unreachable!("rename is open")
                };
                self.commit_rename(r.target, &r.buf);
            }
            // The shared line editor: a rename is a text prompt like any other,
            // and `Ctrl-W` on a two-word name is the reflex.
            _ => {
                if !super::super::paint::ui::edit_end(&mut r.buf, Chord::from_event(k)) {
                    return true; // swallowed, but changes nothing
                }
            }
        }
        self.dirty = true;
        true
    }

    /// `:tab <n|name>` — focus a root tab by 1-based index or by leaf name.
    fn cmd_tab(&mut self, rest: &[&str]) {
        if rest.is_empty() {
            self.say("usage: workspace <1-9|name|next|prev|back>", Severity::Warn);
            return;
        }
        // i3's relative targets. `back` is `workspace back_and_forth`: the one
        // you were on, which is the workspace an operator switches to most and
        // the only one they cannot name without remembering its number.
        match rest.first().copied() {
            Some("next") => {
                self.cycle_root_tab(1);
                self.dirty = true;
                return;
            }
            Some("prev") => {
                self.cycle_root_tab(-1);
                self.dirty = true;
                return;
            }
            Some("back") => {
                match self.last_workspace {
                    Some(n) => self.goto_workspace(n),
                    None => self.say("no workspace to go back to", Severity::Info),
                }
                self.dirty = true;
                return;
            }
            _ => {}
        }
        // The WHOLE remainder is the name: `:rename` accepts a name with spaces,
        // so `:tab` has to be able to address one. An index is still a single
        // token, and parses as one.
        let arg = rest.join(" ");
        let arg = arg.as_str();
        // A workspace named by NUMBER that does not exist yet is CREATED, the
        // way i3 creates one when you switch to it. A console that refused
        // would make the operator add a container first and then find it, which
        // is two steps for the thing the number was supposed to name.
        if let Ok(n) = arg.parse::<usize>() {
            if (1..=MAX_WORKSPACES).contains(&n) {
                self.goto_workspace(n);
            } else {
                self.say(format!("workspaces are 1-{MAX_WORKSPACES}"), Severity::Warn);
            }
            self.dirty = true;
            return;
        }
        let target = if let Tile::Split { children, .. } = &self.tree {
            {
                // Match a named leaf OR a named split — the default layout's
                // tabs are named splits (monitor/activity), and the tab strip
                // shows those names, so `:tab <name>` must resolve them too.
                let named = |c: &Tile| match c {
                    Tile::Leaf { name, .. } | Tile::Split { name, .. } => name.clone(),
                };
                // Exact first, then case-insensitively: the tab STRIP shows the
                // name shouted (`MONITOR`), so an operator typing what they can
                // see, and tab-completion offering it, must both resolve. An
                // exact match still wins, so two tabs differing only in case
                // stay addressable.
                children
                    .iter()
                    .position(|c| named(c).as_deref() == Some(arg))
                    .or_else(|| {
                        children
                            .iter()
                            .position(|c| named(c).is_some_and(|nm| nm.eq_ignore_ascii_case(arg)))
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
            None => self.say(format!("no tab: {arg}"), Severity::Warn),
        }
    }

    /// Persist the layout now (`:w`), honoring read-only mode.
    fn save_layout_now(&mut self) {
        if self.read_only {
            self.say("layout is read-only", Severity::Warn);
            return;
        }
        // The floating layer goes with the tree. A float that vanished on
        // restart would make the whole feature untrustworthy — an operator
        // arranges a workspace once and expects to find it.
        let floats: Vec<persist::SavedFloat> = self
            .floats
            .iter()
            .map(|f| persist::SavedFloat {
                tile: f.tile.clone(),
                place: f.place,
            })
            .collect();
        match persist::save_with_floats(&self.layout_path, &self.tree, &floats) {
            Ok(()) => self.say("layout saved", Severity::Ok),
            Err(e) => self.say(e.to_string(), Severity::Error),
        }
    }

    /// Give the keyboard to pane `id`, **in its own layer**.
    ///
    /// The layer half is the point. Only the tree was searched once, so clicking
    /// a float moved the frame and left the keyboard on the tiling layer — the
    /// next keystroke went somewhere the operator was not looking. Shared so the
    /// config editor's controls cannot grow a second, thinner answer: every verb
    /// there resolves through `focused_config`, so a click that acted without
    /// focusing first would act on a DIFFERENT editor than the one clicked.
    fn focus_pane(&mut self, id: u64) {
        let layer = self.floats.iter().position(|f| f.tile.has_leaf(id));
        if self.float_focus != layer {
            self.float_focus = layer;
            self.dirty = true;
        }
        if self.focused_layer_mut().focus_leaf(id) {
            self.dirty = true;
        }
    }

    /// Route a click to a config editor's controls; `true` if one took it.
    ///
    /// **The mouse calls the keyboard's verbs, it does not re-implement them.**
    /// That is the drift this crate keeps producing — the tab mnemonic that
    /// matched a label's first letter while the rail underlined another — and a
    /// click path with its own copy of "switch tab" would be the same bug with a
    /// pointer.
    fn config_click(&mut self, col: u16, row: u16) -> bool {
        use super::super::widget::config::{Btn, Tab};
        enum Hit {
            Option(usize),
            Tab(Tab),
            Button(Btn),
            Dropdown,
        }
        let in_span = |x0: u16, x1: u16, y: u16| row == y && col >= x0 && col <= x1;
        // From the END: appended in draw order, and draw order is z-order — the
        // same rule `leaf_hits` follows, and for the same reason.
        //
        // Within ONE editor the open dropdown is drawn last and lies over the
        // body, so its rows are tested first: a click on a choice must not reach
        // whatever it is covering.
        let found = self.config_hits.iter().rev().find_map(|(pane, h)| {
            let what = h
                .options
                .iter()
                .find(|&&(x0, x1, y, _)| in_span(x0, x1, y))
                .map(|&(.., i)| Hit::Option(i))
                .or_else(|| {
                    h.tabs
                        .iter()
                        .find(|&&(x0, x1, y, _)| in_span(x0, x1, y))
                        .map(|&(.., t)| Hit::Tab(t))
                })
                .or_else(|| {
                    h.buttons
                        .iter()
                        .find(|&&(x0, x1, y, _)| in_span(x0, x1, y))
                        .map(|&(.., b)| Hit::Button(b))
                })
                .or_else(|| {
                    h.dropdown
                        .filter(|r| rect_contains(*r, col, row))
                        .map(|_| Hit::Dropdown)
                })?;
            Some((*pane, what))
        });
        let Some((pane, what)) = found else {
            return false;
        };
        // BEFORE the verb. Every config verb resolves through the FOCUSED
        // editor, so acting first would edit whichever pane happened to hold
        // the keyboard rather than the one under the pointer.
        self.focus_pane(pane);
        match what {
            // The CLICK path asks the same question the key path does: what is
            // this list choosing? Reading it off the picker rather than
            // assuming `node` is what keeps a click and a keypress writing the
            // same key.
            Hit::Option(i) => {
                let what = self
                    .focused_config()
                    .map(|c| c.picker.what)
                    .unwrap_or_default();
                self.config_pick_option(i, what);
            }
            Hit::Tab(t) => self.config_set_tab(t),
            Hit::Button(b) => self.config_button(b),
            // A TOGGLE, which is what the drawn caret promises: `▾` says the
            // list will come down and `▴` says it will go up, and a control
            // that only ever opened would leave the pointer no way to change
            // its mind.
            Hit::Dropdown => {
                let open = self.focused_config().is_some_and(|c| c.picker.open);
                if open {
                    if let Some(c) = self.focused_config_mut() {
                        c.picker.open = false;
                    }
                    self.dirty = true;
                } else {
                    self.config_open_source_picker();
                }
            }
        }
        true
    }

    /// A left-click at `(col, row)`: a root tab selects it; a click on a leaf
    /// focuses that pane and, inside its content, moves the widget's cursor.
    pub fn handle_mouse(&mut self, col: u16, row: u16) {
        self.handle_mouse_inner(col, row);
    }

    pub(crate) fn press_float_header(&mut self, col: u16, row: u16) -> bool {
        let hit = self
            .float_rects
            .iter()
            .enumerate()
            .rev()
            .find(|(_, r)| row == r.y && col >= r.x && col < r.x + r.width)
            .map(|(i, r)| (i, *r));
        let Some((i, rect)) = hit else {
            return false;
        };
        // Picking a float up focuses and RAISES it — you cannot usefully drag
        // something that stays behind another pane.
        self.float_focus = Some(i);
        self.cycle_raise_focused();
        // The right end of the header is the RESIZE GRIP; the rest carries the
        // float. Both live on the title row because that is the only chrome a
        // float has — its body belongs to the widget, and a pane that resized
        // when you clicked a data row would be unusable.
        let grip = col + GRIP_W >= rect.x + rect.width;
        self.drag = Some(FloatDrag {
            which: self.float_focus.unwrap_or(i),
            grab_x: col.saturating_sub(rect.x),
            grab_y: row.saturating_sub(rect.y),
            what: if grip {
                DragKind::ResizeTopRight
            } else {
                DragKind::Move
            },
            from: rect,
            from_place: self
                .floats
                .get(self.float_focus.unwrap_or(i))
                .map(|f| f.place)
                .unwrap_or_default(),
        });
        self.dirty = true;
        true
    }

    /// Raise the focused float to the top of the layer, keeping focus on it.
    fn cycle_raise_focused(&mut self) {
        let Some(i) = self.float_focus else { return };
        if i + 1 == self.floats.len() {
            return; // already on top
        }
        let f = self.floats.remove(i);
        self.floats.push(f);
        self.float_focus = Some(self.floats.len() - 1);
    }

    pub(crate) fn drag_float(&mut self, col: u16, row: u16, body: Rect) {
        let Some(d) = self.drag else { return };
        let Some(f) = self.floats.get_mut(d.which) else {
            self.drag = None;
            return;
        };
        if body.width == 0 || body.height == 0 {
            return;
        }
        // Back to ppt, which is what the float is stored in — a position in
        // cells would not survive the next terminal resize.
        let ppt = |v: u16, span: u16| ((v as u32 * super::tile::PPT as u32) / span as u32) as u16;
        match d.what {
            DragKind::Move => {
                // The grabbed point follows the cursor, so the float moves WITH
                // the pointer rather than jumping its corner to it.
                let x = col.saturating_sub(body.x).saturating_sub(d.grab_x);
                let y = row.saturating_sub(body.y).saturating_sub(d.grab_y);
                f.place.x = ppt(x, body.width);
                f.place.y = ppt(y, body.height);
            }
            DragKind::ResizeTopRight => {
                // The BOTTOM-LEFT corner is anchored: the left edge and the
                // bottom edge stay where they are while the grabbed corner
                // follows the pointer. Drag towards the lower left and the
                // float shrinks, which is the direction the grip sits in.
                let bottom = d.from.y + d.from.height;
                let left = d.from.x;
                let right = col.max(left + 1).min(body.x + body.width);
                let top = row.min(bottom.saturating_sub(1)).max(body.y);
                // The anchored edges are quantised ONCE and the span derived
                // from them, rather than quantising the origin and the size
                // separately. Rounded apart, `y` and `h` each land on their own
                // ppt cell and their SUM drifts — so the bottom edge, which the
                // whole gesture anchors on, creeps a row or two across a drag.
                // The ANCHORED edges come from the stored ppt, exactly as it
                // was when the grab began; only the edges the pointer is
                // dragging are converted from cells. Taking the anchor from the
                // drawn rect instead means a cell → ppt → cell round trip whose
                // floor loses a row, so the corner the gesture holds still
                // creeps away as you drag.
                let left_ppt = d.from_place.x;
                let bottom_ppt = d.from_place.y.saturating_add(d.from_place.h);
                let right_ppt = ppt(right.saturating_sub(body.x), body.width);
                let top_ppt = ppt(top.saturating_sub(body.y), body.height).min(bottom_ppt);
                f.place.x = left_ppt;
                f.place.y = top_ppt;
                f.place.w = right_ppt.saturating_sub(left_ppt);
                f.place.h = bottom_ppt.saturating_sub(top_ppt);
            }
        }
        f.place.clamp();
        self.dirty = true;
    }

    pub(crate) fn end_drag(&mut self) {
        if self.drag.take().is_some() {
            self.dirty = true;
        }
    }

    pub(crate) fn body_rect(&self, screen: Rect) -> Rect {
        // The render pass takes the banner, the status bar and the `:` line off
        // the bottom (and a danger banner off the top); `float_rects` already
        // reflects that, so the first drawn float is the cheapest honest source
        // for the body's origin and span.
        self.last_body.unwrap_or(screen)
    }

    fn handle_mouse_inner(&mut self, col: u16, row: u16) {
        // A press on a float's header picks it up, before anything else looks
        // at the click: the header belongs to the window manager, not to the
        // widget underneath it.
        if self.press_float_header(col, row) {
            return;
        }
        // A CLICK does not dismiss the help page. It closes when the operator
        // says so — `Esc`, or the `F1` that opened it — and not because they
        // reached for the mouse. A reference that vanished on a stray click
        // while being read is a reference nobody trusts to stay put.
        //
        // It still swallows the click rather than letting it act on whatever is
        // underneath, which the operator cannot see.
        if self.help {
            return;
        }
        // A modal overlay owns all input — the tree behind it is inert (mirrors
        // `handle_key`'s modal guard), so a stray click can't drive it.
        //
        // BEFORE the config editor's own hit tests, which is the order the
        // painter uses. It used to come after them, which made the pointer a
        // THIRD hand-kept precedence beside the keyboard's and the painter's —
        // and once `Owner::ALL` moved the editors to the bottom of the paint
        // stack, a picker or a form painted OVER an editor while the editor was
        // still clicked first. Clicking a picker row in its leftmost columns hit
        // the editor's tab rail underneath: the selection did not move, the click
        // looked dead, and the covered editor silently changed tab. The same
        // ordering is how clicking SOURCE while typing a Name orphaned the DETAIL
        // buffer, which needed its own repair.
        if self.modal_open() {
            return;
        }
        // The config editor's own controls: the tab rail, SAVE, RUN, the
        // interval field, the source caret and the rows of an open list. Before
        // the pane hit test below, because they are drawn OVER the pane they
        // belong to — reached the other way round, every one of them would be
        // swallowed by "focus this leaf" and the editor would stay mouse-dead,
        // which is exactly how it shipped.
        if self.config_click(col, row) {
            return;
        }
        // 1. The root tab strip.
        // From the END: strips are pushed in draw order and a nested one is drawn
        // after the strip that contains it, so the last match is the innermost.
        if let Some(&(.., id)) = self
            .tab_hits
            .iter()
            .rev()
            .find(|&&(x0, x1, y, _)| row == y && col >= x0 && col <= x1)
        {
            // By ID, anywhere in any layer — a nested strip's titles are drawn
            // and must therefore be clickable. Resolving against the root's
            // children alone was correct only while the root's was the only
            // strip the app knew about.
            for i in 0..=self.floats.len() {
                let layer = if i == 0 {
                    &mut self.tree
                } else {
                    &mut self.floats[i - 1].tile
                };
                if layer.focus_container(id) {
                    self.float_focus = (i > 0).then(|| i - 1);
                    self.dirty = true;
                    break;
                }
            }
            return;
        }
        // 2. A leaf: focus the pane; a content click also reaches the widget.
        //
        // From the END. `leaf_hits` is appended in draw order and draw order IS
        // z-order, so the last hit containing the point is the topmost pane.
        // Taken from the front, a click in a float's body focused the TILED pane
        // behind it — the click went to a pane the operator could not see.
        let Some(hit) = self
            .leaf_hits
            .iter()
            .rev()
            .copied()
            .find(|h| rect_contains(h.outer, col, row))
        else {
            return;
        };
        // Was this pane already focused? (focus_leaf returns true whenever it
        // *finds* the leaf, not only when focus changes — so compare explicitly.)
        let was_focused = self.focused_pane().map(Tile::id) == Some(hit.id);
        // And focus it in ITS OWN layer.
        self.focus_pane(hit.id);
        if !was_focused {
            // Focus moved to this pane — a click here is a fresh first click,
            // not the tail of a double-click begun on the previously-focused one.
            self.last_click = None;
        }
        if rect_contains(hit.inner, col, row) {
            let (dx, dy) = (col - hit.inner.x, row - hit.inner.y);
            let (_, _) = (dx, dy);
            // A second click on the same row within the window activates it
            // (Enter) — e.g. records opens the edit form.
            let now = Instant::now();
            let double = self.last_click.is_some_and(|(lid, ldy, t)| {
                lid == hit.id && ldy == dy && now.duration_since(t) < DOUBLE_CLICK
            });
            if double {
                // WAS: the widget's chance to handle the activation. Nothing
                // owns a pane's interior yet, so a double click only clears
                // the click memo. A `View` gets first refusal here.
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
        // Over the help page the wheel SCROLLS it. Dismissing on a scroll made
        // the page unreadable by the most natural way to read it — and a
        // reference closes when you say so, not when you touch it.
        if self.help {
            const STEP: usize = 3;
            self.help_scroll = if up {
                self.help_scroll.saturating_sub(STEP)
            } else {
                self.help_scroll.saturating_add(STEP)
            };
            self.dirty = true;
            return;
        }
        if self.modal_open() {
            return;
        }
        if let Some(&(.., id)) = self
            .tab_hits
            .iter()
            .rev()
            .find(|&&(x0, x1, y, _)| row == y && col >= x0 && col <= x1)
        {
            // Cycle the strip the pointer is OVER. Cycling the root regardless
            // was right only while the root's was the sole clickable strip; with
            // nested ones collected it would have scrolled a strip somewhere
            // else on screen.
            let delta = if up { -1 } else { 1 };
            for i in 0..=self.floats.len() {
                let layer = if i == 0 {
                    &mut self.tree
                } else {
                    &mut self.floats[i - 1].tile
                };
                if layer.cycle_container_of(id, delta) {
                    self.float_focus = (i > 0).then(|| i - 1);
                    break;
                }
            }
            self.dirty = true;
            return;
        }
        if let Some(hit) = self
            .leaf_hits
            .iter()
            .rev()
            .copied()
            .find(|h| rect_contains(h.inner, col, row))
        {
            // The widget did not take it — it has no grid to scroll. Scroll the
            // PANE instead, so the wheel works over every widget rather than
            // only the grid-backed ones. Without this the wheel was dead over
            // account, flow, detail and plugins, and their content was cut to
            // the pane height with no way to reach the rest.
            self.scroll_pane(hit.id, up);
        }
    }

    /// Move a pane's own scroll offset, clamped to what the pane has to show.
    ///
    /// Clamped HERE rather than only at render, so the stored offset cannot
    /// wander past the end while the wheel keeps turning — a pane that then
    /// needed twenty scrolls back before it moved would read as stuck.
    ///
    /// **`content_rows` is 0 for every pane while there is no data layer**, so
    /// `max` is 0 and the wheel is inert — correctly, since a pane currently
    /// draws one line. When panes draw rows again this reads the row count and
    /// the clamp starts doing its job; the arithmetic below is what it was.
    fn scroll_pane(&mut self, id: u64, up: bool) {
        const STEP: usize = 3;
        let rows = self.content_rows(id);
        let height = self
            .leaf_hits
            .iter()
            .find(|h| h.id == id)
            .map(|h| h.inner.height as usize)
            .unwrap_or(0);
        let max = rows.saturating_sub(height);
        let cur = self.pane_scroll.get(&id).copied().unwrap_or(0);
        let next = if up {
            cur.saturating_sub(STEP)
        } else {
            (cur + STEP).min(max)
        };
        if next != cur {
            self.pane_scroll.insert(id, next);
            self.dirty = true;
        }
    }

    /// How many rows the pane's body would draw if the viewport were unbounded.
    ///
    /// The one place that answers it, so the wheel's clamp and the scrollbar
    /// cannot disagree about how far down a pane goes. Zero for every pane
    /// while the data layer is missing — a body is currently one placeholder
    /// line, which always fits.
    fn content_rows(&self, _id: u64) -> usize {
        0
    }

    /// Merge `config`'s keys into the leaf's widget config and persist the tree.
    /// The live widget instance already reflects the change (it mutated itself);
    /// this writes it through so it survives a reload.
    /// The leaf with this id, if it is still in the tree.
    fn leaf_by_id(t: &Tile, id: u64) -> Option<&Tile> {
        match t {
            Tile::Leaf { id: lid, .. } if *lid == id => Some(t),
            Tile::Split { children, .. } => children.iter().find_map(|c| Self::leaf_by_id(c, id)),
            Tile::Leaf { .. } => None,
        }
    }

    /// Open the widget picker for a pending placement.
    ///
    /// The list comes from [`super::super::widget::kind::catalog`] and nowhere else — that is
    /// the one place a pane kind is declared, and it is the seam the node
    /// registry replaces. A picker that built its own list is how a kind comes
    /// to be placeable but unreachable by name, or named by a command and
    /// missing from the picker.
    fn open_picker(&mut self, place: Place) {
        let items: Vec<String> = super::super::widget::kind::catalog()
            .iter()
            .map(|k| k.name.to_string())
            .collect();
        self.picker = Some(Picker {
            items,
            sel: 0,
            top: 0,
            place,
            query: String::new(),
        });
    }

    /// Keys while the picker is open: type to filter, ↑/↓ move, Enter places,
    /// Esc cancels.
    ///
    /// Takes the whole EVENT, not just the code. The picker is a text prompt
    /// now, and given the code alone every control chord arrives stripped of
    /// its modifier — which is how `Ctrl-W` comes to type a `w` into a search
    /// box instead of clearing a word from it.
    ///
    /// `j`/`k` no longer move the cursor: they are LETTERS the operator is
    /// typing (`records:`… needs its `k`). The arrows move it, and `Ctrl-N`/
    /// `Ctrl-P` do too — the same keys the `:` line and the finder use, because
    /// this is the same shape of thing.
    fn picker_key(&mut self, k: &KeyEvent) {
        use crossterm::event::KeyCode;
        let Some(picker) = &mut self.picker else {
            return;
        };
        let chord = Chord::from_event(k);
        let n = picker.matches().len();
        let down = chord.code == KeyCode::Down || (chord.ctrl && chord.code == KeyCode::Char('n'));
        let up = chord.code == KeyCode::Up || (chord.ctrl && chord.code == KeyCode::Char('p'));
        if down {
            picker.sel = if n == 0 { 0 } else { (picker.sel + 1) % n };
            return;
        }
        if up {
            picker.sel = if n == 0 { 0 } else { (picker.sel + n - 1) % n };
            return;
        }
        match chord.code {
            KeyCode::Esc => self.picker = None,
            KeyCode::Enter => {
                let Some(kind) = picker.matches().get(picker.sel).map(|(k, _)| k.to_string())
                else {
                    // Nothing matched: say so rather than closing on a query
                    // the operator is still editing.
                    self.say("nothing matched", Severity::Warn);
                    return;
                };
                let place = picker.place;
                self.picker = None;
                let spec = spec_from_pick(&kind);
                // Into the layer that has FOCUS. These were the last three
                // window verbs still addressing `self.tree` directly: adding a
                // pane while working in a float put it behind the float, in the
                // tiling layer, where the operator was not looking — and a
                // float holding one pane can hold two, which is what makes it
                // worth splitting.
                // Read before the mutable borrow: `add` acts on the SELECTED
                // container, like every other container verb.
                let sel = self.selected;
                let layer = self.focused_layer_mut();
                match place {
                    Place::Add => layer.add_widget(sel, spec),
                    Place::SplitRows => layer.wrap_split(sel, SplitLayout::Rows, spec),
                    Place::SplitCols => layer.wrap_split(sel, SplitLayout::Cols, spec),
                }
            }
            // The shared line editor, so this search box answers `Ctrl-W` and
            // `Ctrl-U` exactly as every other prompt in the console does.
            _ => {
                if super::super::paint::ui::edit_end(&mut picker.query, chord) {
                    // The selection indexes the FILTERED list, so it has to go
                    // back to the top when the filter changes or it would point
                    // at whatever now happens to sit at that position.
                    picker.sel = 0;
                }
            }
        }
    }

    /// Run an action by name, as a keybinding would.
    ///
    /// For the actions that ship UNBOUND — `split-rows`/`split-cols` split and
    /// place via the picker, which no default key does since `alt-s`/`alt-v`
    /// became layout-only. They remain bindable, so they remain tested.
    #[cfg(test)]
    fn run_action_for_test(&mut self, name: &str) {
        self.do_action(name, None);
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
            // A float is not laid out by a parent, so the tree's resize verbs
            // have nothing to act on. Same keys, same mode; the LAYER with
            // focus decides what they mean.
            "grow-width" if self.float_focus.is_some() => {
                let _ = self.move_float(0, 0, n * 20, 0);
            }
            "shrink-width" if self.float_focus.is_some() => {
                let _ = self.move_float(0, 0, -(n * 20), 0);
            }
            "grow-height" if self.float_focus.is_some() => {
                let _ = self.move_float(0, 0, 0, n * 20);
            }
            "shrink-height" if self.float_focus.is_some() => {
                let _ = self.move_float(0, 0, 0, -(n * 20));
            }
            "grow-width" => drop(self.tree.resize_focused(Dir::Right, step)),
            "shrink-width" => drop(self.tree.resize_focused(Dir::Right, -step)),
            "grow-height" => drop(self.tree.resize_focused(Dir::Down, step)),
            "shrink-height" => drop(self.tree.resize_focused(Dir::Down, -step)),
            "focus-left" => drop(self.focused_layer_mut().focus_dir(Dir::Left)),
            "focus-right" => drop(self.focused_layer_mut().focus_dir(Dir::Right)),
            "focus-up" => drop(self.focused_layer_mut().focus_dir(Dir::Up)),
            "focus-down" => drop(self.focused_layer_mut().focus_dir(Dir::Down)),
            "move-left" if self.float_focus.is_some() => {
                let _ = self.move_float(-(n * 20), 0, 0, 0);
            }
            "move-right" if self.float_focus.is_some() => {
                let _ = self.move_float(n * 20, 0, 0, 0);
            }
            "move-up" if self.float_focus.is_some() => {
                let _ = self.move_float(0, -(n * 20), 0, 0);
            }
            "move-down" if self.float_focus.is_some() => {
                let _ = self.move_float(0, n * 20, 0, 0);
            }
            "move-left" => {
                let sel = self.selected;
                let _ = self.focused_layer_mut().move_focused(sel, Dir::Left);
            }
            "move-right" => {
                let sel = self.selected;
                let _ = self.focused_layer_mut().move_focused(sel, Dir::Right);
            }
            "move-up" => {
                let sel = self.selected;
                let _ = self.focused_layer_mut().move_focused(sel, Dir::Up);
            }
            "move-down" => {
                let sel = self.selected;
                let _ = self.focused_layer_mut().move_focused(sel, Dir::Down);
            }
            // split/add open the widget picker; the chosen kind is placed.
            "split-rows" => self.open_picker(Place::SplitRows),
            "split-cols" => self.open_picker(Place::SplitCols),
            "add" => self.open_picker(Place::Add),
            "add-grid" => self.add_data_grid(),
            "close" => self.close_focused_pane(),
            "equalize" => drop(self.focused_layer_mut().equalize_focused()),
            // The FLOAT branch, like `grow-width`/`shrink-height` above: these
            // grew a tiled pane hidden behind the float instead of the float the
            // operator was looking at.
            "resize-grow" if self.float_focus.is_some() => {
                let _ = self.move_float(0, 0, n * 20, 0);
            }
            "resize-shrink" if self.float_focus.is_some() => {
                let _ = self.move_float(0, 0, -(n * 20), 0);
            }
            "resize-grow" => drop(self.tree.resize_focused(Dir::Right, step)),
            "resize-shrink" => drop(self.tree.resize_focused(Dir::Right, -step)),
            // i3's `layout toggle split`: swap the container's orientation.
            "layout-toggle-split"
            | "layout-tabbed"
            | "layout-stacked"
            | "layout-rows"
            | "layout-cols"
                if self.focused_layer().parent_is_fixed(self.selected) =>
            {
                // Refused, and it SAYS so. A fixed container that silently
                // ignored the key would read as a broken key rather than as a
                // container the operator chose to pin.
                self.say(
                    "this container is fixed — `:dynamic` to unpin it",
                    Severity::Warn,
                );
            }
            "layout-toggle-split" => {
                let sel = self.selected;
                let _ = self.focused_layer_mut().toggle_parent_split(sel);
            }
            // i3's `floating toggle` and `focus mode_toggle`.
            "focus-parent" => self.focus_parent(),
            "focus-child" => self.focus_child(),
            // OUT and IN, the two motions the scope stack is made of. `o`/`i`
            // at any console-owned level, and the same verbs the `$mod-a`/`$mod-A`
            // pair used to spell.
            // OUT one level — `focus_parent`, from every level.
            //
            // From PANE that lands on the pane's GRANDparent, skipping the
            // container the pane sits in, and that is deliberate. With nothing
            // selected the console already acts on the pane's own container:
            // `add_widget` places into it, the layout verbs reshape it. So the
            // first `o` has to widen BEYOND it or it would select what was
            // already in effect and change nothing an operator can see.
            //
            // This was briefly "select the pane's own parent", on the reading
            // that `o` should step exactly one container per press. It reads
            // well and it is wrong: the step is one level of SELECTION, and the
            // pane's own container is level zero.
            // ─── THE WIDGET'S OWN VERBS ────────────────────────────────────
            //
            // Reached only from mode `widget`, which `level()` returns only
            // while an operator has stepped in. `n` is the trie's count, so
            // `3j` moves three rows and `2dd` is not a thing anyone has to
            // implement separately.
            "row-down" => self.move_row(n as isize),
            "row-up" => self.move_row(-(n as isize)),
            // A PAGE is the pane's own height, which the grid knows because
            // the walk hands it the area it drew into. `n` pages, so `3^d` is
            // three screenfuls.
            "row-page-down" => self.move_page(n as isize),
            "row-page-up" => self.move_page(-(n as isize)),
            "row-first" => self.move_row(isize::MIN),
            "row-last" => self.move_row(isize::MAX),
            "row-actions" => self.open_row_actions(),
            "col-left" => self.move_col(-(n as isize)),
            "col-right" => self.move_col(n as isize),
            "col-delete" => self.column_op(ColumnOp::Delete),
            "col-yank" => self.column_op(ColumnOp::Yank),
            "col-paste-after" => self.column_op(ColumnOp::PasteAfter),
            "col-paste-before" => self.column_op(ColumnOp::PasteBefore),
            "col-undo" => self.column_op(ColumnOp::Undo),
            "visual" => self.toggle_visual(),
            "level-out" => self.focus_parent(),
            "level-in" => match self.selected {
                Some(_) => self.focus_child(),
                // Below PANE the levels belong to the WIDGET. A pane that draws
                // rows has some; one that does not says so, because "i does
                // nothing" and "there is nothing to enter" are different facts
                // and only one of them is a bug.
                None => self.enter_widget(),
            },
            // Esc at CONTAINER drops the selection entirely rather than
            // stepping down one: `i` is the step down, and an Esc that took
            // several presses to leave a deep selection would be the unbounded
            // unwinding the breadcrumb exists to bound.
            "level-clear" => {
                self.selected = None;
                self.say("selection cleared", Severity::Info);
            }
            "select-left" => self.select_dir(super::tile::Dir::Left),
            "select-right" => self.select_dir(super::tile::Dir::Right),
            "select-up" => self.select_dir(super::tile::Dir::Up),
            "select-down" => self.select_dir(super::tile::Dir::Down),
            // i3's `fullscreen toggle`.
            // Configure the FOCUSED pane — captured HERE, once, and pinned for
            // the editor's lifetime. Which pane is being configured is decided
            // at the moment it opens and never again; see
            // [`App::config_target`].
            //
            // Toggles: the key that opens it closes it, which is what an
            // operator expects of a panel bound to one chord. The CLOSING half
            // is answered inside the `Owner::Form` arm, since the editor is a
            // modal and no chord reaches this table while it is open.
            // PLACE a config widget beside the focused pane, targeting it.
            //
            // It is a pane now, not an overlay, so this is `add` with the kind
            // decided — the same path `$mod-Enter` takes for a table. Toggling
            // still works because the second press finds the editor already
            // open and closes its pane, which is what closing a pane means for
            // every other widget too.
            // Toggled against the FOCUSED pane, not against a global slot.
            // Asked of the slot, a second `$mod-c` closed whichever editor
            // happened to hold it — so with two config panes placed, the key
            // pressed on one of them shut the other, and the operator watched a
            // pane they were not looking at disappear.
            "config" => match self.focused_config().map(|c| c.pane) {
                Some(pane) => {
                    // Already focused — `focused_config` is what said so — but
                    // gone through anyway, so the editor's pane closes by the
                    // one path every other pane closes by rather than a private
                    // one. Its state is reaped by `reconcile_configs`.
                    if self.focused_layer_mut().focus_leaf(pane) {
                        self.close_focused_pane();
                    }
                    self.say("config closed", Severity::Info);
                }
                None => match self.focused_pane().map(Tile::id) {
                    Some(target) => {
                        self.tree
                            .add_widget(self.selected, super::tile::WidgetSpec::new("config"));
                        match self.focused_pane().map(Tile::id) {
                            Some(pane) => {
                                // Inserted HERE rather than left to
                                // `reconcile_configs`, which would default the
                                // target to the editor's own pane. `$mod-c`
                                // means "configure what I am looking at", and
                                // this is the one moment that pane is still
                                // known — the placement has already moved the
                                // focus onto the editor.
                                self.configs.insert(pane, ConfigEdit::new(pane, target));
                                self.dirty = true;
                            }
                            None => self.say("could not place the editor", Severity::Warn),
                        }
                    }
                    None => self.say("nothing focused to configure", Severity::Warn),
                },
            },
            "fullscreen" => {
                self.fullscreen = !self.fullscreen;
                self.say(
                    if self.fullscreen {
                        "fullscreen — A-f to come back"
                    } else {
                        "fullscreen off"
                    },
                    Severity::Info,
                );
                self.dirty = true;
            }
            "float-toggle" => self.toggle_floating(),
            "float-focus" => self.cycle_float_focus(),
            "layout-tabbed" => {
                let sel = self.selected;
                let _ = self
                    .focused_layer_mut()
                    .set_parent_layout(sel, SplitLayout::Tabbed);
            }
            "layout-stacked" => {
                let sel = self.selected;
                let _ = self
                    .focused_layer_mut()
                    .set_parent_layout(sel, SplitLayout::Stacked);
            }
            // Set the container's orientation OUTRIGHT, rather than toggling it
            // (`layout-toggle-split`) or adding a pane while doing it
            // (`split-rows`/`split-cols`, which open the picker). Arranging what
            // is already there and putting something new there are two acts, and
            // one key should not be both.
            "layout-rows" => {
                let sel = self.selected;
                let _ = self
                    .focused_layer_mut()
                    .set_parent_layout(sel, SplitLayout::Rows);
            }
            "layout-cols" => {
                let sel = self.selected;
                let _ = self
                    .focused_layer_mut()
                    .set_parent_layout(sel, SplitLayout::Cols);
            }
            "tab-next" => self.cycle_root_tab(1),
            "tab-prev" => self.cycle_root_tab(-1),
            // Anything not a tree verb falls through to the COMMAND registry,
            // so `{"keys": "/", "action": "search"}` binds a key to exactly the
            // code path `:search` runs. One behaviour, two ways to reach it.
            // An action naming nothing at all is reported rather than ignored,
            // or a typo in keybindings.json would be a key that silently does
            // nothing.
            // An action may carry ARGUMENTS, exactly as typed on the `:` line:
            // `{"action": "rename tab"}` runs `:rename tab`. Without this a
            // command taking a subcommand would need a second command per
            // spelling purely so a key could name it.
            other => {
                let mut parts = other.split_whitespace();
                let verb = parts.next().unwrap_or(other);
                let rest: Vec<&str> = parts.collect();
                match super::super::input::command::resolve(verb) {
                    // `run_action`, not `run_command(c.name)` — passing the
                    // resolved NAME back through the parser throws the
                    // arguments away, so `alt-3` ran `:workspace` with nothing
                    // after it and answered with a usage line, and `g ,`
                    // ("rename tab") fell to `rename`'s default and renamed the
                    // PANE. Both halves of "one behaviour, two ways to reach
                    // it" have to hand over the same `rest`.
                    Some(c) => self.run_action(c, &rest),
                    None => self.say(
                        format!("binding '{other}' names no action or command"),
                        Severity::Warn,
                    ),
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
        // FIRST, before anything reads who owns the keyboard. The status bar
        // names the owner, and `Owner::Form` is "the focused pane is a config
        // pane with state" — a config pane that arrived with a layout file has
        // none until this runs, so reconciling further down left the bar saying
        // nothing was typing for the frame in which it plainly was.
        self.reconcile_configs();
        f.render_widget(
            ratatui::widgets::Block::default().style(self.theme.base()),
            f.area(),
        );
        // THE SAFETY ALARM IS UNWIRED, not removed.
        //
        // It rode in the status bar where it OUTRANKS the ordinary message
        // rather than queueing behind it — un-dismissable and always on screen —
        // and it read four conditions: the kill switch, an armed live broker, an
        // unreachable server and stale data. All four came from the data layer,
        // so there is nothing to read. The SLOT stays, and it stays outranking,
        // because the replacement has to fill it: an alarm that queues behind an
        // ordinary status message is an alarm nobody sees.
        let alarm: Option<&str> = None;
        // Bottom chrome, from the outside in: the status bar is always there,
        // the `:` line appears under it, and the drawer grows upward off it.
        let [body, bar, cmd] = Layout::vertical([
            Constraint::Fill(1),
            Constraint::Length(1),
            Constraint::Length(u16::from(self.cmdline.is_some())),
        ])
        .areas(f.area());

        // Tab hit boxes are collected BY THE WALK now — see `Ctx::tabbing` —
        // so every strip it draws is clickable, not only the root's.
        self.tab_hits.clear();
        self.leaf_hits.clear();
        self.config_hits.clear();
        // Read BEFORE the render context takes `store` mutably. FULLSCREEN draws
        // the focused pane alone, filling the body — no siblings, no workspace
        // strip. The status bar is outside `body` and stays, which is what i3
        // does with its own bar: the one row saying what is going on is never
        // what a zoom takes away.
        let zoomed = self
            .fullscreen
            .then(|| self.focused_layer().focused_leaf().map(Tile::id))
            .flatten();
        // Read before the borrow: `container_path` walks the tree, and `Ctx`
        // takes it mutably.
        //
        // Compared by IDENTITY, not by presence. `container_at` deliberately
        // falls back to the focused pane's parent when the selection has
        // expired, so `is_some()` only asked whether an id was still stored —
        // and the frame was then painted around the FALLBACK container, one the
        // operator never selected. Move focus out of a selection and the double
        // frame followed you to your new pane's parent, which also happens to be
        // where the next `:theme` would write.
        //
        // Resolved through `focused_layer`, not `self.tree`: a container
        // selected inside a FLOAT lives outside the tiling tree, so searching
        // the tree found the fallback container, the identity filter rejected
        // it, and the frame was drawn nowhere — while `level()` still returned
        // `container` and bare `h/j/k/l` still moved the selection. That is a
        // mode with nothing on screen to say it is on, which is the exact thing
        // `Ctx::selected` exists to prevent. `alt-space` on a selected
        // container reaches it in one keystroke.
        let selected = self
            .focused_layer()
            .container_at(self.selected)
            .map(Tile::id)
            .filter(|id| Some(*id) == self.selected);
        // Read BEFORE the walk borrows `self` mutably. A cursor is drawn LIVE
        // only when a pane really has the keyboard: a marker saying the arrows
        // will move it, in a pane an overlay has taken the keys from, is a lie
        // the operator acts on.
        self.reconcile_pane_state();
        self.reconcile_grids();
        self.reconcile_row_menu();
        self.reconcile_topic_pick();
        self.reconcile_entered();
        // Read BEFORE the walk borrows `self`, like `rows_live` below.
        let entered_pane = self.inside();
        let rows_live = matches!(
            self.input_owner(),
            Owner::None | Owner::RowMenu | Owner::RowForm
        );
        // ONE lock for the whole walk. Cloned first so the guard does not borrow
        // `self` — every other field the walk needs is borrowed mutably below.
        let bus = std::sync::Arc::clone(&self.bus);
        let feed = bus.lock().ok();
        let mut cx = super::render::Ctx::new(self.theme, &mut self.leaf_hits)
            .renaming(self.focus.rename())
            .scrolled(&self.pane_scroll)
            .selecting(selected)
            .tabbing(&mut self.tab_hits);
        if let Some(f) = feed.as_deref() {
            cx = cx.feeding(f);
        }
        // The cursor is drawn LIVE only when a pane really has the keyboard: a
        // marker that says the arrows will move it, in a pane an overlay has
        // taken the keys from, is a lie the operator acts on.
        cx = cx.rows_of(
            self.row_menu.as_ref(),
            self.topic_pick.as_ref(),
            entered_pane,
            &self.grids,
            rows_live,
        );
        // The tiling layer first, then the floating one ON TOP of it. Drawing
        // order IS z-order, and `leaf_hits` is appended in the same order, so a
        // click resolved from the END finds the topmost float before the pane
        // it covers.
        // FULLSCREEN draws the focused pane alone, filling the body — no
        // siblings, no workspace strip. The status bar is outside `body` and
        // stays, which is what i3 does with its own bar: the one row that says
        // what is going on is never what a zoom takes away.
        let zoom_id = zoomed;
        match zoom_id.and_then(|id| self.tree.at_path(&self.tree.path_of(id)?)) {
            Some(leaf) => render_tree(f, body, leaf, true, &mut cx),
            None => render_tree(f, body, &self.tree, self.float_focus.is_none(), &mut cx),
        }
        self.last_body = Some(body);
        self.float_rects.clear();
        for (i, fl) in self.floats.iter().enumerate() {
            let rect = fl.place.to_rect(body);
            self.float_rects.push(rect);
            // Cleared first: a float that blended with the pane underneath
            // would read as corruption rather than as a window over it. And
            // repainted with the console's OWN ground in the same call — `Clear`
            // resets to the TERMINAL's default, so a float showed the terminal's
            // background wherever its panes did not reach: between them, under
            // the tab strip, in the border's gaps. It did not match the app
            // because it was not painted by the app.
            //
            // `base`, not `panel`: a float holds the same PANES the tiling layer
            // does, so its ground is the page's. A lifted one would make the
            // same widget read differently for having been floated.
            super::super::paint::ui::clear_to(f, rect, self.theme.base());
            render_tree(f, rect, &fl.tile, self.float_focus == Some(i), &mut cx);
            // The resize grip, drawn on the header's right end. An invisible
            // handle is one nobody finds — and without it the top-right corner
            // behaves differently from the rest of the header for no reason the
            // operator can see.
            if rect.width > GRIP_W + 2 {
                // The glyph is a THEME TOKEN — see `Theme::grip`. Which mark
                // reads as "grab here" depends on the font in front of the
                // operator, and it has been wrong twice from here.
                //
                // Drawn across the whole GRIP_W the hit test claims, so the
                // handle you can see is the handle you can grab — the last
                // column was drawn while the last TWO were hittable, which is a
                // target half of which was invisible.
                let x = rect.x + rect.width - GRIP_W;
                f.render_widget(
                    Paragraph::new(Line::from(ratatui::text::Span::styled(
                        super::super::paint::text::pad(
                            &self.theme.grip.to_string(),
                            GRIP_W as usize,
                            true,
                        ),
                        if self.float_focus == Some(i) {
                            self.theme.focus()
                        } else {
                            self.theme.muted()
                        },
                    ))),
                    Rect::new(x, rect.y, GRIP_W, 1),
                );
            }
        }

        // **RELEASE THE BUS**, the moment the walk that needed it is done.
        //
        // Everything after this — the config panes, the overlays, the status
        // bar — must be able to ask the bus a question of its own.
        // `focused_context` does exactly that, to put the widget level on the
        // breadcrumb, and a `std::sync::Mutex` is NOT reentrant: holding the
        // guard across it deadlocked the render thread against ITSELF, which in
        // a test looks like a hang with no output and in the console looks like
        // a frozen terminal.
        //
        // Dropping it here is also right on its own terms: a reader thread is
        // blocked for exactly as long as this guard lives, and it has no
        // business being held across work that never reads a point.
        drop(feed);

        // **THE GRID THAT HOLDS THE STATE IS THE GRID THAT GETS MEASURED.**
        //
        // The walk draws a CLONE of each grid so it can tell it the pane's size
        // without a mutable borrow, and the measurement died with the clone:
        // the stored grid — the one every key acts on — had `area_h == 0`
        // forever, so its `body_h()` was 1. Its vertical window was a one-row
        // slot the cursor could never leave, and `Ctrl-d`/`PageDown` paged by
        // exactly one row. Handed over here, from the same walk that drew it,
        // so the next key resolves against the pane the operator is looking at.
        for (id, body) in self
            .leaf_hits
            .iter()
            .filter_map(|h| h.body.map(|b| (h.id, b)))
            .collect::<Vec<_>>()
        {
            if let Some((_, g)) = self.grids.get_mut(&id) {
                g.set_area(body.width, body.height);
            }
        }

        // --- the which-key drawer, growing upward off the status bar ---------
        // It is up when the spacebar asked for it, and also whenever a key
        // sequence is mid-build — a prefix you have started IS a question about
        // what comes next, and the drawer is the answer.
        // ONE cap and ONE anchor for everything that uses the bottom edge, so a
        // plugin's panel is the same size and in the same place as the built-in
        // overlay. Both were computed at their own call sites before, which is
        // how the same drawer came to be a quarter of the screen in one place
        // and three quarters in another.
        let cap = super::chrome::drawer_cap(body.height, self.theme.drawer_pct);
        if self.drawer || self.pending.is_active() {
            // The LEVEL, so the drawer lists the bare keys that actually fire
            // here. At the raw mode it showed none of the vi half of the hybrid.
            let entries = self.keymap.which_key_entries(&self.level(), &self.pending);
            let want = super::chrome::drawer_height(&entries, body.width, cap);
            let area = super::chrome::drawer_rect(body, bar.y, want);
            if area.height > 0 {
                let prefix = self
                    .pending
                    .chords
                    .iter()
                    .map(Chord::display)
                    .collect::<Vec<_>>()
                    .join(" ");
                super::chrome::render_drawer(f, area, &self.theme, &entries, &prefix, cap);
            }
        } else if let Some(panel) = &self.panel {
            // A widget's own panel — the same surface, yielded to which-key
            // while that is up, because which-key is an answer to a key the
            // operator is holding down RIGHT NOW and cannot wait.
            let want = super::chrome::panel_height(panel, cap);
            let area = super::chrome::drawer_rect(body, bar.y, want);
            super::chrome::render_panel(f, area, &self.theme, panel);
        }

        // --- the status bar: always drawn ------------------------------------
        // An alarm outranks whatever the console last said. A "saved" sitting
        // where "LIVE BROKER ARMED" should be is the one failure mode this
        // chrome exists to prevent.
        let (msg, sev) = self.status();
        // The alarm travels as ITSELF, not in the message slot. Passed as the
        // message it inherited the message's place in the bar's width budget,
        // which is last — so on a narrow row it was truncated to nothing while
        // the decorative widget-kind group kept its full width.
        let (message, severity) = (msg, sev);
        let progress = self.progress_view();
        // Asked of the ONE precedence list, not re-derived: `input_owner` is
        // already the answer to "who has the keyboard", and a second opinion
        // here is how the bar comes to disagree with `handle_key`.
        let typing_label = self.input_owner().typing().map(str::to_string);
        // Cleared only if the message was actually DRAWN — being SEEN is what ends
        // the contest, and `render_status` is the only thing that knows whether
        // there was room. Clearing it unconditionally made the whole arbitration
        // inert exactly when it mattered: with an alarm up the message used to be
        // suppressed entirely, so every message was marked read while nothing was
        // on screen, `bury` never ran, and `status:overwritten` stayed empty.
        let said = super::chrome::render_status(
            f,
            bar,
            &self.theme,
            &super::chrome::Status {
                progress: progress.as_ref(),
                mode: &self.mode,
                // WHAT HAS THE KEYBOARD, when something does — beside the mode
                // block, in full. The one place an operator already looks to
                // find out what their keys will do.
                typing: typing_label.as_deref(),
                context: self.focused_context(),
                message,
                severity,
                alarm,
                widget: self.focused_kind(),
                // The SELECTED container's, or the focused pane's parent when
                // nothing is selected — `container_at`'s own rule, so the glyph
                // names the container the layout keys will act on.
                layout: self
                    .focused_layer()
                    .parent_layout(self.selected)
                    .map(super::tile::SplitLayout::glyph),
                clock: chrono::Local::now().format("%H:%M").to_string(),
            },
        );
        if said {
            self.line_fresh = false;
        }

        // --- the overlays ----------------------------------------------------
        // Painted from `Owner::ALL`, reversed: least-important first, so
        // whoever has the KEYBOARD ends up on top. This used to be a hand-kept
        // sequence of `if …is_some()` calls whose order was the z-order, sitting
        // beside a precedence list it never read — and the two disagreed.
        // EVERY CONFIG PANE, each from ITS OWN state.
        //
        // The editor used to be a centred float drawn OVER the pane it edits,
        // positioned from `leaf_hits`, which tied "is the editor visible" to
        // "was that pane painted this frame". Fullscreen another pane, or switch
        // workspace, and the editor had nowhere to land — so it closed itself
        // mid-edit, and the only alternative on offer was worse: an
        // [`Owner::Form`] that holds the keyboard while drawing nothing is a
        // frozen console. It is a widget in a pane now, so the tiling layer
        // answers where it lives, what covers it and how it closes.
        //
        // ONE loop, where there were two. The second was a special case that
        // drew every config pane the single slot did not hold — from a
        // hard-coded default, with no cursor and no keyboard, because there was
        // no state for it to draw from. Two loops meant two answers to what a
        // config pane looks like, and the difference between them was invisible:
        // an operator could not tell the live editor from the dead one until
        // they pressed a key and nothing happened. With state per pane there is
        // nothing left for the special case to do.
        //
        // After the tree and the floats, before the overlays, so the command
        // line, the palette and the help page all still draw on top.
        //
        // A pane may be off screen (another workspace, behind a fullscreen) —
        // it is simply not in `leaf_hits`, so nothing draws and nothing closes:
        // it comes back with its workspace. NOT a `return`, either. Bailing out
        // of the whole render here skipped every overlay below — the help page,
        // the palette and the command line — for as long as the pane was away.
        let focused_pane = self.focused_pane().map(Tile::id);
        // THE NODES ON OFFER, built once for every config pane on screen: the
        // registry's list, with what each one is beside it.
        let node_menu = self.node_menu();
        let sites: Vec<(u64, ratatui::layout::Rect)> = self
            .leaf_hits
            .iter()
            .filter(|h| self.configs.contains_key(&h.id))
            .map(|h| (h.id, h.outer))
            .collect();
        for (pane, rect) in sites {
            // The TARGET may have gone away under the editor — closed, or its
            // workspace deleted — while the editor's own pane is still right
            // there. Fall back to configuring itself rather than drawing a form
            // over a `Null` config: an empty editor reads as a pane with no
            // settings instead of one whose subject is gone, and every write
            // through `set_leaf_config` would silently land nowhere.
            let mut target = self.configs.get(&pane).map_or(pane, |c| c.target);
            if self.pane_config(target).0.is_empty() {
                target = pane;
                if let Some(c) = self.configs.get_mut(&pane) {
                    c.target = pane;
                    c.row = 0;
                    c.scroll = 0;
                }
            }
            let (title, config) = self.pane_config(target);
            // WHAT THE NODE DECLARES, and what has been answered — the two
            // halves the PARAMS tab renders. Both come from outside the pane:
            // the manifest from the bus, the answers from the database.
            let (node_params, node_values) = self.node_settings(&config);
            let actions = self.pane_actions(target);
            // Its OWN cursor, not the focused editor's: every editor marks a row
            // of the list it is actually showing, or the marker sits on a record
            // the operator never selected and `d` deletes that one.
            let selection = self.config_selection_of(pane);
            let focused = Some(pane) == focused_pane;
            let Some(c) = self.configs.get(&pane) else {
                continue;
            };
            // WHICH NODE this pane configures — the target's own `node`/`topic`
            // answer. `None` is the empty state: one dropdown, and every tab
            // below it derived from what gets chosen.
            let node = super::super::widget::feed::node_of(&config);
            let view = super::super::widget::config::View {
                title: &title,
                node: node.as_deref(),
                params: &node_params,
                values: &node_values,
                param_row: self.configs.get(&pane).map_or(0, |c| c.row),
                param_edit: self
                    .configs
                    .get(&pane)
                    .and_then(|c| c.editing.as_ref())
                    .map(|(i, f)| (*i, f.shown(), f.caret().unwrap_or(usize::MAX))),
                pick_node: super::super::widget::kind::takes_a_feed(&title) && node.is_none(),
                nodes: self
                    .configs
                    .get(&pane)
                    .map(|c| &c.nodes)
                    .unwrap_or(&node_menu),
                config: &config,
                picker: &c.picker,
                // WHICH SIDE HAS THE KEYBOARD, and `None` for every editor that
                // does not have it. Exactly one config pane can be focused, so
                // exactly one lights a side — which is what tells the operator
                // where their keys are going when several are on screen.
                side: focused.then_some(c.side),
                response_scroll: 0,
                follow_response: false,
                activity: &[],
                query: None,
                actions: &actions,
                scroll: c.scroll,
                selection,
                follow_selection: c.follow && focused,
                prompt: None,
            };
            let tab = c.tab;
            let hits = super::super::widget::config::render(f, &self.theme, tab, &view, rect);
            // The offset the renderer actually USED, stored back: an offset into
            // a list that has since shrunk snaps to the end instead of showing
            // an empty box.
            //
            // ONLY when it drew. A rect too small for the editor reports no
            // offset rather than an offset of zero, and writing that back threw
            // the operator's position away: shrinking a pane past the minimum
            // and growing it again used to return the editor to the top.
            if let Some(hits) = hits {
                if let Some(c) = self.configs.get_mut(&pane) {
                    c.scroll = hits.body_top;
                }
                // The whole map, not one field of it. Kept per PANE because
                // several config editors can be on screen at once and a click
                // has to reach the one under the pointer — the same rule the
                // keyboard follows through `focused_config`.
                self.config_hits.push((pane, hits));
            }
        }

        for layer in self.overlay_layers() {
            self.render_overlay(f, layer, body, cmd, bar);
        }
    }

    /// Paint one overlay layer. The ORDER is [`App::overlay_layers`]' business.
    fn render_overlay(
        &mut self,
        f: &mut Frame,
        layer: Layer,
        body: ratatui::layout::Rect,
        cmd: ratatui::layout::Rect,
        bar: ratatui::layout::Rect,
    ) {
        match layer {
            // Never reached — it is not an overlay, and `overlay_layers` filters
            // it out. Named rather than wildcarded so a layer added later is a
            // compile error here instead of an overlay that silently never
            // draws, which is one of the two failures this rewrite is about.
            Layer::InPlace => {}
            Layer::CommandLine => {
                if let Some(line) = &self.cmdline {
                    super::chrome::render_cmdline(f, cmd, &self.theme, line);
                    if let Some(c) = &mut self.completion {
                        // Anchored on the STATUS BAR, not on the `:` line below it: the
                        // popup grows upward from the top of the chrome, so it covers
                        // widgets — which are redrawn next frame — and never the mode,
                        // the alarm or the clock.
                        if let Some(area) = super::chrome::popup_area(bar, f.area(), c) {
                            // Report the height back, so the next `Up`/`Down` scrolls
                            // against what was DRAWN rather than against `MAX_ROWS`. The
                            // box is bounded by the space above the `:` line, and only
                            // this call knows how much that was.
                            c.rows = Some(area.height as usize);
                            super::chrome::render_completion(f, area, &self.theme, c);
                        }
                    }
                }
            }
            Layer::Picker => {
                if self.picker.is_some() {
                    self.render_picker(f);
                }
            }
            Layer::Palette => {
                if self.find.is_some() {
                    self.render_find(f, body);
                }
            }
            Layer::Help => {
                if self.help {
                    // `body`, not the whole frame: the overlay rises from the TOP of
                    // the input bar and must never cover it (the operator has to see
                    // what they are typing) nor the danger banner above it (a forced
                    // safety signal that nothing may obscure).
                    self.render_help(f, body);
                }
            }
        }
    }

    /// The find palette: a **centred float**, over the layout it searches.
    ///
    /// Floating rather than the sliding drawer it used to share with which-key.
    /// The two are different acts: which-key is a glance at what is under your
    /// fingers RIGHT NOW, which belongs at the edge beside the status bar, and
    /// the finder is a thing you stop and look at while it covers the work —
    /// which is where every fuzzy finder in every editor puts it. Sharing the
    /// drawer also capped the list at a quarter of the screen, so a layout of
    /// twenty panes showed four of them.
    fn render_find(&mut self, f: &mut Frame, area: ratatui::layout::Rect) {
        use ratatui::text::Line;
        use ratatui::widgets::{Clear, Paragraph};
        let Some(find) = &self.find else { return };
        let matches = self.find_matches();

        // Big enough to be a workspace, bounded so it still reads as a float
        // over the layout rather than a screen that replaced it.
        let w = 72u16.min(area.width.saturating_sub(4));
        let want = matches.len() as u16 + 3;
        let h = want
            .max(6)
            .min(area.height.saturating_sub(2))
            .min(area.height);
        let rect = super::super::paint::ui::centered(area, w, h);
        f.render_widget(Clear, rect);
        let inner = super::super::paint::ui::modal_frame(
            f,
            &self.theme,
            rect,
            &format!("find · {} match(es)", matches.len()),
        );
        if inner.height == 0 {
            return;
        }

        let mut lines: Vec<Line> = Vec::new();
        lines.push(super::super::paint::ui::input(
            &self.theme,
            "find",
            &find.query,
            inner.width as usize,
        ));
        // Window the list so the selection is always on screen — a selection
        // scrolled out of view is indistinguishable from no selection at all.
        let rows = inner.height.saturating_sub(1) as usize;
        let top = super::super::paint::ui::window_start(find.top, find.sel, rows, matches.len());
        if let Some(fi) = self.find.as_mut() {
            fi.top = top;
        }
        let find = self.find.as_ref().expect("still open");
        let text_w = inner.width.saturating_sub(9) as usize;
        for (i, hit) in matches.iter().enumerate().skip(top).take(rows) {
            let on = i == find.sel;
            // The description rides on the same row as the name — it is context
            // for it, and a second row per result would halve how many fit. It
            // is part of the row's TEXT rather than a span appended after, so
            // the selected row's bar runs behind all of it in one piece.
            let d = hit.item.description();
            let text = if d.is_empty() {
                hit.item.label().to_string()
            } else {
                let room =
                    text_w.saturating_sub(super::super::paint::text::cols(hit.item.label()) + 3);
                if room > 3 {
                    format!(
                        "{}   {}",
                        hit.item.label(),
                        super::super::paint::text::truncate(d, room)
                    )
                } else {
                    hit.item.label().to_string()
                }
            };
            lines.push(Line::from(super::super::paint::ui::result_spans(
                &self.theme,
                &format!("{:<7} ", hit.item.kind_str()),
                &text,
                &hit.matched,
                on,
                inner.width as usize,
            )));
        }
        f.render_widget(Paragraph::new(lines), inner);
    }

    /// The help overlay: the keybindings active in the current mode, plus the
    /// fixed `:` command line. Any key dismisses it.
    /// The active help tab's title and rows, filtered by the search box.
    ///
    /// One place, because the RENDERER and the Enter key must agree about which
    /// row is which — a second derivation is how "Enter runs the highlighted
    /// row" comes to run the row above it once a filter is on.
    fn help_rows(&self) -> (&'static str, Vec<super::super::input::trie::HelpRow>) {
        use super::super::input::trie::HelpRow;
        // The LEVEL: F1 promises "the keybindings active in the current mode",
        // and at the raw mode it omitted every bare level key.
        let keymap_sections = self.keymap.help_sections(&self.level());
        let by_layer = |modified: bool| -> Vec<HelpRow> {
            keymap_sections
                .iter()
                .filter(|(title, _)| title.starts_with("WINDOWS") == modified)
                .flat_map(|(_, rows)| rows.iter().cloned())
                .collect()
        };
        let (title, mut rows) = match self.help_tab {
            0 => ("NAV · i3 — navigate and arrange panes", by_layer(true)),
            1 => ("TABS · vi — motions between root tabs", by_layer(false)),
            2 => (
                "WIDGETS · vi — act inside the focused pane",
                super::super::widget::grid::help_keys()
                    .iter()
                    .map(|(k, v)| HelpRow {
                        keys: (*k).to_string(),
                        help: (*v).to_string(),
                        // A grid key is not a command — there is nothing for
                        // the `:` line to run, and offering one would be a
                        // promise the page cannot keep.
                        command: None,
                    })
                    .collect(),
            ),
            _ => (
                "COMMANDS · the `:` line",
                super::super::input::command::listing(&self.descriptions)
                    .into_iter()
                    .map(|(usage, help)| HelpRow {
                        keys: format!(":{usage}"),
                        help,
                        // The usage carries its argument placeholders, so what
                        // lands on the `:` line is the VERB and the operator
                        // types the rest — putting `<n|name>` on the line would
                        // be handing them something to delete first.
                        command: usage.split_whitespace().next().map(str::to_string),
                    })
                    .collect(),
            ),
        };
        let q = self.help_query.trim();
        if !q.is_empty() {
            rows.retain(|r| {
                super::super::input::complete::score(q, &r.keys).is_some()
                    || super::super::input::complete::score(q, &r.help).is_some()
            });
        }
        (title, rows)
    }

    /// Move the highlighted row, clamped, keeping it on screen.
    ///
    /// The scroll follows the CURSOR rather than being steered separately: a
    /// selection scrolled out of view is indistinguishable from no selection,
    /// and two offsets to keep in step is one more than necessary.
    fn help_move_row(&mut self, delta: isize) {
        let (_, rows) = self.help_rows();
        if rows.is_empty() {
            self.help_row = 0;
            self.help_scroll = 0;
            return;
        }
        let last = rows.len() as isize - 1;
        self.help_row = crate::clamped(self.help_row as isize + delta, 0, last) as usize;
        // The page shows a title line before the rows, so the cursor's line is
        // one below its index.
        let line = self.help_row + 1;
        let view = self.help_view_rows.max(1);
        if line < self.help_scroll {
            self.help_scroll = line;
        } else if line >= self.help_scroll + view {
            self.help_scroll = line + 1 - view;
        }
        self.dirty = true;
    }

    /// Put the highlighted row's command on the `:` line.
    ///
    /// The page becomes usable rather than merely readable: run the thing you
    /// just found, without first memorising its key. It OPENS the line rather
    /// than running it, so the operator sees what they are about to do and can
    /// add arguments — a help page that executed on Enter would be a very
    /// surprising help page.
    fn help_take_command(&mut self) {
        let (_, rows) = self.help_rows();
        let Some(row) = rows.get(self.help_row) else {
            return;
        };
        let Some(cmd) = row.command.clone() else {
            self.say(
                format!("{} is a key, not a command", row.keys),
                Severity::Info,
            );
            return;
        };
        self.help = false;
        self.keys_since = None;
        self.cmdline = Some(format!("{cmd} "));
        self.refresh_completion();
        self.dirty = true;
    }

    fn render_help(&mut self, f: &mut Frame, area: ratatui::layout::Rect) {
        use ratatui::text::Span;
        // THREE QUARTERS of the body, both axes. Help is something you stop and
        // read: sized to its contents it was a different shape every time,
        // which makes it feel like a popup rather than a page, and on a long
        // list it filled the screen anyway. A fixed proportion is the same page
        // every time, and leaves enough of the console visible behind it to
        // keep your place.
        let w = (area.width as u32 * 3 / 4) as u16;
        let h = (area.height as u32 * 3 / 4) as u16;
        let rect = super::super::paint::ui::centered(area, w.max(20), h.max(6));
        // Just "help". The mode was in the title because the page used to list
        // one mode's bindings and nothing else; it now has a rail naming four
        // layers, and a title that also named a mode was the only thing on the
        // page claiming to scope what was below it — while the rail actually
        // does.
        let inner = super::super::paint::ui::modal_frame(f, &self.theme, rect, "help");
        if inner.height == 0 {
            return;
        }

        // ONE TAB PER LAYER. The layers are what the page is teaching — modified
        // means window, bare means content, `:` means application — and four
        // sections stacked into one scroll is a page nobody reads to the bottom.
        // A rail says "there are four kinds of key here" before a row is read.
        let (title, rows) = self.help_rows();

        // Flattened to lines once, so scrolling is a slice and the section
        // headers travel with their rows.
        let q = self.help_query.trim().to_string();
        let key_w = rows
            .iter()
            .map(|r| super::super::paint::text::cols(&r.keys))
            .max()
            .unwrap_or(6)
            .max(6);
        let mut lines: Vec<Line> = vec![Line::from(Span::styled(
            title.to_string(),
            self.theme
                .focus()
                .add_modifier(ratatui::style::Modifier::BOLD),
        ))];
        if rows.is_empty() {
            lines.push(Line::from(Span::styled(
                if q.is_empty() {
                    "  nothing bound here".to_string()
                } else {
                    format!("  nothing matches {q:?} in this tab")
                },
                self.theme.muted(),
            )));
        }
        // Rows read as a TABLE, with the highlighted one carrying the same bar
        // every other ranked list in the console uses — one element, so a
        // selected row means the same thing on the help page as in the finder
        // and the picker.
        let width = inner.width.saturating_sub(1) as usize;
        for (i, r) in rows.iter().enumerate() {
            let on = i == self.help_row.min(rows.len().saturating_sub(1));
            let text = format!(
                "{}  {}",
                super::super::paint::text::pad(&r.keys, key_w, false),
                r.help
            );
            lines.push(Line::from(super::super::paint::ui::result_spans(
                &self.theme,
                if on { "▸" } else { " " },
                &text,
                &[],
                on,
                width,
            )));
        }

        // The RAIL down the left, then a search line at the top of what is left
        // and the footer at its bottom — the widget config editor's shape,
        // because it is the same kind of page.
        let labels: Vec<&str> = HELP_TABS.to_vec();
        let span = super::super::paint::ui::rail_span(&labels);
        if inner.width <= span + 10 {
            return; // no room for a rail and a body both
        }
        super::super::paint::ui::rail(
            f,
            &self.theme,
            &super::super::paint::ui::Rail {
                labels: &labels,
                // The help rail's tabs all start with distinct letters, so
                // their mnemonics are their initials.
                keys: &labels
                    .iter()
                    .filter_map(|l| l.chars().next())
                    .collect::<Vec<char>>(),
                active: self.help_tab,
                // The help page is one pane: its rail always has the keyboard,
                // because there is nothing else on the page to give it to.
                live: true,
            },
            inner,
            inner.y + inner.height,
        );
        let inner = Rect::new(inner.x + span, inner.y, inner.width - span, inner.height);

        let hits: usize = rows.len();
        f.render_widget(
            Paragraph::new(Line::from({
                let mut spans = super::super::paint::ui::input(
                    &self.theme,
                    "search",
                    &self.help_query,
                    inner.width as usize / 2,
                )
                .spans;
                spans.push(Span::styled(
                    if self.help_query.trim().is_empty() {
                        String::new()
                    } else {
                        format!("   {hits} match(es)")
                    },
                    self.theme.muted(),
                ));
                spans
            })),
            Rect::new(inner.x, inner.y, inner.width, 1),
        );
        let list = Rect::new(
            inner.x,
            inner.y + 1,
            inner.width,
            inner.height.saturating_sub(1),
        );

        // One row is kept for the footer, which says how to scroll and how to
        // leave — a page that scrolls without saying so is one nobody scrolls.
        let body_h = list.height.saturating_sub(1) as usize;
        let total = lines.len();
        let top = self.help_scroll.min(total.saturating_sub(body_h));
        let shown: Vec<Line> = lines.into_iter().skip(top).take(body_h).collect();
        f.render_widget(
            Paragraph::new(shown),
            Rect::new(list.x, list.y, list.width, body_h as u16),
        );

        // Remembered for `help_move_row`, which keeps the cursor on screen and
        // must not recompute this layout to do it.
        self.help_view_rows = body_h;
        let more = total.saturating_sub(top + body_h);
        let hint = if total > body_h {
            format!("  ↑↓ tabs · type to search · PgUp/PgDn {more} below · Esc")
        } else {
            "  ↑↓ tabs · type to search · Esc closes".to_string()
        };
        f.render_widget(
            Paragraph::new(Line::from(Span::styled(hint, self.theme.muted()))),
            Rect::new(
                list.x,
                list.y + list.height.saturating_sub(1),
                list.width,
                1,
            ),
        );
    }

    /// The add-widget picker: a search box over the kinds that can be placed.
    ///
    /// Drawn like the finder, because it IS the finder's shape — a query line,
    /// then the ranked list under it. The catalogue grows with every widget
    /// added and with two entries per entity type the server declares, so the
    /// plain scrolling list it used to be was a wall of names to walk with `j`.
    fn render_picker(&mut self, f: &mut Frame) {
        let Some(picker) = self.picker.as_ref() else {
            return;
        };
        use ratatui::widgets::Clear;
        let area = f.area();
        let matches = picker.matches();
        // Wide enough for the hint row AND for a qualified kind name like
        // `records:instrument`, which the entity types make routine.
        let w = 56u16.min(area.width.saturating_sub(4));
        // Query line + the matches + the hint row + the frame, bounded by the
        // screen.
        let h = (matches.len() as u16 + 4)
            .max(7)
            .min(area.height.saturating_sub(2));
        let rect = super::super::paint::ui::centered(area, w, h);
        f.render_widget(Clear, rect);
        let inner = super::super::paint::ui::modal_frame(
            f,
            &self.theme,
            rect,
            &format!("add widget · {} of {}", matches.len(), picker.items.len()),
        );
        if inner.height == 0 {
            return;
        }

        let mut lines: Vec<Line> = vec![super::super::paint::ui::input(
            &self.theme,
            "add",
            &picker.query,
            inner.width as usize,
        )];
        // Window the list so the selection is always on screen — a selection
        // scrolled out of view is indistinguishable from no selection at all.
        // The query line and the hint row are chrome, so neither is a row the
        // list may use.
        let rows = inner.height.saturating_sub(2) as usize;
        let top =
            super::super::paint::ui::window_start(picker.top, picker.sel, rows, matches.len());
        for (i, (kind, matched)) in matches.iter().enumerate().skip(top).take(rows) {
            let on = i == picker.sel;
            // The shared ranked-list row: a full-width bar when selected, the
            // matched characters lit. One element behind this, the finder and
            // the completion popup, so a highlighted row means one thing.
            lines.push(Line::from(super::super::paint::ui::result_spans(
                &self.theme,
                if on { "▸ " } else { "  " },
                kind,
                matched,
                on,
                inner.width as usize,
            )));
        }
        f.render_widget(Paragraph::new(lines), inner);
        // The keys, on the bottom row of the box.
        //
        // A search box does not announce that it is one, and `↑`/`↓` navigating
        // a list you are also TYPING into is exactly the pairing an operator
        // has no reason to assume works — so they do not try it, and a key that
        // is never tried may as well not exist. The hint costs one row and
        // answers the question where it is asked, rather than in a help page a
        // tab away.
        //
        // `ui::hints` is the console's row-of-keys element, written and then
        // left unused. This is the modal footer it was for.
        if inner.height >= 2 {
            f.render_widget(
                Paragraph::new(super::super::paint::ui::hints(
                    &self.theme,
                    &[
                        ("type", "filter"),
                        ("↑↓", "move"),
                        ("⏎", "place"),
                        ("esc", "cancel"),
                    ],
                )),
                Rect::new(inner.x, inner.y + inner.height - 1, inner.width, 1),
            );
        }
        // The window this frame used, remembered — so the next move SHIFTS it
        // rather than deriving it. Written at the end because `matches` borrows
        // the picker's own items.
        if let Some(p) = self.picker.as_mut() {
            p.top = top;
        }
    }
}

/// Run the console against the resolved server, on the given layout `profile`
/// (`None` = the default workspace). Loads the profile's saved layout (blank on
/// first run), drives the event loop with the async fetch layer, and saves the
/// layout on exit. Each profile has its own file + single-instance lock, so
/// several consoles can run side by side.
pub async fn run(url: Option<&str>, profile: Option<&str>, dev: bool) -> Result<()> {
    // Before anything takes the screen: `ratatui::init()` panics without a tty,
    // and it would do so after the lock and layout below were already claimed.
    crate::term::require_terminal("the console")?;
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
    // `--url` names a server the console has nothing to say to: the fetch layer
    // that used it was deleted. Reported rather than ignored — an operator who
    // passes a flag and gets no error reasonably concludes it took effect, and
    // would then read an empty console as "the server is down".
    if let Some(u) = url {
        set_health(
            &mut app,
            "server",
            super::super::paint::row::Health::Degraded(format!(
                "--url {u} ignored: the console has no data layer yet"
            )),
        );
    }
    // The floating layer comes back with it. Restored AFTER the tree so a
    // recovered/sample workspace does not inherit floats that belonged to the
    // file it replaced.
    app.floats = loaded
        .floats
        .into_iter()
        .map(|f| Float {
            tile: f.tile,
            place: f.place,
            // The layout file does not record where a float came FROM — a
            // console restarted has no slot to return one to, and inventing one
            // would put the pane somewhere it has never been. It falls back to
            // the active container, and says so.
            home: None,
        })
        .collect();
    app.layout_path = path.clone();
    // Anything missing under `<config>/console/` is written with its defaults
    // first, so the files the operator will want to edit exist and already work.
    // Seeding never changes behaviour: what is written IS what would have been
    // used (`config::every_seeded_file_parses_back_to_the_built_in_defaults`).
    let seeded = super::super::config::ensure(&crate::client::paths::config_dir());
    {
        let dir = crate::client::paths::config_dir();
        let (s, settings_problems) = super::super::settings::load(&dir);
        // On the BOARD, not only on stderr — see `settings::load`. A settings
        // file that is being ignored is exactly the thing an operator needs to
        // be able to look up later, and stderr before the alternate screen is
        // the one place they cannot.
        report_config_problems(&mut app, "config:settings", settings_problems);
        app.slide_ms = s.slide_ms;
        // The window layer's modifier is the operator's. Rebuilt from the
        // setting BEFORE the keybindings overlay, so their own bindings still
        // win over whichever modifier the defaults ended up on.
        app.keymap = super::super::input::trie::Keymap::with_mod_key(s.mod_key.token());
        // The palette and container border style are the operator's too.
        app.theme = super::super::paint::theme::load(&dir);
        // The row actions every grid offers.
        let (actions, action_problems) = super::super::widget::action::load(&dir);
        app.default_actions = actions;
        report_config_problems(&mut app, "config:actions", action_problems);
        // And the layers that do something with the events those actions emit.
        let (mw, mw_problems) = super::super::input::middleware::load(&dir);
        app.middleware =
            super::super::input::middleware::build(&mw, &crate::client::paths::data_dir(None));
        report_config_problems(&mut app, "config:middleware", mw_problems);
        // And the operator's own words for what each command does.
        let (descriptions, problems) = super::super::input::command::load(&dir);
        app.descriptions = descriptions;
        // A name that is not a command is a line in a config file that does
        // NOTHING — the operator looks at the command it was meant to describe
        // and wonders why their text is not there. Said once, where it can be
        // read: `eprintln!` here is written under the alternate screen.
        if let Some(first) = problems.first() {
            app.note(
                if problems.len() == 1 {
                    first.clone()
                } else {
                    format!("{first} (+{} more)", problems.len() - 1)
                },
                Severity::Warn,
            );
            app.health.insert(
                "config:commands".into(),
                (
                    super::super::paint::row::Health::Degraded(format!(
                        "{} description(s) name no command",
                        problems.len()
                    )),
                    Instant::now(),
                ),
            );
        }
        // Each of these falls back to defaults on a malformed file and says so
        // with `eprintln!` — which the console has already covered with the
        // alternate screen by the time anyone could read it. So the operator's
        // symptom is a setting that silently does nothing. Re-checked here, on
        // the health board, where it survives.
        // Every file in the REGISTRY, not three of them by hand. The list was
        // copied here and into two class tests, and each copy stopped at the
        // files that existed when it was written.
        for (who, stem) in super::super::config::all(&dir)
            .into_iter()
            .map(|f| (format!("config:{}", f.stem), f.stem))
        {
            let who = who.as_str();
            // Through `config::read`, which knows from the EXTENSION which parser
            // a file gets. This used to call `serde_json::from_str` on all three
            // regardless — and all three are TOML, seeded by `config::ensure` —
            // so on every run after the first they were reported `Down` with
            // "not JSON: expected value at line 1 column 1" while loading
            // perfectly. A health board that says a working file is broken is
            // worse than one that says nothing: it trains the operator to ignore
            // it.
            let Some((_, text)) = super::super::config::read(&dir, stem) else {
                continue; // absent is not broken: absent means defaults
            };
            if let Err(e) = text.parse::<toml::Value>() {
                set_health(
                    &mut app,
                    who,
                    super::super::paint::row::Health::Down(format!(
                        "unreadable: {e} — defaults in use"
                    )),
                );
            }
        }
    }
    // Overlay the operator's local keybindings (tiling.md §9a).
    if let Some((_, text)) =
        super::super::config::read(&crate::client::paths::config_dir(), "keybindings")
    {
        let is_toml = matches!(text, super::super::config::Text::Toml(_));
        let (bindings, problems) =
            super::super::input::trie::load_bindings_from(text.raw(), is_toml);
        let n = bindings.len();
        app.keymap.overlay(bindings);
        // A keybinding the console could not read is one the operator will
        // press and watch do nothing. It used to be discarded in silence — no
        // status line, no stderr the alternate screen would have shown anyway.
        app.startup_health.push((
            "config:keybindings".into(),
            if problems.is_empty() {
                super::super::paint::row::Health::Ok
            } else if n == 0 {
                super::super::paint::row::Health::Down(problems.join("; "))
            } else {
                super::super::paint::row::Health::Degraded(format!(
                    "{} of {} unreadable: {}",
                    problems.len(),
                    problems.len() + n,
                    problems.join("; ")
                ))
            },
        ));
    }
    app.read_only = loaded.read_only || !have_write;
    if !seeded.is_empty() {
        // Said once, on the status line: an operator who did not know these
        // files existed has just had them created, and where they are is the
        // useful half of that.
        let dir = crate::client::paths::config_dir().join("console");
        app.note(
            format!(
                "wrote {} default config file(s) to {}",
                seeded.len(),
                dir.display()
            ),
            Severity::Info,
        );
    }
    // After the theme is loaded — the check compares against a real base — and
    // before the first draw, so an override the renderer is about to ignore is
    // named rather than just not happening.
    app.check_container_themes();
    if let Some(note) = loaded.note {
        app.note(note, Severity::Warn);
    } else if !have_write {
        // NAME THE FILE. Without it this said only "another console owns it",
        // which is unactionable when there is no other console — a lock left by
        // a killed one, whose pid a live process has since inherited. Ownership
        // now also checks the holder still looks like a console, so that case is
        // reclaimed rather than reported; where it cannot be checked, the path is
        // what turns a permanently unsaveable layout into a file to delete.
        app.note(
            format!(
                "layout read-only — {} is held by another console (delete it if there is none)",
                lock.display()
            ),
            Severity::Warn,
        );
    }
    // A panic in the draw/update path would otherwise leave the terminal in raw
    // mode on the alternate screen — no echo, no prompt, and the panic message
    // invisible. Restore first, then print.
    let prev_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = crossterm::execute!(std::io::stdout(), event::DisableMouseCapture);
        ratatui::restore();
        prev_hook(info);
    }));

    // THE SERVICE MANAGER. Started before the screen is taken, so a node that
    // will not start reports on the status bar of the first frame rather than
    // after the operator has wondered why a pane is empty.
    //
    // It publishes onto `app.bus`, which the render walk reads once a frame.
    // Nothing here waits on a node: `start_enabled` spawns a thread each and
    // returns.
    let mut manager = super::super::super::node::Manager::new(std::sync::Arc::clone(&app.bus));
    // Where a chosen row action is delivered. Taken before anything starts, so
    // the first node's actions are deliverable from its first frame.
    app.node_inboxes = manager.inboxes();
    for line in manager.start_enabled() {
        app.startup_health.push((
            "node".into(),
            super::super::paint::row::Health::Degraded(line),
        ));
    }
    if dev {
        // A bundled service the operator has ALSO registered is already
        // running by now — `start` refuses the second one, and the reason
        // reaches the first frame's health list rather than nowhere.
        for (name, entry) in dev_services() {
            if let Err(why) = manager.start(&name, &entry) {
                app.startup_health.push((
                    "node".into(),
                    super::super::paint::row::Health::Degraded(format!("{name}: {why}")),
                ));
            }
        }
    }

    let mut terminal = ratatui::init();
    // Capture mouse events (tab clicks); disabled again on restore.
    let _ = crossterm::execute!(std::io::stdout(), event::EnableMouseCapture);
    let result = event_loop(&mut terminal, &mut app);
    let _ = crossterm::execute!(std::io::stdout(), event::DisableMouseCapture);
    ratatui::restore();
    // KILL, having said so — `task-manager.md`'s open question 3. Before the
    // layout is written, so a slow node cannot delay the one thing an operator
    // would mind losing.
    manager.shutdown();

    // Persist the layout on exit unless read-only; release the lock if held.
    if !app.read_only {
        let floats: Vec<persist::SavedFloat> = app
            .floats
            .iter()
            .map(|f| persist::SavedFloat {
                tile: f.tile.clone(),
                place: f.place,
            })
            .collect();
        let _ = persist::save_with_floats(&path, &app.tree, &floats);
    }
    if have_write {
        persist::release(&lock);
    }
    result
}

/// The bundled synthetic feeds, for `--dev`.
///
/// Built here rather than written into the registry: `--dev` is a property of
/// this RUN, and a flag that permanently registered a fake price generator
/// would be one an operator ran once and then wondered about for a week.
///
/// The scripts are found relative to the running binary and to the current
/// directory, because both are how they are actually reached — `cargo run` from
/// the crate root, and an installed binary beside a checkout. A path that does
/// not exist yields nothing rather than a node that fails to spawn, so the flag
/// is a no-op where the scripts are absent instead of an error about a file the
/// operator never asked for.
fn dev_services() -> Vec<(String, super::super::super::node::registry::Entry)> {
    use super::super::super::node::registry;
    let mut roots: Vec<std::path::PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        // `target/debug/quantui` → the workspace root, and the crate beside it.
        for up in [3, 4] {
            if let Some(p) = exe.ancestors().nth(up) {
                roots.push(p.to_path_buf());
                roots.push(p.join("tui"));
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        roots.push(cwd.clone());
        roots.push(cwd.join("tui"));
    }

    // `gen` ALONE. Starting every bundled script would put two feeds on the
    // bus, and an unbound pane rightly refuses to guess between them — so a
    // flag whose whole purpose is "show me data" would show an instruction
    // instead. `news` is registered the ordinary way when it is wanted:
    //
    //     quantui service add services/news.py
    let mut out = Vec::new();
    for stem in ["gen"] {
        let Some(script) = roots
            .iter()
            .map(|r| r.join("services").join(format!("{stem}.py")))
            .find(|p| p.is_file())
        else {
            continue;
        };
        let script = script.to_string_lossy().to_string();
        out.push((
            stem.to_string(),
            registry::Entry {
                kind: registry::Kind::Service,
                // Through `command_for`, the SAME function `service add`
                // records with, so a dev run and a registered one spawn
                // identically — including which interpreter is chosen.
                command: registry::command_for(&script, &[]),
                enabled: true,
                params: toml::Table::new(),
            },
        ));
    }
    out
}

/// The input and render loop.
///
/// **It has no ingress.** Every other thing this loop used to do — schedule
/// fetches, drain them, fold data sources, run the connection reporter,
/// reconnect a dropped server, execute the effects widgets asked for — belonged
/// to the data layer, which was deleted rather than migrated (see
/// `docs/planning/console-plugins.md`). What is left is the half that was
/// always independent of where rows come from: draw when something changed,
/// read a terminal event, route it, repeat.
///
/// The two rules worth keeping when the ingress returns:
///
/// * **Draw only when the screen would differ.** `dirty` is set in a great many
///   places and a redraw producing a byte-identical screen is work nobody
///   received; comparing the finished buffer is the only honest way to know,
///   and every cheaper proxy is a guess about which of those places was right.
/// * **An animation sets its own cadence.** `repaint_interval` is how a sliding
///   panel asks for one. Without it the loop spun at 62Hz drawing nothing,
///   because `dirty` was set once when the panel opened — so the panel appeared
///   as a one-row sliver and only reached full height when an unrelated redraw
///   happened to land.
fn event_loop(terminal: &mut ratatui::DefaultTerminal, app: &mut App) -> Result<()> {
    let oops = super::super::oops;
    // The previous frame's screen, for the wasted-redraw count.
    let mut last_screen: Option<ratatui::buffer::Buffer> = None;
    // What the bus had said last time we drew. See the comparison below.
    let mut last_seq = 0u64;
    loop {
        if app.dirty {
            let started = Instant::now();
            let drawn = terminal.draw(|f| app.render(f)).map_err(oops)?;
            let changed = last_screen.as_ref() != Some(drawn.buffer);
            last_screen = Some(drawn.buffer.clone());
            app.perf.frame(started.elapsed(), changed);
            app.dirty = false;
        }
        // While a panel is sliding, poll briefly so the animation advances on
        // its own; otherwise wait the full interval and stay idle.
        let wait = match app.repaint_interval() {
            Some(d) => {
                app.dirty = true;
                d
            }
            None => POLL,
        };
        if event::poll(wait).map_err(oops)? {
            match event::read().map_err(oops)? {
                Event::Key(k) if k.kind != KeyEventKind::Release => app.handle_key(k),
                Event::Mouse(m) => match m.kind {
                    event::MouseEventKind::Down(event::MouseButton::Left) => {
                        app.handle_mouse(m.column, m.row);
                    }
                    // Dragging a float by its header. Forwarded only while a
                    // drag is live, so ordinary motion over the console costs
                    // nothing.
                    event::MouseEventKind::Drag(event::MouseButton::Left) => {
                        let body = app.body_rect(
                            terminal
                                .size()
                                .map(|s| Rect::new(0, 0, s.width, s.height))
                                .unwrap_or_default(),
                        );
                        app.drag_float(m.column, m.row, body);
                    }
                    event::MouseEventKind::Up(event::MouseButton::Left) => app.end_drag(),
                    event::MouseEventKind::ScrollUp => app.handle_scroll(m.column, m.row, true),
                    event::MouseEventKind::ScrollDown => app.handle_scroll(m.column, m.row, false),
                    _ => {}
                },
                Event::Resize(..) => app.dirty = true,
                _ => {}
            }
        }
        // THE FEED MOVED — redraw.
        //
        // `Bus::seq` is one number summarising whether anything anywhere
        // changed, and reading it touches no point. That is what makes redraw
        // amplification unrepresentable rather than a rule to be careful about:
        // a 5,000/s feed cannot cause 5,000 redraws, because the only thing
        // that causes one is this comparison coming out different once per
        // pass round the loop.
        //
        // Compared rather than "redraw if any node is running": an idle feed
        // must cost the console nothing, and a console that repainted at its
        // poll rate whatever the data did would burn a core on a quiet market.
        let seq = app.bus.lock().map(|b| b.seq()).unwrap_or(last_seq);
        if seq != last_seq {
            last_seq = seq;
            app.dirty = true;
        }
        // The periodic health check. This was the ONLY caller: without it the
        // board only ever updated when `:events` happened to open a pane, so a
        // config file that failed to load at startup never reached the live
        // board, and a component that went quiet was still drawn as `ok`
        // forever — silence being precisely the failure a periodic check is
        // there to catch. A redraw only when it actually reported something.
        if app.heartbeat_due() {
            let before = app.health_fingerprint();
            app.heartbeat();
            if app.health_fingerprint() != before {
                app.dirty = true;
            }
        }
        if app.quit {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    //! **A test that can only see a thing through frame text will, as the thing
    //! moves, quietly start seeing nothing.**
    //!
    //! This module has produced that failure repeatedly, and it is silent every
    //! time: the fixture stops creating the situation, the assertions become
    //! true of an ordinary frame, and the test goes on passing while checking
    //! the empty program. `a_float_never_covers_the_status_bar` pressed two
    //! keys that had stopped opening anything and asserted a float was not on
    //! the status bar; there was no float. It passed for as long as that was
    //! true.
    //!
    //! Two rules, both cheap:
    //!
    //! 1. **Assert the PRECONDITION on state.** `app.floats.len() == 1`,
    //!    `app.selected.is_some()`, `app.input_owner() == …` — something that is
    //!    false the day the fixture stops working. Frame text is for the
    //!    CONTENT, after the situation is known to exist.
    //! 2. **Never `a || b` on frame text** unless both halves are specific to
    //!    what is being checked. `f.contains("14:") || f.contains(\':\')` is
    //!    true of any frame that drew a clock, a hint or a path — which is all
    //!    of them.

    /// Give a freshly built `App` something for a `health` pane to draw.
    ///
    /// `health` assembles its rows from what the console already knows rather
    /// than from a route, so a fixture seeds the board instead of a snapshot.
    /// It replaced `bots` as the standard fixture when the monitoring widgets
    /// were removed — and it is the better one for tests about TILING, which
    /// these are: a pane that needs a server route to draw a row makes every
    /// layout test depend on a fetch.
    fn seed_health(app: &mut App) {
        set_health(
            app,
            "widget:monitor",
            super::super::super::paint::row::Health::Ok,
        );
        set_health(
            app,
            "server",
            super::super::super::paint::row::Health::Degraded("slow".into()),
        );
    }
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

    /// An `Alt`-modified key — the window leader is one chord now.
    fn alt(code: KeyCode) -> KeyEvent {
        KeyEvent {
            code,
            modifiers: KeyModifiers::ALT,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        }
    }

    /// Wrap a pane arrangement in a workspace. The root is the WORKSPACE
    /// container (numbered tabs, pinned), so panes that sit side by side live
    /// one level down — the same shape the running console has.
    fn workspace(inner: Tile) -> Tile {
        Tile::split(SplitLayout::Tabbed, vec![inner])
    }

    /// A config directory that lives for the whole test PROCESS.
    ///
    /// `set_config_dir` is process-wide and takes the first answer, and a
    /// `TempDir` deletes itself on drop — so the first test to claim it left
    /// every later one pointing at a directory that no longer existed. Passing
    /// alone and failing in the suite is exactly that shape.
    fn shared_test_config_dir() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("quantui-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let _ = crate::client::paths::set_config_dir(dir);
        crate::client::paths::config_dir()
    }

    /// Give the focused config editor a node, so it draws the full editor.
    ///
    /// A config pane with no node chosen shows ONE dropdown and nothing else —
    /// that is the empty state, and it is deliberate. Every test below is about
    /// the editor PAST that point, so each says so rather than the empty state
    /// being special-cased away.
    fn choose_node(app: &mut App) {
        let target = app.config_target().expect("an editor is open");
        app.set_leaf_config(target, &serde_json::json!({ "node": "gen" }));
    }

    fn sample_app() -> App {
        // A WORKSPACE holding a pane, not a bare pane — the shape the console
        // actually has. A workspace is a container, so a test that renames a
        // tab, themes one, or pins one has something to act on.
        let tree = Tile::split(
            SplitLayout::Tabbed,
            vec![Tile::split(
                SplitLayout::Cols,
                vec![Tile::leaf("health").named("monitor")],
            )
            .named("monitor")],
        );
        let mut app = App::new(tree);
        // `health` is grid-backed and feeds itself from what the console
        // already knows, so a fixture only has to give it something to say.
        // It replaced `bots` as the standard fixture when the monitoring
        // widgets were removed — the tests here are about the TILING, and a
        // fixture that needs a server route to draw a row is a fixture that
        // makes every one of them depend on a fetch.
        set_health(
            &mut app,
            "widget:monitor",
            super::super::super::paint::row::Health::Ok,
        );
        set_health(
            &mut app,
            "server",
            super::super::super::paint::row::Health::Degraded("slow".into()),
        );
        app
    }

    /// What a pane of `kind` currently draws for a body.
    ///
    /// The widget layer was deleted and its replacement is not built, so a
    /// pane's whole body is this line. Tests that need to say "this pane drew
    /// and that one did not", or "these two panes are different", identify a
    /// pane by it — it is the only thing a body puts on screen, and it names
    /// the kind, so it distinguishes panes exactly as their content used to.
    ///
    /// Calls the same function `render_leaf` does rather than spelling the
    /// string again: a test holding its own copy passes while the screen says
    /// something else. When panes draw real rows again, follow the callers of
    /// [`super::super::super::widget::kind::no_data_layer`] back to real content.
    fn placeholder(kind: &str) -> String {
        super::super::super::widget::kind::no_data_layer(kind)
    }

    fn frame(app: &mut App, w: u16, h: u16) -> String {
        // EXACTLY what the run loop does before a draw (see `run`): the widget
        // instances are re-synced from the tree, then the frame is rendered.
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
    fn every_pane_of_a_crowded_split_still_draws_a_body() {
        let tree = Tile::split(
            SplitLayout::Cols,
            vec![
                Tile::leaf("health"),
                Tile::leaf("health"),
                Tile::leaf("health"),
                Tile::leaf("health"),
            ],
        );
        let mut app = App::new(workspace(tree));
        seed_health(&mut app);
        let f = frame(&mut app, 80, 24);
        assert!(
            !f.contains('\u{25a2}'),
            "no pane gave up and drew a placeholder: {f}"
        );
        // Four panes in 80 columns is 20 each. Every one of them draws,
        // rather than the narrow ones being skipped.
        assert_eq!(
            f.matches(&placeholder("health")[..12]).count(),
            4,
            "every pane drew a body: {f}"
        );
        // WAS ALSO: that a pane too narrow for all its columns windows them
        // away rather than overflowing into its neighbour. That assertion
        // needed a grid inside the pane, and the widget layer is deleted —
        // `grid.rs` still tests the windowing itself. Restore the integration
        // half of this test when a pane draws rows again.
    }

    /// `:rename` with no name edits IN PLACE — the new text appears on the tab
    /// strip / the pane's own border, where the old name was, rather than on a
    /// prompt line at the bottom of the screen.
    #[test]
    fn rename_edits_the_name_where_it_is_drawn() {
        let mut app = sample_app();
        assert!(frame(&mut app, 80, 12).contains("MONITOR"), "named tab");

        app.run_command("rename tab");
        let editing = frame(&mut app, 80, 12);
        // The STORED name is what is edited, not the shouted label: seeding from
        // the strip retyped `monitor` as `MONITOR` and persisted the new case.
        assert!(
            editing.contains("monitor\u{2588}"),
            "the tab strip is the edit box, cursor and all: {editing}"
        );

        for c in ["!", "!"] {
            app.handle_key(key(KeyCode::Char(c.chars().next().unwrap()), false));
        }
        app.handle_key(key(KeyCode::Enter, false));
        let done = frame(&mut app, 80, 12);
        assert!(done.contains("MONITOR!!"), "the typing landed: {done}");
        // Shown uppercase, STORED as typed — a rename must not change the case
        // of a name it was not asked to change.
        let ws = match &app.tree {
            Tile::Split { children, .. } => children[0].id(),
            _ => panic!("a split"),
        };
        assert_eq!(
            app.current_name(super::super::render::RenameTarget::Tab(ws)),
            "monitor!!"
        );
        assert!(
            !done.contains('\u{2588}'),
            "and the cursor went away: {done}"
        );
    }

    /// Esc puts the old name back — an abandoned rename must not be a rename.
    #[test]
    fn escape_abandons_a_rename() {
        let mut app = sample_app();
        app.run_command("rename tab");
        app.handle_key(key(KeyCode::Char('z'), false));
        app.handle_key(key(KeyCode::Esc, false));
        let f = frame(&mut app, 80, 12);
        assert!(f.contains("MONITOR"), "unchanged: {f}");
        assert!(!f.contains("MONITORZ"), "{f}");
        assert!(app.focus.rename().is_none());
    }

    /// A rename owns every key while it is open. Typing `v` into a name must not
    /// also split the window, and `:` must not open the command line.
    #[test]
    fn a_rename_in_progress_swallows_bindings() {
        let mut app = sample_app();
        let panes = |a: &App| a.leaf_hits.len();
        let _ = frame(&mut app, 80, 12);
        let before = panes(&app);

        app.run_command("rename widget");
        for c in ['v', ':', 'q'] {
            app.handle_key(key(KeyCode::Char(c), false));
        }
        assert!(app.cmdline.is_none(), "`:` was typed, not obeyed");
        assert!(!app.quit, "`q` was typed, not obeyed");
        app.handle_key(key(KeyCode::Enter, false));
        let f = frame(&mut app, 80, 12);
        assert_eq!(panes(&app), before, "no window was split: {f}");
        assert!(f.contains("v:q"), "the name is what was typed: {f}");
    }

    /// The scriptable form: a name on the line renames outright, no prompt. That
    /// is also what a key BINDING uses, since an action may carry arguments.
    #[test]
    fn rename_with_a_name_is_immediate_and_reversible() {
        let mut app = sample_app();
        app.run_command("rename tab Order Flow");
        assert!(app.focus.rename().is_none(), "nothing left open");
        let f = frame(&mut app, 80, 12);
        assert!(f.contains("ORDER FLOW"), "spaces and all: {f}");
        // `:tab <name>` finds it under the new name.
        app.run_command("tab Order Flow");
        assert!(!app.status().0.starts_with("no tab"), "{}", app.status().0);

        // An empty name clears it, putting the node back on its derived label
        // rather than leaving a blank nobody can name.
        app.run_command("rename widget");
        for _ in 0..20 {
            app.handle_key(key(KeyCode::Backspace, false));
        }
        app.handle_key(key(KeyCode::Enter, false));
        let f = frame(&mut app, 80, 12);
        assert!(f.contains("health"), "back to the widget's own kind: {f}");
    }

    /// A binding's action may carry arguments, so ONE command serves both keys:
    /// `ctrl-w ,` renames the pane and `g ,` the tab.
    #[test]
    fn a_binding_action_carries_its_arguments() {
        let mut app = sample_app();
        app.handle_key(alt(KeyCode::Char(',')));
        assert!(
            matches!(app.focus.rename(), Some(r) if matches!(r.target, super::super::render::RenameTarget::Pane(_))),
            "ctrl-w , renames the PANE: {:?}",
            app.focus.rename().map(|r| &r.target)
        );
        app.handle_key(key(KeyCode::Esc, false));

        app.handle_key(key(KeyCode::Char('g'), false));
        app.handle_key(key(KeyCode::Char(','), false));
        assert!(
            matches!(app.focus.rename(), Some(r) if matches!(r.target, super::super::render::RenameTarget::Tab(_))),
            "g , renames the TAB: {:?}",
            app.focus.rename().map(|r| &r.target)
        );
    }

    /// A control chord does not type its letter into the `:` line.
    ///
    /// Regression: every Ctrl chord fell through to the insert arm with its
    /// modifier dropped, so `Ctrl-W` — the universal delete-word — appended a
    /// `w`, emptied the completion popup, and submitted a command nobody typed.
    #[test]
    fn control_chords_edit_the_command_line_rather_than_typing_into_it() {
        let mut app = sample_app();
        for c in ":new team".chars() {
            app.handle_key(key(KeyCode::Char(c), false));
        }
        assert_eq!(app.cmdline.as_deref(), Some("new team"));

        app.handle_key(key(KeyCode::Char('w'), true)); // delete the word
        assert_eq!(app.cmdline.as_deref(), Some("new "));
        app.handle_key(key(KeyCode::Char('u'), true)); // kill the line
        assert_eq!(app.cmdline.as_deref(), Some(""));
        // An unbound control chord is ignored, not typed.
        app.handle_key(key(KeyCode::Char('x'), true));
        assert_eq!(app.cmdline.as_deref(), Some(""));
    }

    /// The same reflexes work in a form field, where there IS a caret.
    #[test]
    fn control_chords_edit_a_form_field_rather_than_typing_into_it() {
        let mut t = super::super::super::paint::ui::TextInput::new("delta neutral bot");
        assert!(t.handle_key(&key(KeyCode::Char('w'), true)));
        assert_eq!(t.value(), "delta neutral ");
        assert!(t.handle_key(&key(KeyCode::Char('u'), true)));
        assert_eq!(t.value(), "");

        let mut t = super::super::super::paint::ui::TextInput::new("abc");
        assert!(t.handle_key(&key(KeyCode::Char('a'), true)), "to the start");
        assert!(t.handle_key(&key(KeyCode::Char('k'), true)), "kill to end");
        assert_eq!(t.value(), "");

        let mut t = super::super::super::paint::ui::TextInput::new("keep");
        assert!(
            !t.handle_key(&key(KeyCode::Char('x'), true)),
            "an unbound control chord is refused"
        );
        assert_eq!(t.value(), "keep", "and types nothing");
    }

    /// Backspacing out of the which-key drawer leaves no armed count behind.
    ///
    /// Regression: Backspace popped the pending CHORDS and, finding none, shut
    /// the drawer — while a typed count survived. The drawer then stayed drawn
    /// (it renders on `pending.is_active()`) but no longer took keys, nothing
    /// on screen showed the count, and the next action ran that many times.
    #[test]
    fn backspacing_out_of_the_drawer_disarms_the_count() {
        let mut app = sample_app();
        app.handle_key(key(KeyCode::Char(' '), false)); // open the drawer
        assert!(app.drawer, "the drawer is open");
        app.handle_key(key(KeyCode::Char('5'), false)); // arm a count
        assert!(app.pending.is_active(), "the count took");
        app.handle_key(key(KeyCode::Backspace, false)); // back out of it

        assert!(!app.drawer);
        assert!(
            !app.pending.is_active(),
            "nothing is still armed: {:?}",
            app.pending
        );
    }

    /// The status bar shows how the SELECTED container divides, and it FOLLOWS
    /// the layout keys.
    ///
    /// Without it the only way to know which way a container splits is to look
    /// at the panes and infer it — which a container holding one pane makes
    /// impossible, and that is exactly when an operator is about to press a
    /// layout key and wants to know what it will do.
    #[test]
    fn the_status_bar_shows_the_selected_containers_layout() {
        use super::super::tile::SplitLayout as L;
        let mut app = sample_app();
        app.slide_ms = 0;
        app.tree = Tile::split(
            SplitLayout::Tabbed,
            vec![Tile::split(
                SplitLayout::Cols,
                vec![Tile::leaf("health"), Tile::leaf("perf")],
            )],
        );

        // It starts as the container really is.
        let f = frame(&mut app, 120, 20);
        assert!(f.contains(L::Cols.glyph()), "cols: {f}");

        // And every layout key moves it — the glyph is what those keys change.
        for (chord, want) in [
            ('V', L::Rows),
            ('B', L::Cols),
            ('s', L::Stacked),
            ('w', L::Tabbed),
        ] {
            app.handle_key(alt(KeyCode::Char(chord)));
            let f = frame(&mut app, 120, 20);
            assert!(
                f.contains(want.glyph()),
                "A-{chord} → {}: the bar shows {}:\n{f}",
                want.as_str(),
                want.glyph()
            );
        }

        // The four glyphs are DISTINCT, or the indicator says nothing.
        let mut seen = std::collections::BTreeSet::new();
        for l in [L::Rows, L::Cols, L::Stacked, L::Tabbed] {
            assert!(seen.insert(l.glyph()), "{} reuses a glyph", l.as_str());
        }
    }

    /// A float is painted with the CONSOLE's ground, not the terminal's.
    ///
    /// `Clear` resets cells to the terminal's default. The floating layer
    /// cleared and drew its panes over that, so wherever the panes did not reach
    /// — between them, under a tab strip, in the border's gaps — the terminal's
    /// own background showed through and the float did not match the app.
    #[test]
    fn a_float_is_painted_with_the_consoles_own_ground() {
        use ratatui::backend::TestBackend;
        use ratatui::Terminal;
        let mut app = sample_app();
        app.slide_ms = 0;
        let mut term = Terminal::new(TestBackend::new(100, 30)).expect("term");
        term.draw(|f| app.render(f)).expect("draw");
        app.run_action_for_test("float-toggle");
        term.draw(|f| app.render(f)).expect("draw");

        let rect = *app.float_rects.first().expect("a float is drawn");
        let buf = term.backend().buffer().clone();
        // The ground the app paints over the whole frame.
        let want = app.theme.base().bg.expect("a background");
        for y in rect.y..rect.y + rect.height {
            for x in rect.x..rect.x + rect.width {
                let bg = buf[(x, y)].bg;
                assert_ne!(
                    bg,
                    ratatui::style::Color::Reset,
                    "cell ({x},{y}) of the float is the TERMINAL's ground, not the console's"
                );
                let _ = want;
            }
        }
    }

    /// The resize grip you can SEE is the grip you can grab.
    ///
    /// The hit test claims the last `GRIP_W` columns of the header; only the
    /// last one was drawn, so half the target was invisible. And the glyph was
    /// `◢`, a lower-right triangle, on a TOP-right corner — pointing away from
    /// the corner it grabs.
    #[test]
    fn the_resize_grip_is_drawn_across_every_column_it_claims() {
        use ratatui::backend::TestBackend;
        use ratatui::Terminal;
        let mut app = sample_app();
        app.slide_ms = 0;
        let mut term = Terminal::new(TestBackend::new(100, 30)).expect("term");
        term.draw(|f| app.render(f)).expect("draw");
        app.run_action_for_test("float-toggle");
        term.draw(|f| app.render(f)).expect("draw");

        let rect = *app.float_rects.first().expect("a float is drawn");
        let buf = term.backend().buffer().clone();
        let row: String = (rect.x..rect.x + rect.width)
            .map(|x| buf[(x, rect.y)].symbol().to_string())
            .collect();
        assert!(
            row.contains(app.theme.grip),
            "the grip is the theme's glyph: {row:?}"
        );

        // Every column the hit test treats as the grip is styled as the grip,
        // so the affordance and the target are the same width.
        let grip_style = buf[(rect.x + rect.width - 1, rect.y)].fg;
        for back in 1..=GRIP_W {
            let x = rect.x + rect.width - back;
            assert_eq!(
                buf[(x, rect.y)].fg,
                grip_style,
                "column {back} back from the edge is part of the drawn grip"
            );
        }
    }

    /// **`A-f` zooms the focused pane to fill the body** — i3's `fullscreen`.
    ///
    /// The one i3 verb the console had no answer for. A flag rather than a pane
    /// id: held by id it would go stale the moment that pane closed, and moving
    /// focus while zoomed would silently drop out instead of zooming the next.
    #[test]
    fn fullscreen_shows_the_focused_pane_alone() {
        let mut app = sample_app();
        app.slide_ms = 0;
        app.tree = Tile::split(
            SplitLayout::Tabbed,
            vec![Tile::split(
                SplitLayout::Cols,
                vec![
                    Tile::leaf("health").named("ALPHA"),
                    Tile::leaf("perf").named("BETA"),
                ],
            )],
        );
        // By what each pane DRAWS: an unfocused pane has no frame to carry a
        // title, since the theme frames only the focused one. Two different
        // KINDS, so the two bodies differ — while the data layer is gone a
        // body is its kind's placeholder, and two `health` panes would be
        // indistinguishable, which would make every assertion below vacuous.
        let (alpha, beta) = (placeholder("health"), placeholder("perf"));
        let (alpha, beta) = (alpha.as_str(), beta.as_str());
        let f = frame(&mut app, 100, 24);
        assert!(f.contains(alpha) && f.contains(beta), "both panes:\n{f}");

        app.handle_key(alt(KeyCode::Char('f')));
        let f = frame(&mut app, 100, 24);
        assert!(f.contains(alpha), "the focused pane fills the body:\n{f}");
        assert!(!f.contains(beta), "and its sibling is gone:\n{f}");
        // The status bar is outside the body and never taken away — the one row
        // that says what is going on is not what a zoom hides.
        // ON THE BAR ROW, and for something only the bar has. `contains(':')`
        // was true of any frame that had drawn a clock, a hint or a path
        // anywhere, so it survived every change to the thing it was checking.
        let bar = f.lines().rfind(|l| !l.trim().is_empty()).unwrap_or("");
        assert!(
            bar.contains("health"),
            "the status bar does not survive a zoom:\n{f}"
        );

        // Moving focus while zoomed zooms the NEXT pane rather than dropping out.
        app.handle_key(alt(KeyCode::Char('l')));
        let f = frame(&mut app, 100, 24);
        assert!(
            f.contains(beta),
            "focus moved and took the zoom with it:\n{f}"
        );
        assert!(!f.contains(alpha), "{f}");

        // And back.
        app.handle_key(alt(KeyCode::Char('f')));
        let f = frame(&mut app, 100, 24);
        assert!(f.contains(alpha) && f.contains(beta), "both again:\n{f}");
    }

    /// **A float always lands somewhere.** Whatever its home turns out to be.
    ///
    /// A class test, because the placing path tries three anchors in turn — the
    /// sibling it sat by, the container it left, then the active container — and
    /// each hands the tile BACK when it cannot take it. Getting that wrong loses
    /// the pane outright, and I got it wrong twice while writing it: once by
    /// dropping a returned tile, once by evaluating `take()` beside a condition
    /// that turned out false.
    #[test]
    fn a_float_toggled_back_is_never_lost() {
        let shapes: [fn() -> Tile; 3] = [
            // A lone pane in a workspace: no sibling at all.
            || Tile::split(SplitLayout::Tabbed, vec![Tile::leaf("health")]),
            // Two panes: a sibling, and the container survives.
            || {
                Tile::split(
                    SplitLayout::Tabbed,
                    vec![Tile::split(
                        SplitLayout::Cols,
                        vec![Tile::leaf("health"), Tile::leaf("perf")],
                    )],
                )
            },
            // Nested: floating from the inner container flattens it away, so
            // the container id recorded in the home names nothing by the time
            // the pane comes back.
            || {
                Tile::split(
                    SplitLayout::Tabbed,
                    vec![Tile::split(
                        SplitLayout::Cols,
                        vec![
                            Tile::leaf("health"),
                            Tile::split(
                                SplitLayout::Rows,
                                vec![Tile::leaf("health"), Tile::leaf("perf")],
                            ),
                        ],
                    )],
                )
            },
        ];

        for (i, shape) in shapes.into_iter().enumerate() {
            let mut app = App::new(shape());
            app.slide_ms = 0;
            let _ = frame(&mut app, 110, 26);
            let mut before = Vec::new();
            app.tree.leaf_ids(&mut before);
            before.sort_unstable();

            app.handle_key(alt(KeyCode::Char(' ')));
            app.handle_key(alt(KeyCode::Char(' ')));

            assert!(app.floats.is_empty(), "shape {i}: back in the tree");
            let mut after = Vec::new();
            app.tree.leaf_ids(&mut after);
            after.sort_unstable();
            assert_eq!(after, before, "shape {i}: every pane is still there");
        }
    }

    /// **Floating takes the CONTAINER that is selected**, and toggling back
    /// returns it whole.
    ///
    /// `take_focused` used `focus_path`, which is always a LEAF. So `focus
    /// parent` then `float` took one pane OUT of the container that was
    /// selected and floated that, leaving the container behind with a hole in
    /// it — and toggling back put a pane, not the container, somewhere else
    /// again. i3 floats whatever is focused, container included.
    ///
    /// Third instance of one shape: a layer verb computing its own target
    /// instead of asking the resolver. `add` and `split` were the first two.
    #[test]
    fn floating_takes_the_selected_container_whole() {
        let mut app = sample_app();
        app.slide_ms = 0;
        app.tree = Tile::split(
            SplitLayout::Tabbed,
            vec![Tile::split(
                SplitLayout::Cols,
                vec![
                    Tile::leaf("health"),
                    Tile::split(
                        SplitLayout::Rows,
                        vec![Tile::leaf("health"), Tile::leaf("perf")],
                    ),
                ],
            )],
        );
        let _ = frame(&mut app, 120, 30);
        // Focus INTO the nested container first — from the outer pane its
        // parent is the workspace, which `focus parent` correctly refuses to
        // select as "already the outermost container".
        app.handle_key(alt(KeyCode::Char('l')));
        app.run_action_for_test("focus-parent");
        let selected = app.selected.expect("focus parent selected a container");

        // Whatever `focus parent` selected, THAT is what floats — asserted as
        // the rule rather than a pane count, which depends on where focus
        // happened to be.
        let want = {
            let c = app.tree.container_at(Some(selected)).expect("a container");
            let mut v = Vec::new();
            c.leaf_ids(&mut v);
            v
        };
        assert!(want.len() > 1, "a container, not a lone pane");

        app.run_action_for_test("float-toggle");
        let floated = {
            let f = app.floats.first().expect("it floated");
            let mut v = Vec::new();
            f.tile.leaf_ids(&mut v);
            v
        };
        assert_eq!(
            floated, want,
            "the whole container went, not a pane out of it"
        );

        // And back: every pane returns, together, still one container.
        app.run_action_for_test("float-toggle");
        assert!(app.floats.is_empty(), "the float is gone");
        let mut back = Vec::new();
        app.tree.leaf_ids(&mut back);
        for id in &want {
            assert!(back.contains(id), "pane {id} came back");
        }
    }

    /// i3's relative workspace targets: `next`, `prev`, and `back_and_forth`.
    ///
    /// `back` is the one that matters — the workspace an operator switches to
    /// most, and the only one they cannot name without stopping to work out its
    /// number.
    #[test]
    fn workspaces_can_be_reached_relatively_and_come_back() {
        let mut app = sample_app();
        app.slide_ms = 0;
        let here = |a: &App| match &a.tree {
            Tile::Split { focused, .. } => *focused + 1,
            Tile::Leaf { .. } => 0,
        };
        // Three workspaces: switching to one that does not exist yet makes it,
        // as i3 does.
        app.run_command("workspace 2");
        app.run_command("workspace 3");
        assert_eq!(here(&app), 3);

        app.run_command("workspace next");
        assert_eq!(here(&app), 1, "next wraps");
        app.run_command("workspace prev");
        assert_eq!(here(&app), 3, "and prev wraps the other way");

        // `back` returns to where we came from.
        app.run_command("workspace 1");
        assert_eq!(here(&app), 1);
        app.run_command("workspace back");
        assert_eq!(here(&app), 3, "back to the one we left");
        app.run_command("workspace back");
        assert_eq!(here(&app), 1, "and back again — it is a toggle");

        // Switching to the workspace you are ALREADY on does not make `back`
        // point at itself.
        app.run_command("workspace 1");
        app.run_command("workspace 1");
        app.run_command("workspace back");
        assert_eq!(here(&app), 3, "still the last one actually left");
    }

    /// And a pane can be MOVED to a relative workspace — i3's
    /// `move container to workspace next|prev|back`.
    #[test]
    fn a_pane_moves_to_a_relative_workspace() {
        let mut app = sample_app();
        app.slide_ms = 0;
        // Panes on the CURRENT workspace, not in the whole tree.
        let panes = |a: &App| {
            let Tile::Split {
                children, focused, ..
            } = &a.tree
            else {
                panic!("a strip")
            };
            let mut v = Vec::new();
            children[*focused].leaf_ids(&mut v);
            v.len()
        };
        app.run_command("workspace 2");
        // Two here, so moving one does not empty the workspace and renumber the
        // rest under the test.
        app.tree
            .add_widget(None, super::super::tile::WidgetSpec::new("health"));
        assert_eq!(panes(&app), 2);

        app.run_command("move prev");
        assert!(
            app.status().0.contains('1'),
            "it says where it went: {}",
            app.status().0
        );
        assert_eq!(panes(&app), 1, "one pane left this workspace");
    }

    /// **`mod-s` / `mod-v` change the container's LAYOUT and nothing else.**
    ///
    /// Regression: setting a container's layout to match its parent's used to
    /// merge it away — `Cols[a Rows[b c]]` with the inner container set to
    /// columns became `Cols[a b c]`. The container the operator was addressing
    /// was gone, with its identity, its theme override, its `fixed` flag and its
    /// weights, and its two panes were redistributed across the whole row. A
    /// layout key that dissolves the thing it is aimed at is not a layout key.
    #[test]
    fn a_layout_key_changes_the_layout_and_nothing_else() {
        let mut app = sample_app();
        app.slide_ms = 0;
        // A workspace holding a pane and a nested container of two.
        app.tree = Tile::split(
            SplitLayout::Tabbed,
            vec![Tile::split(
                SplitLayout::Cols,
                vec![
                    Tile::leaf("health"),
                    Tile::split(
                        SplitLayout::Rows,
                        vec![Tile::leaf("health"), Tile::leaf("perf")],
                    ),
                ],
            )],
        );
        let _ = frame(&mut app, 120, 30);

        // Focus a pane INSIDE the nested container, so it is what a layout key
        // acts on.
        let inner_leaf = {
            let inner = app.tree.at_path(&[0, 1]).expect("the container");
            let mut v = Vec::new();
            inner.leaf_ids(&mut v);
            v[0]
        };
        app.tree.focus_leaf(inner_leaf);
        // Give it something to lose.
        assert!(app.tree.with_container_config(None, |c| {
            c.insert("theme".into(), serde_json::json!({"accent": "#ff0000"}));
        }));
        let inner_id = app.tree.at_path(&[0, 1]).expect("the container").id();

        // Columns — the SAME orientation as its parent, which is the case that
        // used to dissolve it. `alt-B` is `layout splith` (i3 binds no key for
        // it; the unshifted `alt-b` is i3's `split h`, which ADDS a container).
        app.handle_key(alt(KeyCode::Char('B')));

        let inner = app.tree.at_path(&[0, 1]).expect("the container survives");
        assert_eq!(
            inner.id(),
            inner_id,
            "the same container, not a rebuilt one"
        );
        let mut kinds = Vec::new();
        inner.leaf_ids(&mut kinds);
        assert_eq!(kinds.len(), 2, "still holding its own two panes");
        assert!(
            inner
                .container_config()
                .is_some_and(|c| c.contains_key("theme")),
            "and its theme override survived"
        );
        let Tile::Split { layout, .. } = inner else {
            panic!("still a container")
        };
        assert_eq!(*layout, SplitLayout::Cols, "and the layout DID change");
    }

    /// **Navigate to a container, set its layout, then add into it.**
    ///
    /// The workflow i3 gives you with `focus parent` — and `add` was the one
    /// container verb that did not follow the selection. `container_path` is the
    /// single resolver every other one uses; `add` inserted beside the focused
    /// PANE in its own parent instead, so selecting a container and setting its
    /// layout before adding did not do what it says: the layout that applied was
    /// the inner container's.
    #[test]
    fn add_goes_into_the_container_that_was_selected() {
        let mut app = sample_app();
        app.slide_ms = 0;
        // A workspace: a pane beside a container of two.
        app.tree = Tile::split(
            SplitLayout::Tabbed,
            vec![Tile::split(
                SplitLayout::Cols,
                vec![
                    Tile::leaf("health"),
                    Tile::split(
                        SplitLayout::Rows,
                        vec![Tile::leaf("health"), Tile::leaf("perf")],
                    ),
                ],
            )],
        );
        let _ = frame(&mut app, 120, 30);
        // Focus a pane inside the inner container.
        let inner_leaf = {
            let inner = app.tree.at_path(&[0, 1]).expect("the container");
            let mut v = Vec::new();
            inner.leaf_ids(&mut v);
            v[0]
        };
        app.tree.focus_leaf(inner_leaf);

        // With NOTHING selected, `add` lands beside the focused pane, inside the
        // inner container — the behaviour that already existed.
        app.tree
            .add_widget(None, super::super::tile::WidgetSpec::new("health"));
        let inner = app.tree.at_path(&[0, 1]).expect("the container");
        let mut kinds = Vec::new();
        inner.leaf_ids(&mut kinds);
        assert_eq!(kinds.len(), 3, "into the pane's own container");

        // Now SELECT the outer container — `focus parent`, twice, to step past
        // the inner one — and add again.
        app.tree.focus_leaf(inner_leaf);
        app.run_action_for_test("focus-parent");
        app.run_action_for_test("focus-parent");
        let outer_id = app.tree.at_path(&[0]).expect("the workspace").id();
        assert_eq!(
            app.selected,
            Some(outer_id),
            "the outer container is selected"
        );

        app.tree
            .add_widget(app.selected, super::super::tile::WidgetSpec::new("health"));

        // It went into the SELECTED container, not the focused pane's.
        let outer = app.tree.at_path(&[0]).expect("the workspace");
        let Tile::Split { children, .. } = outer else {
            panic!("a container")
        };
        assert_eq!(
            children.len(),
            3,
            "bots, the inner container, and the new one"
        );
        let inner = app.tree.at_path(&[0, 1]).expect("the container");
        let mut kinds = Vec::new();
        inner.leaf_ids(&mut kinds);
        assert_eq!(kinds.len(), 3, "and the inner one did not grow");
    }

    /// `mod-v` / `mod-b` make a NEW container around what is selected.
    ///
    /// i3's `split v` / `split h`. The verbs existed but had no key at all —
    /// unbinding them from the layout keys was right, since arranging what is
    /// there and putting something new there are two acts, but it left the only
    /// verb that CREATES a container reachable only as `:split-rows`.
    #[test]
    fn a_split_key_makes_a_new_container() {
        let mut app = sample_app();
        app.slide_ms = 0;
        let _ = frame(&mut app, 120, 30);
        let before = app.tree.pane_count();

        // The picker opens — a new container needs something to put in it.
        app.handle_key(alt(KeyCode::Char('b')));
        assert!(app.picker.is_some(), "mod-b opens the picker to place into");
        app.handle_key(key(KeyCode::Enter, false));

        assert_eq!(app.tree.pane_count(), before + 1, "a pane was placed");
        // The focused pane's parent is a NEW Cols container holding both.
        let path = app.tree.focus_path();
        let parent = app.tree.at_path(&path[..path.len() - 1]).expect("a parent");
        let Tile::Split {
            layout, children, ..
        } = parent
        else {
            panic!("a container")
        };
        assert_eq!(*layout, SplitLayout::Cols, "of the orientation asked for");
        assert_eq!(children.len(), 2, "the old pane and the new one");
    }

    /// **A FLOAT never covers the status bar**, at any size the terminal can be.
    ///
    /// The bar carries the danger banner — a forced safety signal — and a float
    /// centred on the whole frame sat on top of it on a short terminal.
    ///
    /// **This test asserted nothing for a long time.** It pressed `e` and `E`
    /// to detach an editor that had been deleted, so no float ever opened, and
    /// both its assertions were trivially true of an ordinary frame: the status
    /// bar always contains the pane kind, and text from a float that does not
    /// exist is never on screen. It passed, and it was testing the empty
    /// program.
    ///
    /// That is the class the tracked-open list names: **a test that can only
    /// see a thing through frame text will, as the thing moves, quietly start
    /// seeing nothing.** The fix is the one that class needs — assert the
    /// PRECONDITION on state, so the test fails loudly the day its fixture
    /// stops producing the situation it exists to check, and keep frame text
    /// for the content only.
    #[test]
    fn a_float_never_covers_the_status_bar() {
        let mut app = sample_app();
        app.slide_ms = 0;
        let _ = frame(&mut app, 80, 24);
        app.run_action_for_test("float-toggle");

        // THE PRECONDITION, on state. Without this the loop below is a loop
        // over an ordinary tiled frame, which is exactly how it died before.
        assert_eq!(
            app.floats.len(),
            1,
            "the fixture did not float anything, so the rest tests nothing"
        );

        for (w, h) in [(80, 24), (60, 14), (46, 12), (40, 10), (20, 6)] {
            let f = frame(&mut app, w, h);
            let last = f.lines().rfind(|l| !l.trim().is_empty());
            let bar = last.unwrap_or("");
            assert!(!bar.is_empty(), "the status bar is gone at {w}x{h}:\n{f}");
            // The float is drawn with a FRAME, and its frame is what would land
            // on the bar. A box-drawing character on the bottom row means it
            // did — checked on the row itself rather than on the whole frame,
            // because the float legitimately draws box characters elsewhere.
            assert!(
                !bar.contains('\u{2502}') && !bar.contains('\u{2514}') && !bar.contains('\u{2500}'),
                "a float's frame landed on the status bar at {w}x{h}:\n{f}"
            );
            // And the bar still says what it always says.
            assert!(
                bar.contains("health") || bar.contains(':'),
                "the status bar lost its content at {w}x{h}:\n{f}"
            );
        }
    }

    /// THE input-ownership rule, asserted directly rather than one bug at a
    /// time: while anything owns the keyboard, no shortcut fires **out of what
    /// somebody is typing**.
    ///
    /// Both of the bugs this refactor was for — `E` detaching mid-rename and
    /// `Ctrl-w h` jumping to the HELP tab — were this rule being broken by a
    /// misplaced `if`. Every owner is exercised here, so a new shortcut added
    /// above the match fails this test rather than shipping.
    ///
    /// Driven off `Owner::ALL` through the shared [`set_up_owner`] fixture, not
    /// a list written out here. It DID have its own list, and the list went
    /// stale the moment two owners were removed: it exercised `detail field`
    /// and `dropdown`, which no longer exist, and would silently have skipped
    /// any owner added since. One list, in the enum.
    ///
    /// TWO classes, and the split is the design rather than an exception. A
    /// TYPING owner claims the keyboard outright. The config editor is a widget
    /// in a pane, so it claims BARE keys only and the window chords pass
    /// through — without that its own pane could not be closed, moved or split,
    /// and a widget you cannot manage as a pane is an overlay wearing a pane's
    /// clothes.
    ///
    /// The probe used to press `E`/`A`/`H` before the `Alt` chords. Under the
    /// editor those bare letters leave a key SEQUENCE half-built, and a pending
    /// sequence swallows what follows — so `alt-f` was eaten by the trie, the
    /// assertion held, and it proved nothing about the editor at all. That is
    /// how the editor broke this rule for as long as it did without the test
    /// noticing. Each probe now starts from a clean `pending`.
    #[test]
    fn no_shortcut_fires_while_anything_owns_the_keyboard() {
        let mut checked = 0;
        for owner in Owner::ALL {
            if owner == Owner::None {
                continue; // nobody owns it — that is the control case, below
            }
            let mut app = sample_app();
            let _ = frame(&mut app, 80, 20);
            set_up_owner(&mut app, owner);
            assert_eq!(
                app.input_owner(),
                owner,
                "{owner:?}: the fixture did not put it in charge"
            );

            // Counted from a FRESH frame, after the fixture has run. `leaf_hits`
            // is last frame's, and `Owner::Form` is now set up by placing a real
            // config pane rather than by filling a slot — so the stale count was
            // one short and the probe below would have read the fixture's own
            // pane as a split it caused.
            let _ = frame(&mut app, 80, 20);
            let panes = app.leaf_hits.len();
            // `A`/`H` jump tabs — in normal use. BARE keys, so no owner may
            // turn one into a window action.
            for c in ['E', 'A', 'H'] {
                app.handle_key(key(KeyCode::Char(c), false));
            }
            let _ = frame(&mut app, 80, 20);
            assert_eq!(app.leaf_hits.len(), panes, "{owner:?}: no split");
            assert!(!app.quit, "{owner:?}: nothing quit");

            // THE BARE MOTION KEYS, which is where this rule actually leaked.
            // `E`/`A`/`H` are not bound at `pane` level, so an owner could let
            // every one of them through and still pass — and two did: bare `j`
            // in an open dropdown moved the FOCUS to the pane below while the
            // list stayed on the pane the operator had left. A leak here is
            // invisible on screen and undismissable, so it is asserted on the
            // focused pane rather than on anything drawn.
            app.pending.reset();
            let focused = app.focused_pane().map(Tile::id);
            for c in ['j', 'k', 'h', 'l'] {
                app.handle_key(key(KeyCode::Char(c), false));
                // After EACH key, not after all four: `h` then `l` walk to the
                // pane alongside and back, and a probe that only looked at the
                // end would read that round trip as nothing having happened.
                assert_eq!(
                    app.focused_pane().map(Tile::id),
                    focused,
                    "{owner:?}: bare `{c}` reached the window manager"
                );
            }

            // The MODIFIED probe, from a clean pending: `alt-f` zooms. One
            // bool that flips, where a split leaves the leaf COUNT unchanged
            // and so cannot tell a swallowed key from a key that did nothing.
            app.pending.reset();
            assert!(!app.fullscreen, "{owner:?}: the probe starts un-zoomed");
            app.handle_key(alt(KeyCode::Char('f')));
            // A WIDGET IN A PANE keeps the window chords working through it —
            // otherwise its own pane could not be closed, moved or split, which
            // is the whole difference between a widget and the overlay it used
            // to be. Such a surface claims BARE keys only; `$mod` is the window
            // manager's at every level, and that reservation is precisely what
            // lets it claim every bare key there is.
            //
            // Four of them now: the config editor and its source dropdown, and
            // a row-action menu and its parameter form. The row menu is drawn
            // inside the pane it was opened on and is the same kind of thing —
            // a menu that trapped the operator in a pane they could not zoom or
            // close would be the overlay behaviour this rule exists to prevent.
            let in_pane = matches!(
                owner,
                Owner::Form | Owner::Dropdown | Owner::RowMenu | Owner::RowForm
            );
            assert_eq!(
                app.fullscreen,
                in_pane,
                "{owner:?}: `alt-f` must {} while it owns the keyboard",
                if in_pane {
                    "still act — a widget claims bare keys only"
                } else {
                    "be swallowed"
                }
            );
            checked += 1;
        }
        assert_eq!(
            checked,
            Owner::ALL.iter().filter(|o| **o != Owner::None).count(),
            "every owner that can hold the keyboard must be exercised"
        );

        // And with nobody owning it, `alt-f` DOES act — the guarantee is "not
        // while typing", not "never". Without this control case the test would
        // pass just as well against a console where `alt-f` did nothing at all.
        let mut app = sample_app();
        let _ = frame(&mut app, 80, 20);
        assert_eq!(app.input_owner(), Owner::None);
        app.handle_key(alt(KeyCode::Char('f')));
        assert!(app.fullscreen, "with nobody typing, `alt-f` zooms");

        // And the bare-motion probe above BITES: with nobody owning the
        // keyboard, `l` moves the focus. Without this the loop would pass just
        // as well against a console where `l` did nothing at all — which is
        // exactly the shape that let the dropdown leak go unnoticed.
        let mut app = App::new(Tile::split(
            SplitLayout::Tabbed,
            vec![Tile::split(
                SplitLayout::Cols,
                vec![Tile::leaf("health"), Tile::leaf("health")],
            )
            .named("w")],
        ));
        app.slide_ms = 0;
        let _ = frame(&mut app, 80, 20);
        assert_eq!(app.input_owner(), Owner::None);
        let focused = app.focused_pane().map(Tile::id);
        app.handle_key(key(KeyCode::Char('l'), false));
        assert_ne!(
            app.focused_pane().map(Tile::id),
            focused,
            "with nobody typing, bare `l` moves the focus"
        );
    }

    // REMOVED WITH THE CONFIG EDITOR: `the_config_body_shows_the_row_the_
    // _cursor_is_on`, which opened the editor on a widget's FILTERS tab, walked
    // the cursor down with `j` and asserted the marked row was the one `d`
    // deleted. `config.rs` is deleted and a pane has no config to edit.
    //
    // THE INVARIANT IS STILL LIVE and this class has already shipped twice:
    // `j`/`k` moved an edit cursor and `d` deleted the row it was on while the
    // body drew NOTHING for it, so the operator was deleting a rule they could
    // not see selected. The generated form (docs/planning/console-plugins.md
    // §5) inherits the hazard the moment its item list mixes manifest-derived
    // rows with pane-derived ones — the cursor and the delete must index the
    // same list. Re-test it there.

    #[test]
    fn renders_tab_strip_and_pane_body() {
        let mut app = sample_app();
        let f = frame(&mut app, 100, 16);
        assert!(f.contains("MONITOR"), "tab strip (uppercase): {f}");
        // The BODY draws too — a frame with a strip and nothing under it is
        // the failure this test was written to catch. It asserted on the rows
        // a widget drew; while the data layer is gone the body is the kind's
        // placeholder, so that is what it checks.
        assert!(
            f.contains(&placeholder("health")),
            "the pane drew a body: {f}"
        );
    }

    #[test]
    fn resize_mode_enters_resizes_and_esc_exits() {
        let mut app = App::new(workspace(Tile::split(
            SplitLayout::Cols,
            vec![Tile::leaf("health"), Tile::leaf("perf")],
        )));
        assert_eq!(app.mode, "normal");
        // Ctrl-w r → resize mode
        app.handle_key(alt(KeyCode::Char('r')));
        assert_eq!(app.mode, "resize");
        let f = frame(&mut app, 100, 16);
        // The status bar's mode block carries this now — `R` for resize, the
        // lualine/vim convention, in place of the old `-- RESIZE --` line.
        let bar = f.lines().last().expect("a status bar");
        assert!(bar.starts_with(" R "), "mode block: {bar:?}");
        // 'l' grows width in resize mode (not a normal-mode binding). The
        // weights that move are the WORKSPACE's, one level below the root.
        let w0 = |app: &App| match &app.tree {
            Tile::Split { children, .. } => match &children[0] {
                Tile::Split { weights, .. } => weights[0],
                _ => 0,
            },
            _ => 0,
        };
        let before = w0(&app);
        app.handle_key(key(KeyCode::Char('l'), false));
        let after = w0(&app);
        assert!(after > before, "resize grew width: {before} -> {after}");
        // Esc returns to normal
        app.handle_key(key(KeyCode::Esc, false));
        assert_eq!(app.mode, "normal");
    }

    #[test]
    fn ctrl_w_n_opens_picker_and_places_chosen_widget() {
        let mut app = sample_app();
        app.handle_key(alt(KeyCode::Char('d'))); // add → picker opens
        assert!(app.picker.is_some());
        let f = frame(&mut app, 100, 16);
        assert!(f.contains("add widget"), "picker overlay: {f}");
        // TYPE to find it. `j` no longer walks the list — it is a letter, and
        // every kind worth naming has letters in it.
        let target = "health";
        for c in target.chars() {
            app.handle_key(key(KeyCode::Char(c), false));
        }
        assert_eq!(
            app.picker.as_ref().map(|p| p.matches()[0].0),
            Some(target),
            "the typed kind is the top match"
        );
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
                Tile::leaf("health").named("one"),
                Tile::leaf("health").named("two"),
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
    fn clicking_a_pane_focuses_it() {
        // A cols split of two leaves; click the second pane → focus moves to it.
        let tree = Tile::split(
            SplitLayout::Tabbed,
            vec![Tile::split(
                SplitLayout::Cols,
                vec![Tile::leaf("health"), Tile::leaf("perf")],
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

    // REMOVED WITH THE WIDGET LAYER: `a_widgets_interaction_mode_is_visible_in_
    // _the_status_bar`, which pressed `v` and asserted `VISUAL` appeared on the
    // status bar. A pane has no interaction mode to show while there is no
    // widget inside it, so the test asserted on a screen the console can no
    // longer draw.
    //
    // THE INVARIANT IS STILL LIVE and must be re-tested when panes gain modes
    // again: taking the mode off the pane border (3c3258d) left it displayed
    // NOWHERE — the status bar's mode block is the KEYMAP's mode, not the
    // pane's — so `v` changed nothing on screen while `y`, `d` and `e` all
    // silently did something different. A mode that is entered must be visible.

    /// Help is a centred PAGE, not a drawer. It is something you stop and read,
    /// so it takes the middle of the body rather than rising from the bottom
    /// edge clipped to a fraction of the height — which cut off the very list
    /// it exists to show.
    #[test]
    fn the_help_page_is_centred_and_never_covers_the_bars() {
        let mut app = sample_app();
        app.slide_ms = 0; // about geometry, not motion
        app.show_keys();

        let f = frame(&mut app, 100, 30);
        let lines: Vec<String> = f.lines().map(str::to_string).collect();
        let top = lines
            .iter()
            .position(|l| l.contains("┌ help"))
            .expect("the overlay is drawn");
        let bottom = lines
            .iter()
            .rposition(|l| l.contains('│') || l.contains('└'))
            .expect("the overlay has a bottom");

        // The LAST line is the status bar and must be untouched — the operator
        // has to be able to see the mode, any alarm, and the clock. Checked by
        // its shape (the mode block leads it) rather than by its words, which
        // are whatever the console last had to say.
        assert!(
            lines.last().expect("a bar line").starts_with(" N "),
            "the page must not reach the status bar: {:?}",
            lines.last()
        );

        // Centred: the gap above it is within a row of the gap below. A drawer
        // pinned to the bottom fails this, which is the regression to catch.
        let above = top;
        let below = lines.len().saturating_sub(bottom + 1);
        // It FLOATS rather than being pinned to an edge — the regression this
        // test exists for is the page becoming a bottom drawer again. Exact
        // centring is `ui::centered`'s job and is asserted there; here the page
        // is three quarters of the BODY, so the margins are small and unequal
        // by the chrome rows the body does not include.
        assert!(above > 0, "it floats rather than starting at the top edge");
        assert!(below > 0, "and does not reach the bottom edge: {below}");
    }

    #[test]
    fn the_key_overlay_slides_up_and_lists_the_active_bindings() {
        let mut app = sample_app();
        let closed = frame(&mut app, 80, 24);
        assert!(!closed.contains("┌ help"), "closed by default");

        app.show_keys();
        assert!(app.animating(), "a fresh open is still sliding");
        // Mid-slide it is anchored to the bottom, not centred.
        let mid = frame(&mut app, 80, 24);
        assert!(mid.contains("┌ help") || app.animating(), "{mid}");

        // Once settled it lists the bindings ACTIVE in the current mode, and
        // the command line, which is an affordance rather than a binding.
        app.keys_since = Some(Instant::now() - Duration::from_millis(app.slide_ms as u64 + 50));
        assert!(!app.animating(), "the slide finishes");
        let open = frame(&mut app, 80, 24);
        assert!(open.contains("┌ help"), "{open}");
        // The page is grouped by layer and scrolls, so what is visible is the
        // FIRST section — not everything. `command line` lives with the other
        // `:` commands at the end, and reaching it is the scroll test's job.
        assert!(open.contains("NAV"), "the first tab is shown: {open}");
        let first = app
            .keymap
            .help_sections(&app.mode)
            .into_iter()
            .next()
            .expect("a section");
        assert!(
            first.1.iter().take(3).any(|r| open.contains(&r.keys)),
            "its bindings are listed: {open}"
        );

        // `Esc` dismisses it, and the clock is cleared with it — a stale
        // open-time would make the next open skip its animation. Only Esc (and
        // the F1 that opened it) closes: every other key is a search term.
        app.handle_key(key(KeyCode::Esc, false));
        assert!(app.keys_since.is_none(), "the slide clock is reset");
        let after = frame(&mut app, 80, 24);
        assert!(!after.contains("┌ help"), "{after}");
    }

    /// Commands and bindings share one namespace: a binding whose action names
    /// a command runs that command.
    #[test]
    fn a_key_binding_can_name_a_command() {
        let mut app = sample_app();
        app.keymap
            .overlay(super::super::super::input::trie::load_bindings(
                r#"[{"mode":"normal","keys":"ctrl-f","action":"search"}]"#,
            ));
        app.handle_key(KeyEvent::new(
            KeyCode::Char('f'),
            crossterm::event::KeyModifiers::CONTROL,
        ));
        assert!(
            app.status().0.contains("search"),
            "the binding ran the command: {}",
            app.status().0
        );

        // A binding naming nothing is REPORTED — a silent no-op key would look
        // like a broken keyboard.
        app.keymap
            .overlay(super::super::super::input::trie::load_bindings(
                r#"[{"mode":"normal","keys":"ctrl-g","action":"nonsense"}]"#,
            ));
        app.handle_key(KeyEvent::new(
            KeyCode::Char('g'),
            crossterm::event::KeyModifiers::CONTROL,
        ));
        assert!(app.status().0.contains("nonsense"), "{}", app.status().0);
    }

    #[test]
    fn an_unknown_command_points_at_the_listing() {
        let mut app = sample_app();
        app.run_command("frobnicate");
        assert!(
            app.status().0.contains("unknown command"),
            "{}",
            app.status().0
        );
        assert!(app.status().0.contains(":commands"), "{}", app.status().0);
        // ...and the listing itself covers the whole registry.
        app.run_command("commands");
        for c in super::super::super::input::command::ALL {
            assert!(app.status().0.contains(c.name), "{} listed", c.name);
        }
    }

    /// A test must never write the layout of whoever ran `cargo test`.
    ///
    /// `App::new` fills `layout_path` from the operator's own config directory,
    /// and forty-odd tests call it. Any one of them reaching a save — `:write`,
    /// `:wq`, or SAVE in the config editor — would have overwritten a real
    /// workspace, silently and with nothing to warn about it.
    #[test]
    fn a_test_app_never_points_at_the_real_layout_file() {
        let app = sample_app();
        assert_ne!(
            app.layout_path,
            layout_path(None),
            "a test app must not be able to save over the real layout"
        );
        // And a save actually lands on the scratch path rather than failing.
        let mut app = app;
        app.run_command("write");
        assert!(app.layout_path.exists(), "saved somewhere harmless");
        let _ = std::fs::remove_file(&app.layout_path);
    }

    /// Every command in the registry has a dispatch arm behind it.
    ///
    /// `run_action` matches on the command NAME, and its fallback reports
    /// "registered but not implemented" — but only to an operator who happens
    /// to type it. Nothing checked at build time, so a command added to the
    /// table and not to the match shipped as an entry that appears in
    /// `:commands`, completes on the `:` line, and does nothing when run.
    ///
    /// The same class as a widget forgetting a trait method: correctness by
    /// remembering, which is the kind this codebase converts into a test.
    #[test]
    fn every_registered_command_is_actually_implemented() {
        for c in super::super::super::input::command::ALL {
            let mut app = sample_app();
            app.run_command(c.name);
            assert!(
                !app.status().0.contains("not implemented"),
                "`{}` is in the registry with no dispatch arm: {}",
                c.name,
                app.status().0
            );
            assert!(
                !app.status().0.contains("unknown command"),
                "`{}` does not resolve: {}",
                c.name,
                app.status().0
            );
            // And by every alias, which is the spelling an operator's muscle
            // memory reaches for.
            for a in c.aliases {
                let mut app = sample_app();
                app.run_command(a);
                assert!(
                    !app.status().0.contains("not implemented")
                        && !app.status().0.contains("unknown command"),
                    "alias `{a}` of `{}`: {}",
                    c.name,
                    app.status().0
                );
            }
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
            all.iter().any(|h| matches!(h.item, FindItem::Pane { .. })),
            "open panes are findable"
        );
        assert!(
            all.iter()
                .any(|h| matches!(h.item, FindItem::Widget { .. })),
            "placeable widgets are findable"
        );

        // Typing filters, case-insensitively, and the drawer shows the result.
        let target = all
            .iter()
            .find_map(|h| match &h.item {
                FindItem::Pane { label, id, .. } => Some((label.clone(), *id)),
                _ => None,
            })
            .expect("a pane");
        for c in target.0.to_uppercase().chars() {
            app.handle_key(key(KeyCode::Char(c), false));
        }
        let shown = frame(&mut app, 100, 30);
        assert!(shown.contains("find ·"), "the float is drawn: {shown}");
        assert!(
            app.find_matches()
                .iter()
                .any(|h| h.item.label() == target.0),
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
            .position(|h| matches!(h.item, FindItem::Widget { .. }))
            .expect("a widget entry");
        app.find.as_mut().unwrap().sel = idx;
        app.handle_key(key(KeyCode::Enter, false));

        assert!(app.find.is_none());
        let after = app.tree.focused_leaf().map(Tile::id);
        assert_ne!(after, before, "focus moved to the newly placed widget");
    }

    /// The picker is a search BOX: typing filters it fuzzily, the arrows move
    /// the selection, and the letters that were typed go into the query rather
    /// than being read as motions.
    #[test]
    fn the_widget_picker_filters_fuzzily_as_you_type() {
        let mut app = sample_app();
        app.open_picker(Place::Add);
        let all = app.picker.as_ref().expect("open").matches().len();
        assert_eq!(
            all,
            super::super::super::widget::kind::catalog().len(),
            "the whole catalogue to start: {all}"
        );
        assert!(
            all > 1,
            "a one-entry picker cannot narrow, so this proves nothing"
        );

        // A SCATTERED query, not a prefix — the same matcher the `:` line and
        // the finder use, so `hlt` reaches `health` wherever it is typed.
        for c in "hlt".chars() {
            app.handle_key(key(KeyCode::Char(c), false));
        }
        let p = app.picker.as_ref().expect("still open");
        assert_eq!(p.query, "hlt", "the letters went into the query");
        assert_eq!(p.matches()[0].0, "health", "a subsequence found it");
        assert!(p.matches().len() < all, "and the list narrowed");
        // The matched positions come back with it, so the list can light them.
        let (kind, matched) = &p.matches()[0];
        let chars: Vec<char> = kind.chars().collect();
        for (q, at) in "hlt".chars().zip(matched) {
            assert_eq!(chars[*at], q);
        }

        // `Ctrl-W` clears the word rather than typing a `w` into it.
        app.handle_key(key(KeyCode::Char('w'), true));
        assert_eq!(app.picker.as_ref().expect("open").query, "");

        // The ARROWS move the selection; `j` would be a letter. Checked on the
        // unfiltered list, where there is somewhere to move to.
        let before = app.picker.as_ref().expect("open").sel;
        app.handle_key(key(KeyCode::Down, false));
        let after = app.picker.as_ref().expect("open").sel;
        assert_ne!(after, before, "the arrow moved it");
        app.handle_key(key(KeyCode::Char('j'), false));
        assert!(
            app.picker.as_ref().expect("open").query.ends_with('j'),
            "`j` is typed, not a motion"
        );
    }

    /// `↑`/`↓` navigate the picker, end to end: opened by the real key
    /// sequence, driven by real key events, asserted on what is DRAWN.
    ///
    /// Asserted on the rendered marker rather than on `sel`, because a
    /// selection that moves in the state and not on screen is the same bug as
    /// one that does not move at all.
    #[test]
    fn up_and_down_navigate_the_widget_picker() {
        let mut app = sample_app();
        app.handle_key(alt(KeyCode::Char('d')));
        assert!(app.picker.is_some(), "the picker is open");

        // Which kind carries the ▸ marker in the drawn frame.
        let marked = |app: &mut App| -> String {
            frame(app, 80, 24)
                .lines()
                .find(|l| l.contains('▸'))
                .map(|l| {
                    l.split('▸')
                        .nth(1)
                        .unwrap_or_default()
                        .trim_matches(|c: char| c == ' ' || c == '│')
                        .to_string()
                })
                .unwrap_or_default()
        };

        let first = marked(&mut app);
        assert!(!first.is_empty(), "something is marked to begin with");

        app.handle_key(key(KeyCode::Down, false));
        let second = marked(&mut app);
        assert_ne!(second, first, "↓ moved the selection");

        app.handle_key(key(KeyCode::Down, false));
        let third = marked(&mut app);
        assert_ne!(third, second, "↓ again");

        app.handle_key(key(KeyCode::Up, false));
        assert_eq!(marked(&mut app), second, "↑ walked it back");

        // Key REPEAT navigates too — holding an arrow down delivers Repeat, and
        // the run loop passes everything that is not a Release.
        let mut held = key(KeyCode::Down, false);
        held.kind = KeyEventKind::Repeat;
        app.handle_key(held);
        assert_eq!(marked(&mut app), third, "a held arrow keeps moving");

        // Wrapping, so the end of the list is not a dead end: from the top,
        // ↑ goes to the last entry.
        while marked(&mut app) != *app.picker.as_ref().unwrap().items.first().unwrap() {
            app.handle_key(key(KeyCode::Up, false));
        }
        app.handle_key(key(KeyCode::Up, false));
        assert_eq!(
            marked(&mut app),
            *app.picker.as_ref().unwrap().items.last().unwrap(),
            "↑ from the top wraps to the end"
        );

        // And Enter places what is marked.
        let chosen = marked(&mut app);
        app.handle_key(key(KeyCode::Enter, false));
        assert!(app.picker.is_none(), "closed");
        let mut kinds = Vec::new();
        fn walk(t: &Tile, out: &mut Vec<String>) {
            match t {
                Tile::Leaf { widget, .. } => out.push(widget.kind.clone()),
                Tile::Split { children, .. } => children.iter().for_each(|c| walk(c, out)),
            }
        }
        walk(&app.tree, &mut kinds);
        assert!(kinds.contains(&chosen), "placed {chosen}: {kinds:?}");
    }

    /// The box says what keys work. `↑`/`↓` navigating a list you are also
    /// typing into is not something an operator has reason to assume, so a key
    /// with no hint is a key nobody tries.
    #[test]
    fn the_picker_names_its_keys() {
        let mut app = sample_app();
        app.open_picker(Place::Add);
        let f = frame(&mut app, 80, 24);
        for hint in ["type", "filter", "↑↓", "move", "place", "esc", "cancel"] {
            assert!(f.contains(hint), "the box names {hint:?}: {f}");
        }
        // The hint is chrome, not a row the list may draw over: the last
        // matching kind still has a row of its own.
        let items = app.picker.as_ref().unwrap().items.clone();
        let shown = items.iter().filter(|k| f.contains(k.as_str())).count();
        assert!(shown > 0, "kinds are still listed: {f}");
    }

    /// Enter on a query that matches nothing says so and stays open — closing
    /// on a query still being edited would throw the typing away.
    #[test]
    fn the_picker_refuses_to_place_nothing() {
        let mut app = sample_app();
        app.open_picker(Place::Add);
        for c in "zzqqzz".chars() {
            app.handle_key(key(KeyCode::Char(c), false));
        }
        assert!(app.picker.as_ref().expect("open").matches().is_empty());
        app.handle_key(key(KeyCode::Enter, false));
        assert!(app.picker.is_some(), "still open, with the query intact");
        assert!(
            app.status().0.contains("nothing matched"),
            "{}",
            app.status().0
        );
        // Esc still gets out.
        app.handle_key(key(KeyCode::Esc, false));
        assert!(app.picker.is_none());
    }

    /// An app with one floated pane, drawn once so its rect is known.
    fn float_app() -> App {
        let mut app = sample_app();
        app.slide_ms = 0;
        app.handle_key(alt(KeyCode::Char('v')));
        app.handle_key(key(KeyCode::Enter, false));
        let _ = frame(&mut app, 120, 30);
        app.handle_key(alt(KeyCode::Char(' ')));
        let _ = frame(&mut app, 120, 30);
        assert_eq!(app.float_rects.len(), 1, "one float, drawn");
        app
    }

    /// A float is drawn OVER the tiling layer, and a click on it reaches the
    /// float rather than the pane it covers.
    #[test]
    fn a_float_is_drawn_on_top_and_clicks_land_on_it() {
        let mut app = sample_app();
        app.slide_ms = 0;
        app.handle_key(alt(KeyCode::Char('v')));
        app.handle_key(key(KeyCode::Enter, false));
        let _ = frame(&mut app, 110, 24);
        app.handle_key(alt(KeyCode::Char(' ')));
        let floated = app.focused_pane().map(Tile::id).expect("floating");
        let _ = frame(&mut app, 110, 24);

        // Click the middle of the float's own hitbox.
        let hit = app
            .leaf_hits
            .iter()
            .rev()
            .find(|h| h.id == floated)
            .copied()
            .expect("the float was drawn");
        app.handle_mouse(hit.inner.x + 1, hit.inner.y + 1);
        assert_eq!(
            app.focused_pane().map(Tile::id),
            Some(floated),
            "the click reached the float, not the pane behind it"
        );
    }

    /// A float is dragged by its HEADER — its title row — and carries the
    /// grab point with it, so it moves with the pointer rather than jumping a
    /// corner to it.
    #[test]
    fn a_float_is_dragged_by_its_header() {
        let mut app = float_app();
        let body = app.last_body.expect("a body was laid out");
        let before = app.float_rects[0];

        // Grab the middle of the header, not the grip at its right end.
        let grab_x = before.x + before.width / 2;
        assert!(
            app.press_float_header(grab_x, before.y),
            "the header took it"
        );
        assert!(app.drag.is_some(), "a drag is live");

        // Move down-right by a few cells; the float follows by the same.
        app.drag_float(grab_x + 6, before.y + 3, body);
        let _ = frame(&mut app, 120, 30);
        let after = app.float_rects[0];
        assert!(
            after.x > before.x && after.y > before.y,
            "{before:?} → {after:?}"
        );
        assert_eq!(after.width, before.width, "moving does not resize");
        assert_eq!(after.height, before.height);

        app.end_drag();
        assert!(app.drag.is_none(), "the button came up");
        // And it stayed put rather than springing back.
        let _ = frame(&mut app, 120, 30);
        assert_eq!(app.float_rects[0], after);
    }

    /// A press on the BODY of a float is the widget's, not the window
    /// manager's. A pane that moved whenever a data row was clicked would be
    /// unusable — which is the whole reason a title bar exists.
    #[test]
    fn dragging_only_starts_from_the_header() {
        let mut app = float_app();
        let r = app.float_rects[0];
        assert!(
            !app.press_float_header(r.x + 2, r.y + 2),
            "the body is not a handle"
        );
        assert!(app.drag.is_none());
        // Nor is the row below it, nor one above.
        assert!(!app.press_float_header(r.x + 2, r.y + r.height - 1));
    }

    /// The right end of the header is a RESIZE GRIP: dragging it toward the
    /// lower left shrinks the float, with the bottom-left corner anchored.
    #[test]
    fn the_top_right_corner_resizes_toward_the_lower_left() {
        let mut app = float_app();
        let body = app.last_body.expect("a body");
        let before = app.float_rects[0];

        // Grab the very last cell of the header — the grip.
        let grip_x = before.x + before.width - 1;
        assert!(app.press_float_header(grip_x, before.y));
        assert_eq!(
            app.drag.map(|d| d.what),
            Some(DragKind::ResizeTopRight),
            "the grip resizes; the rest of the header moves"
        );

        // Toward the lower left: narrower AND shorter.
        app.drag_float(grip_x - 10, before.y + 4, body);
        let _ = frame(&mut app, 120, 30);
        let after = app.float_rects[0];
        assert!(
            after.width < before.width,
            "narrower: {before:?} → {after:?}"
        );
        assert!(
            after.height < before.height,
            "shorter: {before:?} → {after:?}"
        );

        // The BOTTOM-LEFT corner is anchored — that is what makes the gesture
        // read as dragging one corner rather than sliding the whole pane.
        assert_eq!(after.x, before.x, "the left edge held");
        assert_eq!(
            after.y + after.height,
            before.y + before.height,
            "and so did the bottom"
        );
    }

    /// An operator can always get a float back: it can never be shrunk to
    /// nothing, nor dragged off the screen where its header is unreachable.
    #[test]
    fn a_float_cannot_be_dragged_away_or_shrunk_to_nothing() {
        let mut app = float_app();
        let body = app.last_body.expect("a body");
        let r = app.float_rects[0];

        // Shrink as hard as the gesture allows.
        app.press_float_header(r.x + r.width - 1, r.y);
        app.drag_float(0, body.y + body.height, body);
        app.end_drag();
        let _ = frame(&mut app, 120, 30);
        let small = app.float_rects[0];
        assert!(
            small.width >= 2 && small.height >= 2,
            "{small:?} is still visible"
        );

        // Drag it as far off-screen as the gesture allows.
        app.press_float_header(small.x + 1, small.y);
        app.drag_float(u16::MAX, u16::MAX, body);
        app.end_drag();
        let _ = frame(&mut app, 120, 30);
        let moved = app.float_rects[0];
        assert!(
            moved.x + moved.width <= body.x + body.width
                && moved.y + moved.height <= body.y + body.height,
            "{moved:?} stayed on screen, so its header is still reachable"
        );
    }

    /// The floating layer is saved with the layout and comes back.
    #[test]
    fn floats_survive_a_save_and_reload() {
        let mut app = sample_app();
        app.slide_ms = 0;
        app.handle_key(alt(KeyCode::Char('v')));
        app.handle_key(key(KeyCode::Enter, false));
        let _ = frame(&mut app, 110, 24);
        app.handle_key(alt(KeyCode::Char(' ')));
        // Move it somewhere distinctive, so "restored" means the PLACE too.
        app.handle_key(alt(KeyCode::Char('H'))); // move ←
        let place = app.floats[0].place;

        assert_eq!(app.floats.len(), 1, "there is a float to save");
        app.run_command("write");
        assert_eq!(
            app.status().0,
            "layout saved",
            "it saved: {}",
            app.status().0
        );
        let back = persist::load(&app.layout_path);
        assert_eq!(back.floats.len(), 1, "the float was written");
        assert_eq!(back.floats[0].place, place, "and where it sat");
        let _ = std::fs::remove_file(&app.layout_path);
    }

    /// `:keys` answers the one question a keymap cannot answer for itself —
    /// whether a chord arrived at all.
    #[test]
    fn keys_echoes_how_a_chord_arrived() {
        let mut app = sample_app();
        app.run_command("keys");
        assert!(app.key_echo, "echo is on");

        // A bound chord reports what it will do.
        app.handle_key(alt(KeyCode::Char('h')));
        assert!(app.status().0.contains("A-h"), "{}", app.status().0);
        assert!(app.status().0.contains("focus-left"), "{}", app.status().0);

        // An unbound one says so, rather than looking like nothing happened —
        // which is exactly what a terminal swallowing the modifier looks like.
        app.handle_key(alt(KeyCode::Char('§')));
        assert!(app.status().0.contains("no binding"), "{}", app.status().0);

        // A bare `e` — what a split `Alt+e` actually delivers — is reported as
        // the bare key it is, so the split is visible.
        app.handle_key(key(KeyCode::Char('e'), false));
        assert!(app.status().0.contains("key: e"), "{}", app.status().0);

        app.run_command("keys");
        assert!(!app.key_echo, "and it toggles off");
    }

    /// `Ctrl-w e` reaches the toggle, end to end through the keymap.
    #[test]
    fn ctrl_w_e_toggles_the_split_orientation() {
        let mut app = sample_app();
        // A real split to act on.
        app.handle_key(alt(KeyCode::Char('v'))); // split cols
        app.handle_key(key(KeyCode::Enter, false)); // take the picker's choice
        let before = app.tree.parent_layout(None);
        assert!(before.is_some(), "there is a parent split now");

        app.handle_key(alt(KeyCode::Char('e')));
        let after = app.tree.parent_layout(None);
        assert_ne!(after, before, "ctrl-w e swapped the orientation");
        assert!(
            matches!(after, Some(SplitLayout::Rows) | Some(SplitLayout::Cols)),
            "and landed in a split: {after:?}"
        );

        // And back.
        app.handle_key(alt(KeyCode::Char('e')));
        assert_eq!(app.tree.parent_layout(None), before);
    }

    /// `:events` opens the health board, and opening it twice goes BACK to the
    /// one that is open rather than littering the layout with copies.
    ///
    /// The board's CONTENT — a `COMPONENT`/`STATE` table listing the server and
    /// every open pane, filled on open rather than after the next heartbeat —
    /// was asserted here too and cannot be while the widget layer is deleted.
    /// The health data itself is still assembled (`App::heartbeat`, tested by
    /// `the_health_board_is_ordered_worst_first`); what is missing is the pane
    /// that draws it. Put those assertions back when it exists.
    #[test]
    fn events_opens_the_health_board_and_reopening_returns_to_it() {
        let mut app = sample_app();
        app.slide_ms = 0;
        let _ = frame(&mut app, 110, 20);

        app.run_command("events");
        let f = frame(&mut app, 110, 20);
        assert!(
            f.contains(&placeholder("health")),
            "a health pane is open and drawing: {f}"
        );

        // Run twice: it goes BACK to the board rather than opening a second.
        let panes = |app: &App| {
            let mut n = 0;
            fn walk(t: &Tile, n: &mut usize) {
                match t {
                    Tile::Leaf { widget, .. } if widget.kind == "health" => *n += 1,
                    Tile::Split { children, .. } => children.iter().for_each(|c| walk(c, n)),
                    _ => {}
                }
            }
            walk(&app.tree, &mut n);
            n
        };
        assert_eq!(panes(&app), 1);
        app.run_command("events");
        assert_eq!(panes(&app), 1, "focus-or-create, never create-again");
        // The alias reaches the same place.
        app.run_command("health");
        assert_eq!(panes(&app), 1);
    }

    /// `Ctrl-R` opens the finder — the reverse-search reflex, on its own key
    /// rather than under the window leader, because reaching a pane is the
    /// most-used motion there is.
    #[test]
    fn ctrl_r_opens_the_finder() {
        let mut app = sample_app();
        app.slide_ms = 0;
        assert!(app.find.is_none());
        app.handle_key(key(KeyCode::Char('r'), true));
        assert!(app.find.is_some(), "ctrl-r opened it");
        // And it is a FLOAT over the layout, not the bottom drawer: centred,
        // so there is app above it as well as below.
        let shown = frame(&mut app, 100, 30);
        let rows: Vec<&str> = shown.lines().collect();
        let top = rows
            .iter()
            .position(|l| l.contains("find ·"))
            .expect("the finder is drawn");
        assert!(
            top > 1,
            "it floats over the layout, not off the bottom: {top}"
        );
        assert!(
            rows[..top]
                .iter()
                .any(|l| l.contains(&placeholder("health"))),
            "the layout is still drawn above it: {shown}"
        );
    }

    /// FUZZY, on the same matcher the `:` line uses — so `ordfl` finds
    /// `order flow` in both places. A substring match made the operator know
    /// where in the name their letters fell.
    #[test]
    fn the_finder_matches_a_scattered_query_and_ranks_the_best_first() {
        let mut app = sample_app();
        app.run_command("rename widget order flow");
        app.open_find("ordfl");
        let hits = app.find_matches();
        assert!(
            hits.iter().any(|h| h.item.label() == "order flow"),
            "a subsequence found it: {:?}",
            hits.iter().map(|h| h.item.label()).collect::<Vec<_>>()
        );
        // The matched positions travel with the hit, so the popup can show WHY
        // it is in the list.
        let hit = hits
            .iter()
            .find(|h| h.item.label() == "order flow")
            .expect("found");
        assert_eq!(hit.matched.len(), "ordfl".len(), "every letter placed");
        let label: Vec<char> = "order flow".chars().collect();
        for (q, at) in "ordfl".chars().zip(&hit.matched) {
            assert_eq!(label[*at], q, "position {at} is the character it matched");
        }
        // Best first: an exact prefix outranks a scattered hit.
        app.open_find("ord");
        let ranked = app.find_matches();
        assert_eq!(
            ranked[0].item.label(),
            "order flow",
            "the prefix match leads: {:?}",
            ranked
                .iter()
                .take(3)
                .map(|h| h.item.label())
                .collect::<Vec<_>>()
        );
    }

    /// A pane is findable by what it is FOR, not only by what it is called.
    ///
    /// A layout of nine panes named `table`, `records`, `source` is one whose
    /// names cannot tell them apart — the description is the only place "the
    /// desk\'s open orders" is written down.
    #[test]
    fn the_finder_searches_descriptions_as_well_as_names() {
        let mut app = sample_app();
        // Give the focused pane a description, the way the DETAIL tab does.
        let id = app.tree.focused_leaf().map(Tile::id).expect("a pane");
        app.set_leaf_config(
            id,
            &serde_json::json!({"description": "the desk open orders"}),
        );

        app.open_find("desk");
        let hits = app.find_matches();
        let found = hits
            .iter()
            .find(|h| matches!(h.item, FindItem::Pane { id: i, .. } if i == id));
        assert!(
            found.is_some(),
            "found by its description: {:?}",
            hits.iter()
                .take(5)
                .map(|h| h.item.label())
                .collect::<Vec<_>>()
        );
        // No label characters are claimed as matched — the query never touched
        // them, and lighting them would be a lie about where the hit came from.
        assert!(
            found.expect("found").matched.is_empty(),
            "a description hit lights no label characters"
        );
        // A NAME match of equal quality still outranks a description match, so
        // the thing the operator is most likely aiming at leads.
        app.run_command("rename widget desk");
        app.open_find("desk");
        assert_eq!(
            app.find_matches()[0].item.label(),
            "desk",
            "the name wins the tie"
        );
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

    /// The palette is a text prompt, so it answers the readline reflexes —
    /// every prompt in the console runs the same line editor.
    ///
    /// Regression: the palette was handed the key CODE with its modifier
    /// stripped, so `Ctrl-W` and `Ctrl-U` — the two universal ways to clear a
    /// prompt — fell through to the insert arm and typed a `w` and a `u` into
    /// the query instead.
    #[test]
    fn control_chords_edit_the_palette_query_rather_than_typing_into_it() {
        let mut app = sample_app();
        app.slide_ms = 0;
        app.open_find("");
        for c in "order flow".chars() {
            app.handle_key(key(KeyCode::Char(c), false));
        }
        let q = |app: &App| {
            app.find
                .as_ref()
                .map(|f| f.query.clone())
                .unwrap_or_default()
        };
        assert_eq!(q(&app), "order flow");

        app.handle_key(key(KeyCode::Char('w'), true));
        assert_eq!(q(&app), "order ", "ctrl-w cut the word");
        app.handle_key(key(KeyCode::Char('u'), true));
        assert_eq!(q(&app), "", "ctrl-u killed the line");
        // An unbound control chord is ignored, not typed — and does not leak
        // out to fire a binding either.
        app.handle_key(key(KeyCode::Char('x'), true));
        assert_eq!(q(&app), "");
        assert!(app.find.is_some(), "still open");
    }

    /// `Ctrl-W` must not panic on a line holding whitespace wider than one
    /// byte. A panic in the key handler leaves the terminal in raw mode, with
    /// no shell prompt left to fix it from.
    ///
    /// Reachable by paste: a command or a name copied out of a document
    /// carries non-breaking spaces, and the cut offset was a byte index that
    /// landed in the middle of one.
    #[test]
    fn a_word_cut_never_panics_on_a_pasted_space() {
        for space in ['\u{a0}', '\u{2007}', '\u{3000}'] {
            // The `:` line…
            let mut app = sample_app();
            app.handle_key(key(KeyCode::Char(':'), false));
            for c in format!("rename tab order{space}flow").chars() {
                app.handle_key(key(KeyCode::Char(c), false));
            }
            app.handle_key(key(KeyCode::Char('w'), true));
            assert_eq!(
                app.cmdline.as_deref(),
                Some(&*format!("rename tab order{space}")),
                "{space:?} cut back to the word before it"
            );

            // …and the palette, which runs the same editor.
            let mut app = sample_app();
            app.slide_ms = 0;
            app.open_find("");
            for c in format!("order{space}flow").chars() {
                app.handle_key(key(KeyCode::Char(c), false));
            }
            app.handle_key(key(KeyCode::Char('w'), true));
            assert_eq!(
                app.find.as_ref().map(|f| f.query.as_str()),
                Some(&*format!("order{space}"))
            );
        }
    }

    // REMOVED WITH THE CONFIG EDITOR: `the_config_editor_stays_open_while_a_
    // _rule_prompt_is_typed`. It opened the editor on a `table:trader` pane,
    // started a FILTERS rule prompt and asserted the editor stayed on screen,
    // the grammar hint was offered before the first keystroke, the typed
    // characters were drawn, a rule naming no real column was refused ON the
    // line with the text kept, and Esc ended the prompt without closing the
    // editor. `config.rs` is deleted, so none of that can be exercised.
    //
    // THE INVARIANTS ARE LIVE and console-plugins.md §5 changes only HOW a rule
    // is authored (a picker over the manifest's field list, not typed text) —
    // not whether these hold:
    //   - the surface you are editing stays visible while you type into it;
    //     it used to vanish, leaving the operator typing a rule blind
    //   - a refusal appears where the text is and KEEPS the text; a refusal
    //     that looked like a success is the bug this was written for
    //   - the shape expected is on screen before the first character
    // The new design answers the third differently — a rule is built from the
    // declared fields rather than typed — and answers the second with the
    // node's error `path` marking the offending form field. Re-test both there.

    /// The notices widget must never evaluate alert rules: its rows ARE the
    /// alerts, so a rule firing appends a row with a fresh key, which the next
    /// poll reads as a new crossing — an unbounded loop with a blocking POST
    /// behind each turn. It says so once instead, and keeps draining its own
    /// config notices.

    #[test]
    fn ctrl_c_quits_from_every_state() {
        // Normal mode.
        let mut app = sample_app();
        app.handle_key(key(KeyCode::Char('c'), true));
        assert!(app.quit, "quits from normal");

        // With a modal open (the picker owns input, but Ctrl-C still wins).
        let mut app = sample_app();
        app.open_picker(Place::Add);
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
    fn tab_command_selects_a_named_split() {
        // The default layout's tabs are named SPLITS; `:tab <name>` must
        // resolve them, not only named leaves.
        let tree = Tile::split(
            SplitLayout::Tabbed,
            vec![
                Tile::split(SplitLayout::Rows, vec![Tile::leaf("health")]).named("monitor"),
                Tile::split(SplitLayout::Rows, vec![Tile::leaf("health")]).named("activity"),
            ],
        );
        let mut app = App::new(tree);
        app.cmd_tab(&["activity"]);
        assert!(
            matches!(&app.tree, Tile::Split { focused: 1, .. }),
            "named split tab selected by name"
        );
        assert!(
            !matches!(app.status().1, Severity::Warn),
            "no 'no tab' warning: {:?}",
            app.status().0
        );
    }

    #[test]
    fn clicking_a_tab_selects_it() {
        let tree = Tile::split(
            SplitLayout::Tabbed,
            vec![
                Tile::leaf("health").named("one"),
                Tile::leaf("health").named("two"),
            ],
        );
        let mut app = App::new(tree);
        let _ = frame(&mut app, 80, 12); // render populates the tab hitboxes
        assert!(matches!(&app.tree, Tile::Split { focused: 0, .. }));
        // Click inside the second tab's hitbox → it becomes focused. Found by
        // the child's ID, which is what the hit map carries.
        let second = match &app.tree {
            Tile::Split { children, .. } => children[1].id(),
            _ => panic!("a split"),
        };
        let (x0, _, y, _) = *app
            .tab_hits
            .iter()
            .find(|&&(.., id)| id == second)
            .expect("the second tab was drawn");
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
        app.handle_key(alt(KeyCode::Char('Q')));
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
        assert_eq!(children.len(), 3, "three workspaces");
        assert!(
            children
                .iter()
                .all(|c| matches!(c, Tile::Split { name: None, .. })),
            "each a container, none of them named — a workspace's title is its number"
        );
        // It renders widgets, not the splash.
        let mut app = App::new(t);
        seed_health(&mut app);
        let f = frame(&mut app, 120, 24);
        let strip = f.lines().next().expect("a tab strip");
        for n in ["1", "2", "3"] {
            assert!(strip.contains(n), "workspace {n} on the strip: {strip:?}");
        }
        assert!(
            f.contains(&placeholder("health")),
            "and it renders its panes: {f}"
        );
        assert!(!f.contains("add widget"), "not the blank splash: {f}");
        // Every kind the sample layout places must be one the picker can
        // place too — otherwise a first-run operator sees a pane they cannot
        // recreate after closing it.
        let mut kinds = Vec::new();
        fn walk(t: &Tile, out: &mut Vec<String>) {
            match t {
                Tile::Leaf { widget, .. } => out.push(widget.kind.clone()),
                Tile::Split { children, .. } => children.iter().for_each(|c| walk(c, out)),
            }
        }
        walk(&app.tree, &mut kinds);
        assert!(!kinds.is_empty(), "the sample layout places panes");
        for k in &kinds {
            assert!(
                super::super::super::widget::kind::is_known(k),
                "the sample layout places `{k}`, which is not in the catalogue"
            );
        }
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
    fn picker_esc_cancels() {
        let mut app = sample_app();
        app.handle_key(alt(KeyCode::Char('n')));
        app.handle_key(key(KeyCode::Esc, false));
        assert!(app.picker.is_none());
    }

    #[test]
    fn which_key_preview_appears_while_pending() {
        let mut app = sample_app();
        // `g` is the remaining multi-chord prefix: the window commands fire on
        // a single Alt chord, so they have nothing to preview.
        app.handle_key(key(KeyCode::Char('g'), false));
        let f = frame(&mut app, 140, 24);
        // A half-typed sequence opens the drawer on what can come next.
        assert!(f.contains(" g "), "the drawer names the prefix: {f}");
        assert!(f.contains("next tab"), "and lists what follows it: {f}");
        assert!(f.contains("Esc"), "and how to get out: {f}");
    }

    /// Space opens the same drawer with nothing typed — the whole keymap.
    #[test]
    fn space_opens_the_drawer_on_the_root_keymap() {
        let mut app = sample_app();
        app.handle_key(key(KeyCode::Char(' '), false));
        assert!(app.drawer);
        // Roomy: the root keymap is ~30 entries now that the window commands are
        // single chords and `A-f`/`A-space` are two of them, and a cramped
        // drawer is asserted in `chrome`. The drawer is capped at a share of the
        // HEIGHT, so this needs room rather than width.
        let f = frame(&mut app, 170, 60);
        // The window commands are single Alt chords, so they are LEAVES at the
        // root and show their own help rather than a count.
        assert!(f.contains("A-h"), "the window keys are offered: {f}");
        assert!(f.contains("focus ←"), "as leaves, with their help: {f}");
        // `g` is still a prefix, and prefixes read as groups.
        assert!(f.contains("keys"), "prefixes read as groups: {f}");
        // The nine workspace keys read as ONE entry with a range, not nine
        // rows that push everything else off the bottom.
        assert!(f.contains("A-1…A-9"), "the family is folded: {f}");
        assert!(
            !f.contains("workspace 5"),
            "not spelled out one per row: {f}"
        );

        // Esc closes it, and the console is back to normal.
        app.handle_key(key(KeyCode::Esc, false));
        assert!(!app.drawer);

        // Backspace walks back UP a level rather than closing outright.
        app.handle_key(key(KeyCode::Char(' '), false));
        app.handle_key(key(KeyCode::Char('g'), false));
        assert!(app.pending.is_active(), "descended into the tab layer");
        app.handle_key(key(KeyCode::Backspace, false));
        assert!(!app.pending.is_active(), "back at the root");
        assert!(app.drawer, "still open");

        // A key with a binding under it fires and closes the drawer.
        app.handle_key(alt(KeyCode::Char('v')));
        assert!(!app.drawer, "acting on a binding closes the drawer");
    }

    #[test]
    fn f1_toggles_help_and_q_quits_via_close_guarded() {
        let mut app = sample_app();
        app.handle_key(key(KeyCode::F(1), false));
        assert!(app.help);
        // Esc closes it — not any key: the page has a search box now.
        app.handle_key(key(KeyCode::Char('x'), false));
        assert!(app.help, "a letter searches");
        app.handle_key(key(KeyCode::Esc, false));
        assert!(!app.help);
        // Ctrl-w q closes the focused pane (down to empty root, exempt).
        app.handle_key(alt(KeyCode::Char('q')));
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
        let f = frame(&mut app, 110, 40);
        assert!(f.contains("┌ help"), "help title: {f}");

        // GROUPED BY LAYER, because that is the rule that makes the keymap
        // predictable — a flat alphabetical list hides it entirely.
        assert!(f.contains("NAV"), "the i3 layer is named on the rail: {f}");
        assert!(f.contains("workspace 1"), "and its keys are listed: {f}");

        // THREE QUARTERS of the body, both axes — the same page every time,
        // with enough of the console visible behind it to keep your place.
        let title = f
            .lines()
            .find(|l| l.contains("┌ help"))
            .expect("the help box is drawn");
        let chars: Vec<char> = title.chars().collect();
        let l = chars.iter().position(|c| *c == '┌').expect("box left");
        let r = chars.iter().rposition(|c| *c == '┐').expect("box right");
        let width = r - l + 1;
        assert!(
            (75..=88).contains(&width),
            "about three quarters of 110: {width}"
        );

        // It SCROLLS, and says so, rather than silently stopping at the bottom
        // — which reads as "these are the keys", so the operator concludes
        // theirs does not exist.
        assert!(f.contains("tabs"), "the footer names the rail: {f}");
        assert!(f.contains("search"), "and the search box: {f}");

        // The scroll keys scroll rather than dismissing: a page that closed on
        // the very keys used to read it could not be read at all.
        // `↓` moves the ROW cursor; the page reads as a table.
        app.handle_key(key(KeyCode::Down, false));
        assert!(app.help, "the arrow moved the cursor rather than closing");
        assert_eq!(app.help_row, 1);
        let moved = frame(&mut app, 110, 40);
        assert_ne!(moved, f, "and the highlight moved with it");
        assert!(moved.contains('▸'), "the row is marked: {moved}");

        // The COMMANDS tab is one mnemonic away.
        app.handle_key(key(KeyCode::Char('C'), false));
        let cmds = frame(&mut app, 110, 40);
        assert!(cmds.contains("COMMANDS"), "the commands tab: {cmds}");
        assert!(cmds.contains(":quit"), "and its commands: {cmds}");

        // The WIDGET layer is on the page at all — it is not in the keymap, so
        // nothing else could enumerate it, and without it the page describes
        // how to move BETWEEN panes and nothing about how to use one.
        app.handle_key(key(KeyCode::Char('W'), false)); // the WIDGETS mnemonic
        let widgets = frame(&mut app, 110, 40);
        assert!(
            widgets.contains("visual mode"),
            "the vi layer is documented too — it is not in the keymap, so \
             nothing else could enumerate it: {widgets}"
        );

        // It SEARCHES — within the active tab, so a hit never moves the page
        // out from under the operator. Back to NAV first, where `float` lives.
        app.handle_key(key(KeyCode::Char('N'), false));
        app.handle_key(key(KeyCode::Char('f'), false));
        app.handle_key(key(KeyCode::Char('l'), false));
        app.handle_key(key(KeyCode::Char('t'), false));
        assert!(app.help, "typing searches rather than dismissing");
        assert_eq!(app.help_query, "flt");
        let found = frame(&mut app, 110, 40);
        assert!(found.contains("float"), "fuzzy match: {found}");
        assert!(found.contains("match(es)"), "and a count: {found}");
        // The rail stays, so a hit still says which layer it belongs to — that
        // is most of what the page teaches.
        assert!(found.contains("NAV"), "{found}");
        // A query that matches NOTHING drops every section rather than leaving
        // a page of empty headings — a heading with no rows claims the layer
        // has no keys.
        for c in "zzqq".chars() {
            app.handle_key(key(KeyCode::Char(c), false));
        }
        let none = frame(&mut app, 110, 40);
        assert!(none.contains("0 match"), "the count says so: {none}");
        assert!(
            none.contains("nothing matches"),
            "the tab says so rather than showing a bare heading: {none}"
        );
        app.handle_key(key(KeyCode::Char('u'), true)); // clear the query

        // `Ctrl-W` clears the word here as in every other prompt.
        app.handle_key(key(KeyCode::Char('w'), true));
        assert_eq!(app.help_query, "");

        // Esc is the way out — a letter would be a search term.
        app.handle_key(key(KeyCode::Char('x'), false));
        assert!(app.help, "a letter types rather than dismissing");
        app.handle_key(key(KeyCode::Esc, false));
        assert!(!app.help, "esc closes");
    }

    #[test]
    fn a_layout_key_reaches_the_workspace_not_the_strip() {
        let mut app = sample_app();
        app.slide_ms = 0;
        let _ = frame(&mut app, 100, 20);
        assert!(app.tree.is_fixed(), "the strip is pinned");
        let strip_layout = match &app.tree {
            Tile::Split { layout, .. } => *layout,
            _ => panic!("a split"),
        };
        assert_eq!(strip_layout, SplitLayout::Tabbed);

        let before = app.tree.parent_layout(None);
        app.handle_key(alt(KeyCode::Char('e')));
        assert_ne!(
            app.tree.parent_layout(None),
            before,
            "the workspace toggled: {}",
            app.status().0
        );
        assert!(
            matches!(
                &app.tree,
                Tile::Split {
                    layout: SplitLayout::Tabbed,
                    ..
                }
            ),
            "and the strip did not"
        );

        // `:fixed` pins the workspace; `:dynamic` releases it.
        app.run_command("fixed");
        assert!(app.tree.parent_is_fixed(None), "{}", app.status().0);
        let pinned = app.tree.parent_layout(None);
        app.handle_key(alt(KeyCode::Char('e')));
        assert_eq!(app.tree.parent_layout(None), pinned, "refused while pinned");
        assert!(
            app.status().0.contains("fixed"),
            "and says why rather than looking like a broken key: {}",
            app.status().0
        );
        app.run_command("dynamic");
        app.handle_key(alt(KeyCode::Char('e')));
        assert_ne!(app.tree.parent_layout(None), pinned, "and allowed again");
    }

    /// A workspace's title is its NUMBER — that is how it is reached.
    #[test]
    fn a_workspace_is_titled_by_its_number() {
        let mut app = sample_app();
        app.slide_ms = 0;
        // An unnamed workspace is just the number, said once.
        app.tree = Tile::root();
        if let Tile::Split {
            children, weights, ..
        } = &mut app.tree
        {
            children.push(Tile::split(SplitLayout::Cols, vec![Tile::leaf("health")]));
            *weights = vec![super::super::tile::PPT];
        }
        let f = frame(&mut app, 90, 14);
        assert!(f.contains(" 1 "), "the number is the title: {f}");
        assert!(!f.contains("TAB 1"), "and not a made-up name: {f}");
        assert!(
            !f.contains("BOTS "),
            "nor the name of what happens to be in it: {f}"
        );

        // A NAMED one keeps its number in front — an operator who named a
        // workspace still has to be able to reach it by digit.
        app.run_command("rename tab desk");
        let named = frame(&mut app, 90, 14);
        assert!(named.contains("1 DESK"), "number then name: {named}");
    }

    /// `:theme` writes to the CONTAINER, validates before it writes, and
    /// clears.
    #[test]
    fn container_theme_is_set_validated_and_cleared() {
        let mut app = sample_app();
        app.slide_ms = 0;
        let _ = frame(&mut app, 100, 20);

        app.run_command("theme accent #ff00ff");
        let over = app
            .tree
            .acting_config(None)
            .and_then(|c| c.get("theme"))
            .cloned()
            .expect("an override on the container");
        assert_eq!(over["accent"], "#ff00ff", "{}", app.status().0);

        // A second key MERGES rather than replacing — otherwise every token
        // after the first would silently drop the one before it.
        app.run_command("theme drawer_pct 40");
        let over = app
            .tree
            .acting_config(None)
            .and_then(|c| c.get("theme"))
            .cloned()
            .expect("still there");
        assert_eq!(over["accent"], "#ff00ff", "first key kept");
        assert_eq!(
            over["drawer_pct"], 40,
            "and typed as a number, not a string"
        );

        // A misspelt token is refused NOW, with the override left as it was.
        app.run_command("theme acccent #00ff00");
        assert!(
            app.status().0.contains("not a theme key"),
            "said so: {}",
            app.status().0
        );
        let over = app
            .tree
            .acting_config(None)
            .and_then(|c| c.get("theme"))
            .cloned()
            .expect("untouched");
        assert!(over.get("acccent").is_none(), "and nothing was written");

        // A real token with an unusable value is refused the same way.
        app.run_command("theme accent notacolour");
        assert!(
            app.status().0.contains("not a color"),
            "said so: {}",
            app.status().0
        );
        assert_eq!(
            app.tree
                .acting_config(None)
                .and_then(|c| c.get("theme"))
                .unwrap()["accent"],
            "#ff00ff",
            "and the good value survived"
        );

        app.run_command("theme clear");
        assert!(
            app.tree
                .acting_config(None)
                .is_none_or(|c| !c.contains_key("theme")),
            "cleared: {}",
            app.status().0
        );
    }

    /// `:dynamic` cannot unpin the workspace strip itself.
    #[test]
    fn the_workspace_container_refuses_to_be_unpinned() {
        let mut app = sample_app();
        app.slide_ms = 0;
        // A console with no workspaces yet: focus is the strip itself, which is
        // the only way `:dynamic` can be aimed at it at all.
        app.tree = Tile::root();
        let _ = frame(&mut app, 100, 20);
        app.run_command("dynamic");
        assert!(app.tree.is_fixed(), "still pinned");
        assert!(
            app.status().0.contains("always fixed"),
            "and says so: {}",
            app.status().0
        );
    }

    /// `focus parent` selects the container ABOVE, and the container commands
    /// follow the selection — that is the whole point of it.
    ///
    /// Without it `:fixed`, `:theme` and the layout keys could only ever reach
    /// the focused pane's immediate parent, so a column holding two stacked
    /// panes was unreachable short of editing `tree.json`.
    #[test]
    fn focus_parent_retargets_the_container_commands() {
        // ws[ Cols[ a, Rows[ b, c ] ] ] — focus lands on `b`, whose parent is
        // the Rows; the Cols above it is what `focus parent` reaches.
        let inner = Tile::split(
            SplitLayout::Rows,
            vec![Tile::leaf("health"), Tile::leaf("perf")],
        );
        let outer = Tile::split(SplitLayout::Cols, vec![Tile::leaf("health"), inner]);
        let mut app = App::new(Tile::split(SplitLayout::Tabbed, vec![outer]));
        app.slide_ms = 0;
        let _ = frame(&mut app, 100, 20);
        app.handle_key(alt(KeyCode::Char('l'))); // into the Rows

        let rows = app.tree.parent_container_id(None).expect("a container");
        assert_eq!(
            app.tree.parent_layout(None),
            Some(SplitLayout::Rows),
            "the pane's own parent"
        );

        app.handle_key(alt(KeyCode::Char('a')));
        let cols = app
            .tree
            .parent_container_id(app.selected)
            .expect("a container");
        assert_ne!(cols, rows, "the selection moved up");
        assert_eq!(
            app.tree.parent_layout(app.selected),
            Some(SplitLayout::Cols),
            "and it is the Cols above: {}",
            app.status().0
        );

        // A container command now acts on THAT one.
        app.run_command("theme accent #ff00ff");
        assert!(
            app.tree
                .acting_config(app.selected)
                .is_some_and(|c| c.contains_key("theme")),
            "the selected container took the override: {}",
            app.status().0
        );
        assert!(
            app.tree
                .acting_config(None)
                .is_none_or(|c| !c.contains_key("theme")),
            "and the pane's own parent did not"
        );

        // `focus child` steps back down, then clears.
        app.handle_key(alt(KeyCode::Char('A')));
        assert_eq!(
            app.tree.parent_container_id(app.selected),
            Some(rows),
            "back down to the pane's parent: {}",
            app.status().0
        );
        app.handle_key(alt(KeyCode::Char('A')));
        assert_eq!(app.selected, None, "and cleared: {}", app.status().0);
    }

    /// A rename shows its cursor in ONE strip, not in every tabbed container.
    ///
    /// Regression: `RenameTarget::Tab` was an index into the workspace strip, and
    /// the render walk compared it against every tabbed split's own local child
    /// index. Renaming workspace 1 therefore also drew the edit cursor on the
    /// first tab of a nested tabbed container, so two titles appeared to be under
    /// edit — and Enter renamed only the workspace, so the nested title reverted.
    #[test]
    fn a_rename_cursor_appears_in_one_strip_only() {
        // ws[ Tabbed[ a, b ] ] — a nested tabbed container inside workspace 1.
        let nested = Tile::split(
            SplitLayout::Tabbed,
            vec![
                Tile::leaf("health").named("inner"),
                Tile::leaf("health").named("other"),
            ],
        );
        let mut app = App::new(Tile::split(SplitLayout::Tabbed, vec![nested]));
        app.slide_ms = 0;
        let _ = frame(&mut app, 100, 20);

        app.run_command("rename tab");
        let f = frame(&mut app, 100, 20);
        // The block cursor is the edit marker. Exactly one, in the workspace
        // strip — not one there and another on the nested container's first tab.
        assert_eq!(
            f.matches('\u{2588}').count(),
            1,
            "one edit cursor, not two: {f}"
        );
        // And the nested container's own title is untouched.
        assert!(
            f.contains("INNER"),
            "the nested tab still reads normally: {f}"
        );
    }

    /// An EXPIRED selection is not drawn.
    ///
    /// Regression: the frame was drawn whenever an id was still stored, but
    /// `container_at` falls back to the focused pane's parent once the id is no
    /// longer an ancestor — so the double frame followed the operator to a
    /// container they never selected, which is also where the next `:theme`
    /// would write.
    #[test]
    fn a_stale_selection_is_not_drawn_around_the_fallback_container() {
        let inner = Tile::split(
            SplitLayout::Rows,
            vec![Tile::leaf("health"), Tile::leaf("perf")],
        );
        let outer = Tile::split(SplitLayout::Cols, vec![Tile::leaf("health"), inner]);
        let mut app = App::new(Tile::split(SplitLayout::Tabbed, vec![outer]));
        app.slide_ms = 0;
        let _ = frame(&mut app, 100, 20);
        app.handle_key(alt(KeyCode::Char('l'))); // into the Rows
        app.handle_key(alt(KeyCode::Char('a'))); // select the Cols
        app.handle_key(alt(KeyCode::Char('A'))); // down to the Rows
                                                 // THE PRECONDITION, on state: without a live selection the frame below
                                                 // is an ordinary one and everything after it is vacuous.
        assert!(
            app.selected.is_some(),
            "the fixture did not select a container, so the rest tests nothing"
        );
        // The frame is drawn while the selection is live.
        let live = frame(&mut app, 100, 20);
        assert!(
            live.contains('╔') || live.contains('║'),
            "a double frame: {live}"
        );

        // Leave the Rows entirely — `account` is outside it, so the stored id is
        // no longer an ancestor of the focused pane.
        app.handle_key(alt(KeyCode::Char('h')));
        assert!(app.selected.is_some(), "the id is still stored");
        let stale = frame(&mut app, 100, 20);
        assert!(
            !stale.contains('╔') && !stale.contains('║'),
            "and nothing is framed: {stale}"
        );
    }

    /// **A container selected inside a FLOAT is still drawn selected.**
    ///
    /// `alt-space` floats the selection, and the selection survives the move —
    /// `level()` still returns `container`, so bare `h/j/k/l` still move it and
    /// `v/b/w/s/e` still rewrite that container's layout. The frame was
    /// resolved against the tiling tree alone, so the moment the container left
    /// it the double border vanished: a mode still live, with nothing on screen
    /// saying so.
    #[test]
    fn a_container_selected_inside_a_float_is_still_framed() {
        let inner = Tile::split(
            SplitLayout::Rows,
            vec![Tile::leaf("health"), Tile::leaf("perf")],
        );
        let outer = Tile::split(SplitLayout::Cols, vec![Tile::leaf("health"), inner]);
        let mut app = App::new(Tile::split(SplitLayout::Tabbed, vec![outer]));
        app.slide_ms = 0;
        let _ = frame(&mut app, 100, 20);
        app.handle_key(alt(KeyCode::Char('l'))); // into the Rows
        app.handle_key(alt(KeyCode::Char('a'))); // select the Cols
        app.handle_key(alt(KeyCode::Char('A'))); // down to the Rows
        assert!(
            app.selected.is_some(),
            "the fixture did not select a container"
        );
        let live = frame(&mut app, 100, 20);
        assert!(live.contains('╔') || live.contains('║'), "framed: {live}");

        // FLOAT IT. The selection comes with it — `level()` says so.
        app.handle_key(alt(KeyCode::Char(' ')));
        assert_eq!(app.floats.len(), 1, "it floated");
        assert!(app.selected.is_some(), "and is still the selection");
        assert_eq!(app.level(), "container", "the level is still live");
        let floated = frame(&mut app, 100, 20);
        assert!(
            floated.contains('╔') || floated.contains('║'),
            "the selection frame vanished when it floated: {floated}"
        );
    }

    /// The selection EXPIRES when focus leaves it — no reset call to forget.
    #[test]
    fn moving_focus_out_of_a_selection_drops_it() {
        let inner = Tile::split(
            SplitLayout::Rows,
            vec![Tile::leaf("health"), Tile::leaf("perf")],
        );
        let outer = Tile::split(SplitLayout::Cols, vec![Tile::leaf("health"), inner]);
        let mut app = App::new(Tile::split(SplitLayout::Tabbed, vec![outer]));
        app.slide_ms = 0;
        let _ = frame(&mut app, 100, 20);
        app.handle_key(alt(KeyCode::Char('l'))); // into the Rows
        app.handle_key(alt(KeyCode::Char('a'))); // select the Cols
        app.handle_key(alt(KeyCode::Char('A'))); // down to the Rows
        let rows = app
            .tree
            .parent_container_id(app.selected)
            .expect("a container");

        // Leave the Rows entirely. The id is no longer on the focus path, so
        // the answer falls back to the pane's own parent — the selection is
        // gone without anything having cleared it.
        app.handle_key(alt(KeyCode::Char('h')));
        assert_ne!(
            app.tree.parent_container_id(app.selected),
            Some(rows),
            "the stale selection does not follow"
        );
        assert_eq!(
            app.tree.parent_container_id(app.selected),
            app.tree.parent_container_id(None),
            "it resolves to the focused pane's own parent"
        );
    }

    /// It stops at the WORKSPACE: above that is the pinned strip.
    #[test]
    fn focus_parent_stops_at_the_workspace() {
        let mut app = sample_app();
        app.slide_ms = 0;
        let _ = frame(&mut app, 100, 20);
        for _ in 0..5 {
            app.handle_key(alt(KeyCode::Char('a')));
        }
        let sel = app.tree.container_at(app.selected).expect("a container");
        assert_ne!(sel.id(), app.tree.id(), "never the workspace strip itself");
        assert!(
            app.status().0.contains("outermost"),
            "and it says it has gone as far as it goes: {}",
            app.status().0
        );
    }

    /// `Alt+Shift+<n>` moves the focused pane to workspace n — i3's
    /// `move container to workspace`. The pane leaves, the FOCUS stays.
    #[test]
    fn alt_shift_number_moves_the_pane_to_that_workspace() {
        let mut app = App::new(default_layout());
        app.slide_ms = 0;
        let _ = frame(&mut app, 100, 20);
        let moved = app.tree.focused_leaf().map(Tile::id).expect("a pane");
        let ws = |app: &App, i: usize| {
            let Tile::Split { children, .. } = &app.tree else {
                panic!("a split")
            };
            children[i].has_leaf(moved)
        };
        assert!(ws(&app, 0), "it starts in workspace 1");
        // Alt+Shift+2 arrives as the SHIFTED GLYPH — the terminal writes
        // `ESC @`, there is no `2` left to see.
        app.handle_key(alt(KeyCode::Char('@')));
        assert!(!ws(&app, 0), "gone from workspace 1: {}", app.status().0);
        assert!(ws(&app, 1), "and in workspace 2");
        assert!(
            app.status().0.contains("workspace 2"),
            "and it says where it went, since you cannot see it land: {}",
            app.status().0
        );
        // Focus STAYED — moving something out of the way should not take you
        // with it. (Which container holds the focus necessarily changed: the
        // pane it was in is the one that left.)
        assert!(
            matches!(&app.tree, Tile::Split { focused: 0, .. }),
            "still looking at workspace 1"
        );
        let Tile::Split { children, .. } = &app.tree else {
            panic!("a split")
        };
        let still_here = app.tree.focused_leaf().map(Tile::id).expect("a pane");
        assert!(
            children[0].has_leaf(still_here),
            "and the focused pane is one of workspace 1's"
        );
    }

    /// Moving to the NEXT unused number makes that workspace; jumping past it
    /// is refused and the pane is not lost.
    #[test]
    fn moving_to_a_workspace_creates_the_next_one_but_not_a_gap() {
        let mut app = App::new(default_layout());
        app.slide_ms = 0;
        let _ = frame(&mut app, 100, 20);
        let moved = app.tree.focused_leaf().map(Tile::id).expect("a pane");
        let count = |app: &App| match &app.tree {
            Tile::Split { children, .. } => children.len(),
            _ => 0,
        };
        assert_eq!(count(&app), 3);

        // 5 does not exist and 4 is next — refused, and the pane stays put.
        app.handle_key(alt(KeyCode::Char('%')));
        assert_eq!(count(&app), 3, "no gap conjured: {}", app.status().0);
        assert!(app.status().0.contains("4 is next"), "{}", app.status().0);
        assert_eq!(
            app.tree.focused_leaf().map(Tile::id),
            Some(moved),
            "and the pane was put back, not dropped"
        );

        // 4 is next, so it is made.
        app.handle_key(alt(KeyCode::Char('$')));
        assert_eq!(count(&app), 4, "workspace 4 made: {}", app.status().0);
        let Tile::Split { children, .. } = &app.tree else {
            panic!("a split")
        };
        assert!(children[3].has_leaf(moved), "with the pane in it");
    }

    /// A REFUSED `:move <n>` leaves the float exactly where it was.
    ///
    /// Regression: the pane was taken out of whichever layer held it, and the
    /// "put it back rather than lose it" path was hard-coded to the tiling
    /// tree — so a refused move destroyed the float the operator was working
    /// in while the status line said the move had not happened.
    #[test]
    fn a_refused_move_does_not_destroy_the_float() {
        let mut app = App::new(default_layout());
        app.slide_ms = 0;
        let _ = frame(&mut app, 100, 20);
        app.handle_key(alt(KeyCode::Char(' ')));
        assert_eq!(app.floats.len(), 1, "{}", app.status().0);
        let floated = app.floats[0]
            .tile
            .focused_leaf()
            .map(Tile::id)
            .expect("a pane");
        let place = app.floats[0].place;
        let mut tiled_before = Vec::new();
        app.tree.leaf_ids(&mut tiled_before);

        // 7 does not exist and 4 is next.
        app.run_command("move 7");
        assert!(app.status().0.contains("4 is next"), "{}", app.status().0);
        assert_eq!(
            app.floats.len(),
            1,
            "the float survived: {}",
            app.status().0
        );
        assert_eq!(
            app.floats[0].tile.focused_leaf().map(Tile::id),
            Some(floated),
            "and it is the same pane"
        );
        assert_eq!(app.floats[0].place, place, "in the same place");
        assert_eq!(app.float_focus, Some(0), "still focused");
        let mut tiled_after = Vec::new();
        app.tree.leaf_ids(&mut tiled_after);
        assert_eq!(
            tiled_after, tiled_before,
            "and nothing was added to the tiling layer"
        );
    }

    /// **Un-floating puts the pane back WHERE IT CAME FROM** — pop out, push
    /// back into the same place.
    ///
    /// This reverses the rule the test used to assert (the ACTIVE container, on
    /// the reasoning that the origin might be somewhere the operator is no
    /// longer looking). In use that was wrong twice over: the slot is what an
    /// operator means by toggling, and `insert_beside_focus` did not do what its
    /// name says — it PUSHED, so the pane came back at the far right of whatever
    /// container had focus, which is neither where it left nor beside anything.
    ///
    /// The scenario is unchanged and is the strong one: the float is sent back
    /// from a DIFFERENT WORKSPACE, so "where it came from" and "where focus is"
    /// are as far apart as the console goes.
    #[test]
    fn un_floating_puts_the_pane_back_where_it_came_from() {
        let mut app = App::new(default_layout());
        app.slide_ms = 0;
        let _ = frame(&mut app, 100, 20);

        app.handle_key(alt(KeyCode::Char(' ')));
        let floated = app.floats[0]
            .tile
            .focused_leaf()
            .map(Tile::id)
            .expect("a pane");
        // Where it came FROM, recorded when it left — the container it was in
        // may since have been flattened away by its own departure, which is why
        // the home anchors on a SIBLING and why reading it after the fact would
        // be reading a different question.
        let home = app.floats[0].home.expect("it remembered where it was");

        // Back to the tiling layer, and over to another WORKSPACE — as far from
        // where the float came from as the console goes.
        app.handle_key(alt(KeyCode::Char('F')));
        assert_eq!(app.float_focus, None, "the tree has focus");
        app.handle_key(alt(KeyCode::Char('2')));
        let host = app
            .tree
            .parent_container_id(None)
            .expect("the active container");
        assert_ne!(
            Some(host),
            Some(home.container),
            "somewhere else, or this proves nothing"
        );

        // Reach the float again — `alt-f` from the tiling layer would float
        // another pane — and send it back.
        app.handle_key(alt(KeyCode::Char('F')));
        assert_eq!(app.float_focus, Some(0));
        app.handle_key(alt(KeyCode::Char(' ')));
        assert!(app.floats.is_empty(), "tiled: {}", app.status().0);
        assert_eq!(
            app.tree.focused_leaf().map(Tile::id),
            Some(floated),
            "the returned pane is focused"
        );
        // Next to the sibling it left — the anchor that survives the container
        // being flattened.
        let sib = home.sibling.expect("it had a neighbour");
        let sib_at = app.tree.path_of(sib).expect("the neighbour is still there");
        let back_at = app.tree.path_of(floated).expect("the pane is back");
        assert_eq!(
            sib_at[..sib_at.len() - 1],
            back_at[..back_at.len() - 1],
            "back in the same container as the pane it used to sit by"
        );
        assert_ne!(
            app.tree.parent_container_id(None),
            Some(host),
            "and NOT in the container that happened to be active"
        );
    }

    /// A NESTED tab strip is clickable, and the wheel over it cycles THAT strip.
    ///
    /// The strips were drawn at any depth but the app only ever asked
    /// `tab_hit_boxes` about the ROOT's children, so a nested container's titles
    /// were decoration. The hit boxes are collected by the WALK now, from the
    /// same function that measures the spans — one geometry, and every strip it
    /// draws is reachable.
    #[test]
    fn a_nested_tab_strip_is_clickable() {
        let nested = Tile::split(
            SplitLayout::Tabbed,
            vec![
                Tile::leaf("health").named("inner"),
                Tile::leaf("health").named("other"),
            ],
        );
        let mut app = App::new(Tile::split(SplitLayout::Tabbed, vec![nested]));
        app.slide_ms = 0;
        let _ = frame(&mut app, 100, 20);

        let inner_ids: Vec<u64> = match &app.tree {
            Tile::Split { children, .. } => match &children[0] {
                Tile::Split { children, .. } => children.iter().map(Tile::id).collect(),
                other => panic!("a nested split: {other:?}"),
            },
            _ => panic!("a split"),
        };
        for id in &inner_ids {
            assert!(
                app.tab_hits.iter().any(|&(.., h)| h == *id),
                "the nested strip's titles are clickable: {:?}",
                app.tab_hits
            );
        }

        // Clicking the nested SECOND tab selects it, leaving the workspace strip.
        let hit = *app
            .tab_hits
            .iter()
            .find(|&&(.., h)| h == inner_ids[1])
            .expect("drawn");
        app.handle_mouse(hit.0, hit.2);
        let inner_focus = |a: &App| match &a.tree {
            Tile::Split {
                children, focused, ..
            } => {
                assert_eq!(*focused, 0, "the workspace strip did not move");
                match &children[0] {
                    Tile::Split {
                        children, focused, ..
                    } => children[*focused].id(),
                    other => panic!("a nested split: {other:?}"),
                }
            }
            _ => panic!("a split"),
        };
        assert_eq!(
            inner_focus(&app),
            inner_ids[1],
            "the nested tab was selected"
        );

        // The wheel over that strip cycles IT, from where the selection is.
        app.handle_scroll(hit.0, hit.2, false);
        assert_eq!(
            inner_focus(&app),
            inner_ids[0],
            "wrapped to the first nested tab"
        );
    }

    /// Every hit map in the console carries an ID, never an index.
    ///
    /// The class test for Class C. `RenameTarget::Tab` was an index compared
    /// against every tabbed split's local indices until it drew a rename cursor
    /// on two strips at once; `tab_hits` was the last index left in the input
    /// path. A hit map is consumed far from the container that built it, so an
    /// index is only ever correct by coincidence — and the coincidence is what a
    /// reviewer cannot see.
    #[test]
    fn a_tab_click_resolves_by_id_not_by_position() {
        // Two workspaces; clicking the second must select the second.
        let tree = Tile::split(
            SplitLayout::Tabbed,
            vec![
                Tile::split(SplitLayout::Cols, vec![Tile::leaf("health")]).named("one"),
                Tile::split(SplitLayout::Cols, vec![Tile::leaf("health")]).named("two"),
            ],
        );
        let mut app = App::new(tree);
        app.slide_ms = 0;
        let _ = frame(&mut app, 90, 14);
        let ids: Vec<u64> = match &app.tree {
            Tile::Split { children, .. } => children.iter().map(Tile::id).collect(),
            _ => panic!("a split"),
        };
        // The payload IS the child's id — not 0 and 1.
        let payloads: Vec<u64> = app.tab_hits.iter().map(|&(.., id)| id).collect();
        assert_eq!(payloads, ids, "the hit map carries ids: {payloads:?}");

        // And the click lands on the child with that id even after the children
        // are REORDERED, which is what an index cannot survive.
        if let Tile::Split { children, .. } = &mut app.tree {
            children.swap(0, 1);
        }
        let hit = *app
            .tab_hits
            .iter()
            .find(|&&(.., id)| id == ids[1])
            .expect("drawn");
        app.handle_mouse(hit.0, hit.2);
        let focused_id = match &app.tree {
            Tile::Split {
                children, focused, ..
            } => children[*focused].id(),
            _ => panic!("a split"),
        };
        assert_eq!(
            focused_id, ids[1],
            "the click followed the child, not the position it used to be at"
        );
    }

    /// A FLOAT is not the workspace strip, so it gets the ordinary invariants:
    /// no single-child wrappers, and its panes can actually be reordered.
    ///
    /// Regression: `normalize` applied the strip's rules to whatever it was
    /// called on, and it is called on the float layer by `add_widget`,
    /// `move_focused`, `close_focused` and by `persist` on load. A two-pane float
    /// became `Cols[Cols[a], Cols[b]]` — each pane sealed in a wrapper the
    /// no-dissolve rule made permanent — so `Ctrl-w H` swapped them and put them
    /// straight back, returning `true` while changing nothing, and the container
    /// verbs addressed the invisible wrapper instead of the float.
    ///
    /// A CLASS test: it walks every verb that mutates a layer, on a float, and
    /// asserts the tree it leaves behind. A verb added later that normalizes the
    /// float wrongly fails here rather than shipping.
    #[test]
    fn a_float_layer_holds_the_ordinary_invariants_not_the_workspaces_one() {
        // No single-child split BELOW the root — the invariant the strip is
        // exempt from at depth 1 and a float is not. Every root keeps the
        // ordinary root exemption: it stays a Split holding its last pane,
        // because there is nothing above it to flatten into.
        fn no_wrappers(t: &Tile, what: &str) {
            fn below(t: &Tile, what: &str) {
                if let Tile::Split { children, .. } = t {
                    assert_ne!(
                        children.len(),
                        1,
                        "single-child wrapper after {what}: {t:?}"
                    );
                    for c in children {
                        below(c, what);
                    }
                }
            }
            if let Tile::Split { children, .. } = t {
                for c in children {
                    below(c, what);
                }
            }
        }
        let kinds = |t: &Tile| {
            fn walk(t: &Tile, v: &mut Vec<String>) {
                match t {
                    Tile::Leaf { widget, .. } => v.push(widget.kind.clone()),
                    Tile::Split { children, .. } => children.iter().for_each(|c| walk(c, v)),
                }
            }
            let mut v = Vec::new();
            walk(t, &mut v);
            v
        };

        let mut app = sample_app();
        app.slide_ms = 0;
        let _ = frame(&mut app, 110, 30);
        app.toggle_floating();
        assert!(app.float_focus.is_some(), "floating: {}", app.status().0);

        // Every layer-mutating verb, in turn, each leaving a valid float.
        // A DIFFERENT kind from the one already there — `kinds()` is how the
        // swap below is observed, and two panes of the same kind compare equal
        // however they are ordered, so the move assertion would be vacuous.
        app.floats[0]
            .tile
            .add_widget(None, super::super::tile::WidgetSpec::new("perf"));
        no_wrappers(&app.floats[0].tile, "add");
        assert!(
            !app.floats[0].tile.is_workspace_root(),
            "a float is never the strip"
        );

        // And `move` really moves: the panes come back in the other order.
        let before = kinds(&app.floats[0].tile);
        assert_eq!(before.len(), 2, "{before:?}");
        assert!(app.floats[0].tile.move_focused(None, Dir::Left));
        let after = kinds(&app.floats[0].tile);
        assert_ne!(after, before, "the panes actually swapped: {after:?}");
        no_wrappers(&app.floats[0].tile, "move");

        // Set-layout, close, and a save/load round trip.
        app.floats[0].tile.set_layout_here(SplitLayout::Rows);
        no_wrappers(&app.floats[0].tile, "set-layout");
        let _ = app.floats[0].tile.close_focused();
        no_wrappers(&app.floats[0].tile, "close");

        // Through the file, which normalizes both layers on the way back in.
        let mut app = sample_app();
        app.slide_ms = 0;
        let _ = frame(&mut app, 110, 30);
        app.toggle_floating();
        app.floats[0]
            .tile
            .add_widget(None, super::super::tile::WidgetSpec::new("health"));
        let saved: Vec<super::super::persist::SavedFloat> = app
            .floats
            .iter()
            .map(|f| super::super::persist::SavedFloat {
                tile: f.tile.clone(),
                place: f.place,
            })
            .collect();
        let text = super::super::persist::to_json_with_floats(&app.tree, &saved);

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("layout.json");
        std::fs::write(&path, &text).expect("write");
        let loaded = super::super::persist::load(&path);
        assert!(loaded.tree.is_workspace_root(), "`load` marks the tree");
        assert!(!loaded.floats.is_empty(), "and read the float back");
        for f in &loaded.floats {
            assert!(!f.tile.is_workspace_root(), "and no float became one");
            no_wrappers(&f.tile, "load");
        }
    }

    /// Every owner still in its own field is NAMED on `App::focus`, so the
    /// migration's remaining work is written where the next person will look.
    ///
    /// A staged refactor whose progress lives only in a commit message is one
    /// nobody can pick up. This fails when an owner moves into `Focus` and the
    /// list is not updated — which is the moment the note goes stale.
    #[test]
    fn the_focus_doc_lists_the_owners_that_have_not_moved_yet() {
        let source = include_str!("tiling.rs");
        let prod = source
            .split_once("\n#[cfg(test)]\nmod tests {")
            .map_or(source, |(before, _)| before);
        // ONLY the paragraph that names the fields, not the whole doc comment.
        //
        // Reading to the end of the comment let any later paragraph answer for
        // the list: the paragraph explaining why the names are qualified spells
        // those names out, so deleting an owner from the list still passed.
        // A test that its own subject can satisfy by talking about itself is
        // not a test, so the window stops at the blank `///` that ends the
        // list — the marker line and the blank under it are skipped first.
        let doc: String = prod
            .lines()
            .skip_while(|l| !l.contains("What is open, for the owners that have moved"))
            .skip(1)
            .skip_while(|l| l.trim() == "///")
            .take_while(|l| l.trim_start().starts_with("///") && l.trim() != "///")
            .collect::<Vec<_>>()
            .join(" ");
        assert!(!doc.is_empty(), "the note is still on the field");

        // An owner has moved when `Focus` has a variant for it.
        //
        // The pairs come from an EXHAUSTIVE match on `Owner`, not a list
        // written out here: the list version silently kept checking four
        // owners that had been deleted and would have skipped any owner added
        // since. Now a new owner does not compile until it says where its
        // state lives.
        // Fields are named by their OWNING TYPE, `App::picker` and not `picker`,
        // because the bare names collide: `App::picker` is the widget picker and
        // `ConfigEdit::picker` is the config editor's source dropdown. Matching
        // the bare word, this test would have taken the note's sentence about the
        // dropdown as proof that `Owner::Picker` was recorded, and passed while
        // the widget picker went unmentioned. A field path is unique per type,
        // so the qualified form cannot alias another owner's state.
        let moved = |name: &str| prod.contains(&format!("Focus::{name}("));
        let pairs: Vec<(&str, &str)> = Owner::ALL
            .iter()
            .filter_map(|o| match o {
                Owner::Help => Some(("Help", "App::help")),
                Owner::Palette => Some(("Palette", "App::find")),
                Owner::CommandLine => Some(("CommandLine", "App::cmdline")),
                Owner::Picker => Some(("Picker", "App::picker")),
                Owner::Rename => Some(("Rename", "App::rename")),
                Owner::Form => Some(("Form", "App::configs")),
                Owner::Dropdown => Some(("Dropdown", "App::configs")),
                // Both hang off ONE `row_menu`: the form is a field of the menu
                // that opened it, so there is one place a menu can be and no way
                // for the two to disagree about which row is being acted on.
                Owner::RowMenu | Owner::RowForm => Some(("RowMenu", "App::row_menu")),
                Owner::TopicPick => Some(("TopicPick", "App::topic_pick")),
                Owner::None => None,
            })
            .collect();
        assert!(pairs.len() >= 4, "too few owners to prove anything");
        for (owner, field) in pairs {
            if moved(owner) {
                assert!(
                    !doc.contains(&format!("`{field}`")),
                    "{owner} has moved into Focus but the note still lists `{field}`"
                );
            } else {
                assert!(
                    doc.contains(&format!("`{field}`")),
                    "{owner} is still its own field `{field}` and the note does not say so"
                );
            }
        }
    }

    /// **An owner that has the keyboard is on screen.**
    ///
    /// The class test for the whole overlay stack. `input_owner` was one
    /// documented precedence chain and DRAWING was a separate sequence of
    /// `if …is_some()` calls whose order was the z-order, with nothing tying
    /// them. An owner active but not drawn is a frozen console; an owner drawn
    /// under something else is a keystroke going somewhere the operator cannot
    /// see. Both have shipped — the config dropdown could own input while
    /// neither draw site fired, and a DETAIL buffer outliving its editor
    /// swallowed every key and every click, leaving only Ctrl-C — and each was
    /// repaired at its own site rather than by a rule.
    ///
    /// So: for every owner, put the console in that state, assert it owns input,
    /// and assert its layer is actually on the screen.
    #[test]
    fn every_owner_that_holds_the_keyboard_is_drawn() {
        // What each owner's layer puts on screen when it is up.
        let marker = |o: Owner| -> Option<&'static str> {
            match o {
                Owner::Help => Some("help"),
                Owner::Palette => Some("find ·"),
                Owner::CommandLine => Some(":"),
                Owner::Picker => Some("add widget ·"),
                // The editor is a centred float, titled with the pane's kind
                // and carrying its tab rail down the left.
                Owner::Form => Some("SOURCE"),
                // The dropdown draws INSIDE the editor, so what proves it is up
                // is the editor still being there with a list over it — there
                // is no marker of its own to look for that the form does not
                // already put on screen.
                Owner::Dropdown => None,
                // The menu is a list of the offers for the row, drawn over the
                // pane; the fixture below gives it one called `probe`.
                Owner::RowMenu => Some("probe"),
                // The picker lists the running feeds; the fixture starts two,
                // so their topic names are what proves it is up.
                Owner::TopicPick => Some("a.m"),
                // The form is a titled modal in the middle of the pane, and its
                // own footer names the keys that leave it.
                Owner::RowForm => Some("esc cancel"),
                // Not an overlay: a rename is drawn in place on the tab strip.
                Owner::Rename | Owner::None => None,
            }
        };

        // Every owner is either drawn or DELIBERATELY exempt — the `marker`
        // match is exhaustive over `Owner`, so an owner added later cannot be
        // skipped by omission; whoever adds it has to say which it is.
        let expected = Owner::ALL.iter().filter(|o| marker(**o).is_some()).count();
        assert!(
            expected >= 4,
            "only {expected} owners draw an overlay — if that is right the \
             floor below is stale, and if it is not this test proves nothing"
        );

        let mut checked = 0;
        for owner in Owner::ALL {
            let Some(mark) = marker(owner) else { continue };
            let mut app = sample_app();
            app.slide_ms = 0;
            let _ = frame(&mut app, 120, 30);
            set_up_owner(&mut app, owner);
            let _ = frame(&mut app, 120, 30);

            assert_eq!(
                app.input_owner(),
                owner,
                "{owner:?}: the state did not give it the keyboard"
            );
            let drawn = frame(&mut app, 120, 30);
            assert!(
                drawn.contains(mark),
                "{owner:?} owns the keyboard but `{mark}` is not on screen:\n{drawn}"
            );
            checked += 1;
        }
        assert_eq!(checked, expected, "an owner with a marker went unexercised");
    }

    /// **The list tabs EDIT.** `Space` switches a row off, `d` deletes one.
    ///
    /// They rendered and accepted nothing for a while: the editor drew the
    /// merged action list, the filters and the alerts, and every key that would
    /// have changed one did nothing. A settings panel that only displays is a
    /// settings panel an operator stops opening.
    ///
    /// Asserted against the pane's PERSISTED config rather than the editor's
    /// own state, because the editor holds no copy — the write goes through the
    /// grid to `set_leaf_config`, and anything short of that is an edit the
    /// layout file never hears about.
    #[test]
    fn the_list_tabs_switch_a_row_off_and_delete_one() {
        let mut app = sample_app();
        app.slide_ms = 0;
        let _ = frame(&mut app, 120, 30);
        // The FOCUSED pane, not `config_target` — there is no editor open yet,
        // and its target is now the pane it was opened on rather than whatever
        // has focus, so it has nothing to report until it exists.
        let id = app.focused_pane().map(Tile::id).expect("a pane");
        app.set_leaf_config(
            id,
            &serde_json::json!({
                "filters": [
                    {"col": "sym", "op": "=", "value": "BTC"},
                    {"col": "sym", "op": "=", "value": "ETH"},
                ],
                "actions": [{"id": "open"}, {"id": "copy"}],
            }),
        );

        app.handle_key(alt(KeyCode::Char('c')));
        // Asserted through `focused_config`, not against a slot: state is
        // per-pane, and what makes an editor the one the keys reach is that its
        // pane has the focus.
        assert!(app.focused_config().is_some(), "Alt-c opened the editor");

        // ACTIONS, into the body, down one row, and switch it off. `C` is the
        // mnemonic the rail underlines for a`C`tions.
        app.handle_key(key(KeyCode::Char('C'), false));
        assert_eq!(
            app.focused_config().map(|c| c.tab),
            Some(super::super::super::widget::config::Tab::Actions),
            "`C` reaches ACTIONS"
        );
        app.handle_key(key(KeyCode::Right, false));
        app.handle_key(key(KeyCode::Down, false));
        assert_eq!(
            app.config_selection(),
            Some((super::super::super::widget::grid::EditSection::Action, 1)),
            "the cursor is on the second action"
        );
        app.handle_key(key(KeyCode::Char(' '), false));

        let (_, cfg) = app.pane_config(id);
        assert_eq!(
            cfg["actions_off"],
            serde_json::json!(["copy"]),
            "the second action is switched off in the stored config: {cfg}"
        );

        // And ON again — a toggle that only goes one way is a switch that
        // cannot be undone without editing the file by hand.
        app.handle_key(key(KeyCode::Char(' '), false));
        let (_, cfg) = app.pane_config(id);
        assert_eq!(
            cfg["actions_off"],
            serde_json::json!([]),
            "and back on: {cfg}"
        );

        // FILTERS: delete the row under the cursor.
        app.handle_key(key(KeyCode::Char('F'), false));
        app.handle_key(key(KeyCode::Right, false));
        assert_eq!(
            app.config_selection(),
            Some((super::super::super::widget::grid::EditSection::Filter, 0)),
            "the cursor starts on the first filter"
        );
        app.handle_key(key(KeyCode::Char('d'), false));

        let (_, cfg) = app.pane_config(id);
        let left = cfg["filters"].as_array().expect("filters").len();
        assert_eq!(left, 1, "one filter deleted, one left: {cfg}");
        assert_eq!(
            cfg["filters"][0]["value"], "ETH",
            "and it is the one that was NOT under the cursor: {cfg}"
        );
    }

    /// **The config editor is a WIDGET in its own pane, pinned to its target.**
    ///
    /// It was a floating modal: its own draw site, its own input owner, its own
    /// rules for what dismissed it. Being a pane costs none of that — the
    /// tiling layer already answers where it lives, what covers it and how it
    /// closes, and it answers them the same way for every other widget.
    ///
    /// Two facts are now separate and both matter: the pane it LIVES in, and
    /// the pane it CONFIGURES. An overlay drawn on its subject could imply the
    /// second from the first; a pane cannot, so it carries the target.
    #[test]
    fn the_config_editor_is_a_pane_pinned_to_its_target() {
        let mut app = sample_app();
        app.slide_ms = 0;
        let _ = frame(&mut app, 120, 30);
        let subject = app.focused_pane().map(Tile::id).expect("a pane");
        let before = app.tree.pane_count();

        // `$mod-c` PLACES it, like adding any other widget — the pane count
        // grows and focus lands on what was just placed.
        app.handle_key(alt(KeyCode::Char('c')));
        assert_eq!(app.tree.pane_count(), before + 1, "a pane was placed");
        choose_node(&mut app);
        let editor = app.focused_pane().map(Tile::id).expect("a pane");
        assert_ne!(editor, subject, "focus moved to the editor's own pane");
        assert_eq!(
            app.config_target(),
            Some(subject),
            "and it configures the pane it was opened on, not itself"
        );

        // It draws where the tree put it, not centred over everything.
        let f = frame(&mut app, 120, 30);
        assert!(f.contains("SOURCE"), "the editor is on screen:\n{f}");

        // `$mod-c` again closes it — which for a pane means closing the pane.
        app.handle_key(alt(KeyCode::Char('c')));
        assert_eq!(app.tree.pane_count(), before, "the pane went away");
        // The state went with the pane. Reaped by `reconcile_configs`, which the
        // next key or frame runs — asserted here through a frame, because a
        // state that outlives its pane is an `Owner::Form` with nothing on
        // screen.
        let _ = frame(&mut app, 120, 30);
        assert!(
            app.configs.is_empty(),
            "and the editor's state with it: {:?}",
            app.configs.keys().collect::<Vec<_>>()
        );
    }

    /// **A config pane placed through the PICKER is a real editor.**
    ///
    /// `config` is a placeable kind, so `$mod-d` can put one anywhere — and the
    /// editor's state used to hang off a single slot that only `$mod-c` filled.
    /// A pane whose kind says "config" and which draws a default and answers no
    /// keys is the worst of both: it looks placed and it does not work.
    ///
    /// State is created by `reconcile_configs` for every config pane in the
    /// tree, whatever route put it there, so the picker's pane is an editor like
    /// any other — targeting ITSELF, because nothing told it otherwise.
    #[test]
    fn a_config_pane_from_the_picker_draws_an_editor() {
        let mut app = sample_app();
        app.slide_ms = 0;
        let _ = frame(&mut app, 120, 30);

        // Place it the way any other widget is placed.
        app.tree
            .add_widget(app.selected, super::super::tile::WidgetSpec::new("config"));
        let _ = frame(&mut app, 120, 30);
        choose_node(&mut app);
        let f = frame(&mut app, 120, 30);
        assert!(
            f.contains("SOURCE"),
            "a config pane draws the editor however it was placed:\n{f}"
        );

        let pane = app.focused_pane().map(Tile::id).expect("the placed pane");
        assert_eq!(
            app.configs.get(&pane).map(|c| c.target),
            Some(pane),
            "and it has state of its own, targeting itself for want of a better answer"
        );
        assert_eq!(
            app.input_owner(),
            Owner::Form,
            "and it takes keys, which is the half a default-drawn pane never had"
        );
    }

    /// **With several feeds, `Enter` on an unbound pane picks one.**
    ///
    /// The pane already named its own fix — "set `topic` to one of these" — and
    /// had no way to apply it: a dead end that told the operator what to do and
    /// offered no means of doing it. `Enter` now offers the running feeds, and
    /// choosing one binds the pane through the same write path every other
    /// config edit takes, so it survives a restart.
    #[test]
    fn enter_on_an_unbound_pane_offers_the_running_feeds_and_binds_one() {
        use crate::node::schema::Schema;

        let mut app = App::new(Tile::split(
            SplitLayout::Tabbed,
            vec![Tile::split(SplitLayout::Cols, vec![Tile::leaf("table")]).named("w")],
        ));
        app.slide_ms = 0;
        for node in ["alpha", "beta"] {
            let schema: Schema = serde_json::from_value(serde_json::json!({
                "measurement": "m",
                "tags": [{"id": "k"}],
                "fields": [{"id": "v", "type": "integer"}],
            }))
            .expect("a well-formed schema");
            let mut bus = app.bus.lock().expect("the bus");
            bus.declare(node, schema.clone()).expect("declared");
            let p = schema
                .decode_point(&serde_json::json!({
                    "tags": {"k": node}, "fields": {"v": 1}, "time": 1,
                }))
                .expect("a decodable point");
            bus.publish(node, p).expect("landed");
        }

        // Two feeds and no instruction: the pane says so and draws no rows.
        let f = frame(&mut app, 120, 20);
        assert!(f.contains("several feeds"), "{f}");
        let pane = app.focused_pane().map(Tile::id).expect("a pane");

        app.handle_key(key(KeyCode::Enter, false));
        assert_eq!(
            app.input_owner(),
            Owner::TopicPick,
            "the picker has the keys"
        );
        let f = frame(&mut app, 120, 20);
        assert!(
            f.contains("alpha.m") && f.contains("beta.m"),
            "the picker lists every running feed:\n{f}"
        );

        // Choose the SECOND, so the test cannot pass on a picker that always
        // takes the first.
        app.handle_key(key(KeyCode::Char('j'), false));
        app.handle_key(key(KeyCode::Enter, false));
        assert!(app.topic_pick.is_none(), "choosing closes the picker");
        assert_eq!(
            app.pane_config(pane)
                .1
                .get("topic")
                .and_then(|v| v.as_str()),
            Some("beta.m"),
            "the binding was written to the pane's own config"
        );
        let f = frame(&mut app, 120, 20);
        assert!(
            !f.contains("several feeds"),
            "the pane is still asking after being told:\n{f}"
        );
        assert!(
            f.contains("beta"),
            "and draws the feed it was bound to:\n{f}"
        );

        // Esc cancels without binding.
        let mut app2 = app;
        app2.set_leaf_config(pane, &serde_json::json!({ "topic": "" }));
        app2.handle_key(key(KeyCode::Enter, false));
        assert_eq!(app2.input_owner(), Owner::TopicPick);
        app2.handle_key(key(KeyCode::Esc, false));
        assert!(app2.topic_pick.is_none(), "esc closed it");
    }

    /// **TWO table panes on one feed keep their own cursor, columns and menu.**
    ///
    /// The shape this console has shipped bugs from twice: a single slot of
    /// state answering for whichever pane last wrote to it. With two config
    /// panes it meant keys reached one editor while the operator looked at
    /// another; the row cursor, the column arrangement and the action menu are
    /// the same hazard, so each is per pane and this presses keys at both to
    /// prove it.
    #[test]
    fn two_table_panes_keep_their_own_cursor_columns_and_menu() {
        use crate::node::schema::Schema;

        let mut app = App::new(Tile::split(
            SplitLayout::Tabbed,
            vec![Tile::split(
                SplitLayout::Cols,
                vec![Tile::leaf("table"), Tile::leaf("table")],
            )
            .named("w")],
        ));
        app.slide_ms = 0;
        let schema: Schema = serde_json::from_value(serde_json::json!({
            "measurement": "market",
            "tags": [{"id": "symbol"}],
            "fields": [
                {"id": "px", "type": "decimal"},
                {"id": "venue", "type": "text"},
            ],
            "actions": [{"id": "probe", "label": "probe"}],
        }))
        .expect("a well-formed schema");
        {
            let mut bus = app.bus.lock().expect("the bus");
            bus.declare("gen", schema.clone()).expect("declared");
            for sym in ["AAA", "BBB", "CCC"] {
                let p = schema
                    .decode_point(&serde_json::json!({
                        "tags": {"symbol": sym},
                        "fields": {"px": "1", "venue": "X"},
                        "time": 1,
                    }))
                    .expect("a decodable point");
                bus.publish("gen", p).expect("landed");
            }
        }
        let _ = frame(&mut app, 140, 20);

        let panes: Vec<u64> = app.leaf_hits.iter().map(|h| h.id).collect();
        assert_eq!(panes.len(), 2, "two table panes");
        let (a, b) = (panes[0], panes[1]);

        // Focus the FIRST, step INTO its widget, and move its row cursor down
        // twice. `i` because bare keys belong to the pane until then.
        app.focused_layer_mut().focus_leaf(a);
        app.handle_key(key(KeyCode::Char('i'), false));
        app.handle_key(key(KeyCode::Char('j'), false));
        app.handle_key(key(KeyCode::Char('j'), false));
        assert_eq!(app.row_cursor(a), 2);
        assert_eq!(app.row_cursor(b), 0, "the other pane's cursor did not move");

        // Delete a column in the first. The second keeps all of them.
        app.handle_key(key(KeyCode::Char('l'), false)); // column cursor -> px
        app.handle_key(key(KeyCode::Char('d'), false));
        app.handle_key(key(KeyCode::Char('d'), false));
        let cols_of = |app: &App, id: u64| {
            let (_, cfg) = app.pane_config(id);
            let bus = app.bus.lock().expect("the bus");
            let t = bus.topic("gen.market").expect("declared");
            crate::console::widget::feed::columns(t, &cfg)
        };
        assert_eq!(
            cols_of(&app, a),
            vec!["symbol", "venue"],
            "`dd` took the column under the cursor"
        );
        assert_eq!(
            cols_of(&app, b),
            vec!["symbol", "px", "venue"],
            "and left the other pane alone"
        );

        // `u` puts it back, in place.
        app.handle_key(key(KeyCode::Char('u'), false));
        assert_eq!(cols_of(&app, a), vec!["symbol", "px", "venue"], "undone");

        // ONE AXIS IS MARKED AT A TIME. The column ops above left the mark on
        // the COLUMN, so there is no selected row and `Enter` opens nothing —
        // and says which of the two reasons it is, rather than claiming a table
        // of three rows has none.
        app.handle_key(key(KeyCode::Enter, false));
        assert!(
            app.row_menu.is_none(),
            "a row menu opened while a COLUMN was marked"
        );
        assert!(
            app.status().0.contains("column is marked"),
            "and said why: {:?}",
            app.status().0
        );

        // Marking a row again is what arms it.
        app.handle_key(key(KeyCode::Char('k'), false));

        // A MENU belongs to the pane it was opened on, and does not survive the
        // focus moving away — a list on screen that takes no keys cannot even
        // be dismissed, because `Esc` never reaches it.
        app.handle_key(key(KeyCode::Enter, false));
        assert!(app.row_menu.as_ref().is_some_and(|m| m.pane == a));
        app.focused_layer_mut().focus_leaf(b);
        app.entered = None;
        let _ = frame(&mut app, 140, 20);
        assert!(
            app.row_menu.is_none(),
            "a menu outlived the focus of the pane it belonged to"
        );
    }

    /// **A `table` pane draws what the service manager put on the bus.**
    ///
    /// The end-to-end shape of the data path, at the seam that matters: points
    /// land on `App::bus` from a reader thread, and the next frame draws them.
    /// Every other test in this file proves the window manager works without a
    /// data layer; this one proves the data layer arrives.
    ///
    /// Published DIRECTLY rather than through a subprocess, so the assertion is
    /// about the console and not about python being installed. That the real
    /// scripts agree with this shape is `node::manager`'s to prove.
    #[test]
    fn a_table_pane_draws_the_points_on_the_bus() {
        use crate::node::schema::Schema;

        let mut app = App::new(Tile::split(
            SplitLayout::Tabbed,
            vec![Tile::split(SplitLayout::Cols, vec![Tile::leaf("table")]).named("w")],
        ));
        app.slide_ms = 0;

        // Before anything is published: the pane is UNBOUND, and says so in the
        // operator's terms. An empty bus must not make a pane report a fault —
        // there is nothing wrong with a console whose services are not running
        // — but it must not say `no data layer` either, which described the
        // state of this CODEBASE at a moment that has passed and told an
        // operator nothing they could act on.
        let f = frame(&mut app, 120, 20);
        assert!(
            f.contains("no feed is running"),
            "an empty bus names the state, not a fault:\n{f}"
        );
        assert!(
            f.contains("quantui service add"),
            "and names what would fix it — a pane cannot start a service, so \
             this is the one state whose answer is a command and not a key:\n{f}"
        );

        let schema: Schema = serde_json::from_value(serde_json::json!({
            "measurement": "market",
            "tags": [{"id": "symbol"}],
            "fields": [
                {"id": "px", "type": "decimal"},
                {"id": "venue", "type": "text"},
            ],
        }))
        .expect("a well-formed schema");
        {
            let mut bus = app.bus.lock().expect("the bus");
            bus.declare("gen", schema.clone()).expect("declared");
            for (sym, px) in [("AAPL", "184.90"), ("MSFT", "412.05")] {
                let p = schema
                    .decode_point(&serde_json::json!({
                        "tags": {"symbol": sym},
                        "fields": {"px": px, "venue": "XNAS"},
                        "time": 1,
                    }))
                    .expect("a decodable point");
                bus.publish("gen", p).expect("landed");
            }
        }

        let f = frame(&mut app, 120, 20);
        assert!(
            f.contains("AAPL") && f.contains("MSFT"),
            "the rows never reached the pane:\n{f}"
        );
        // CANONICAL form: `Decimal::parse` trims trailing zeros, so `184.90`
        // is stored and drawn as `184.9`. That is the type behaving as
        // designed — the canonical form is what makes two decimals comparable
        // digitwise — and it is asserted here so the behaviour is recorded
        // rather than rediscovered.
        //
        // It does mean a price column is not padded to its currency's minor
        // units on screen. Fixing that needs a per-ROW scale (a JPY quote has
        // none, a KWD has three), and `FieldSpec::scale` is per FIELD, so it
        // cannot say it. Left as a display question, not patched here.
        assert!(f.contains("184.9"), "the price never arrived:\n{f}");
        assert!(
            f.contains("412.05"),
            "a decimal lost digits on the way to the screen:\n{f}"
        );
        assert!(
            f.contains("SYMBOL") && f.contains("PX"),
            "the columns come from the manifest:\n{f}"
        );
        assert!(
            f.contains("gen.market"),
            "a pane showing the only feed must say WHICH feed:\n{f}"
        );
        assert!(
            !f.contains("no data layer"),
            "the placeholder outlived the data:\n{f}"
        );
    }

    /// **A pane that is not a `table` keeps its own content.**
    ///
    /// `health` computes its rows from what the console knows. A pane of it
    /// that drew market data because a feed happened to be the only one running
    /// would be showing the operator something they did not ask for, under a
    /// label saying otherwise.
    #[test]
    fn a_feed_does_not_leak_into_panes_that_are_not_tables() {
        use crate::node::schema::Schema;
        let mut app = sample_app();
        app.slide_ms = 0;
        let schema: Schema = serde_json::from_value(serde_json::json!({
            "measurement": "market",
            "tags": [{"id": "symbol"}],
            "fields": [{"id": "px", "type": "decimal"}],
        }))
        .expect("a well-formed schema");
        {
            let mut bus = app.bus.lock().expect("the bus");
            bus.declare("gen", schema.clone()).expect("declared");
            let p = schema
                .decode_point(&serde_json::json!({
                    "tags": {"symbol": "AAPL"},
                    "fields": {"px": "1"},
                    "time": 1,
                }))
                .expect("a decodable point");
            bus.publish("gen", p).expect("landed");
        }
        let f = frame(&mut app, 120, 20);
        assert!(
            !f.contains("AAPL"),
            "market data leaked into a health pane:\n{f}"
        );
    }

    /// **Every control the config editor draws answers the mouse.**
    ///
    /// `config::render` returns a whole `Hits` — the tab rail, SAVE and RUN, the
    /// interval field, the source caret and the rows of an open list — and the
    /// one call site read `body_top` and threw the rest away. `01311aa` wrote
    /// `let _ = config::render(…)`, `81528d2` rescued `body_top` alone, and
    /// nothing outside `widget/config.rs` so much as named `Btn` or `TabHit`, so
    /// this never worked once: clicking a tab, SAVE, the caret, or a choice in
    /// an open list did nothing whatsoever. Every one of those fields carries a
    /// doc comment saying it exists precisely to stop that — "a caret that says
    /// 'this opens' and does not open when clicked is a control that lies".
    ///
    /// Driven FROM the hit map the renderer produced, rather than from
    /// hand-written coordinates, so the test clicks where each control actually
    /// is and a control that moves stays covered.
    ///
    /// The verbs are the KEYBOARD's — `config_set_tab`, `config_pick_option`,
    /// `config_step_interval`, `save_layout_now`. A click path with its own copy
    /// of them is the drift this crate keeps producing.
    #[test]
    fn every_control_the_config_editor_draws_answers_the_mouse() {
        use super::super::super::widget::config::{Btn, Tab};
        use serde_json::Value;

        let mut app = sample_app();
        app.slide_ms = 0;
        app.do_action("config", None);
        choose_node(&mut app);
        let pane = app.focused_pane().map(Tile::id).expect("the editor's pane");
        // NOT the same pane. `config` opens an editor on the pane that had the
        // focus, so the editor's own state lives under `pane` while every edit
        // it makes lands on `target` — which is exactly the distinction a click
        // path with its own copy of the verbs would be free to get wrong.
        let target = app
            .config_target()
            .expect("an editor knows the pane it is configuring");

        // ---- the tab rail ----
        let _ = frame(&mut app, 120, 30);
        let (tx, ty, want) = {
            let (_, h) = app
                .config_hits
                .iter()
                .find(|(p, _)| *p == pane)
                .expect("the editor drew and reported where its controls landed");
            let &(x0, _, y, t) = h
                .tabs
                .iter()
                .find(|&&(.., t)| t != Tab::Source)
                .expect("the rail draws every tab, not only the open one");
            (x0, y, t)
        };
        app.handle_mouse(tx, ty);
        assert_eq!(
            app.configs.get(&pane).map(|c| c.tab),
            Some(want),
            "clicking {want:?} on the rail did not switch to it"
        );

        // ---- the interval field, on the tab that draws it ----
        app.config_set_tab(Tab::Source);
        let _ = frame(&mut app, 120, 30);
        let before = super::super::super::widget::config::interval_in(&app.pane_config(target).1)
            .to_string();
        let (ix, iy) = {
            let (_, h) = app
                .config_hits
                .iter()
                .find(|(p, _)| *p == pane)
                .expect("the editor drew");
            let &(x0, _, y, _) = h
                .buttons
                .iter()
                .find(|&&(.., b)| b == Btn::Interval)
                .expect("SOURCE draws the interval field");
            (x0, y)
        };
        app.handle_mouse(ix, iy);
        let after = super::super::super::widget::config::interval_in(&app.pane_config(target).1)
            .to_string();
        assert_ne!(
            before, after,
            "the interval field is drawn as a live control and the click did not step it"
        );

        // ---- a dropped list: a row is choosable, and the caret shuts it again
        //
        // Seeded rather than opened through the registry, so the assertion does
        // not depend on which nodes happen to be installed where the test runs.
        {
            let c = app.configs.get_mut(&pane).expect("the editor's own state");
            c.picker.options = vec!["alpha".into(), "beta".into()];
            c.picker.details = vec![String::new(), String::new()];
            c.picker.open = true;
            c.picker.sel = 0;
        }
        let _ = frame(&mut app, 120, 30);
        let (ox, oy) = {
            let (_, h) = app
                .config_hits
                .iter()
                .find(|(p, _)| *p == pane)
                .expect("the editor drew");
            let &(x0, _, y, _) = h
                .options
                .iter()
                .find(|&&(.., i)| i == 1)
                .expect("an open list reports a hit box per row");
            (x0, y)
        };
        app.handle_mouse(ox, oy);
        assert_eq!(
            app.pane_config(target)
                .1
                .get("node")
                .and_then(Value::as_str),
            Some("beta"),
            "clicking a choice did not commit it — the row the operator aimed at, \
             not the one the highlight was on"
        );
        assert!(
            !app.configs[&pane].picker.open,
            "choosing leaves the list down"
        );

        {
            let c = app.configs.get_mut(&pane).expect("the editor's own state");
            c.picker.options = vec!["alpha".into()];
            c.picker.details = vec![String::new()];
            c.picker.open = true;
        }
        let _ = frame(&mut app, 120, 30);
        let (dx, dy) = {
            let (_, h) = app
                .config_hits
                .iter()
                .find(|(p, _)| *p == pane)
                .expect("the editor drew");
            let r = h.dropdown.expect("SOURCE draws the control that opens it");
            (r.x, r.y)
        };
        app.handle_mouse(dx, dy);
        assert!(
            !app.configs[&pane].picker.open,
            "`▴` says the list will go up; clicking it left the list down"
        );

        // ---- SAVE and RUN ----
        //
        // READ-ONLY, so the click provably reaches the one layout writer without
        // this test writing a file. `save_layout_now` is `:write`'s own body:
        // the button honours read-only mode because it IS that verb, not a
        // second copy of it that would have to remember to.
        app.read_only = true;
        let _ = frame(&mut app, 120, 30);
        let (sx, sy) = {
            let (_, h) = app
                .config_hits
                .iter()
                .find(|(p, _)| *p == pane)
                .expect("the editor drew");
            let &(x0, _, y, _) = h
                .buttons
                .iter()
                .find(|&&(.., b)| b == Btn::Save)
                .expect("the rail draws SAVE");
            (x0, y)
        };
        app.handle_mouse(sx, sy);
        let f = frame(&mut app, 120, 30);
        assert!(
            f.contains("read-only"),
            "SAVE did not reach the layout writer:\n{f}"
        );

        let (rx, ry) = {
            let (_, h) = app
                .config_hits
                .iter()
                .find(|(p, _)| *p == pane)
                .expect("the editor drew");
            let &(x0, _, y, _) = h
                .buttons
                .iter()
                .find(|&&(.., b)| b == Btn::Run)
                .expect("SOURCE draws RUN");
            (x0, y)
        };
        app.handle_mouse(rx, ry);
        let f = frame(&mut app, 120, 30);
        assert!(
            f.contains("no query runtime"),
            "RUN answered with silence, which is indistinguishable from a dead button:\n{f}"
        );
    }

    /// **A pane too small to draw the editor reports no scroll offset, and the
    /// operator's position survives.**
    ///
    /// The renderer stores the offset it actually used back onto the pane, so
    /// an offset into a list that has since shrunk snaps to the end. But a rect
    /// too small for the editor bailed out returning a DEFAULT `Hits`, whose
    /// `body_top` is `0` — indistinguishable from "drew, at the top". So the
    /// bail-out wrote a zero over the position: shrink a pane past the minimum
    /// and grow it back, and forty rows of scrolling were gone.
    #[test]
    fn a_pane_too_small_to_draw_the_editor_keeps_its_scroll_position() {
        let mut app = sample_app();
        app.slide_ms = 0;
        app.do_action("config", None);
        choose_node(&mut app);
        let pane = app.focused_pane().map(Tile::id).expect("the editor's pane");
        app.configs
            .get_mut(&pane)
            .expect("the editor's own state")
            .scroll = 40;

        // Too small for the editor's rail, header, body and footer, so `render`
        // draws nothing and has no offset to report.
        let _ = frame(&mut app, 12, 5);

        assert_eq!(
            app.configs.get(&pane).map(|c| c.scroll),
            Some(40),
            "a frame that could not draw threw the operator's position away"
        );
    }

    /// **The visualization list offers what the NODE declares, and marks what
    /// this build cannot draw.**
    ///
    /// Both halves matter. A fixed `table/bar/line` menu would offer a gauge to
    /// a feed with six numeric fields and a heatmap to one with no tags —
    /// `Schema::views` already answers that from the declared shape. And the
    /// console draws only the grid so far, so a list that quietly omitted the
    /// rest would read as a node supporting one view, while a list that offered
    /// them unmarked would be six controls that lie.
    #[test]
    fn the_visualization_list_is_the_nodes_own_and_says_what_is_undrawn() {
        use crate::node::schema::Schema;

        let mut app = App::new(Tile::split(
            SplitLayout::Tabbed,
            vec![Tile::split(SplitLayout::Cols, vec![Tile::leaf("table")]).named("w")],
        ));
        app.slide_ms = 0;
        // Two tags and several numbers, so this node declares a heatmap but NOT
        // a gauge — the derivation is the point.
        let schema: Schema = serde_json::from_value(serde_json::json!({
            "measurement": "m",
            "tags": [{"id": "a"}, {"id": "b"}],
            "fields": [{"id": "x", "type": "integer"}, {"id": "y", "type": "integer"}],
        }))
        .expect("a well-formed schema");
        {
            let mut bus = app.bus.lock().expect("the bus");
            bus.declare("viz", schema).expect("declared");
        }
        let _ = frame(&mut app, 140, 24);
        let subject = app.focused_pane().map(Tile::id).expect("a pane");
        app.set_leaf_config(subject, &serde_json::json!({ "node": "viz" }));
        app.do_action("config", None);

        app.handle_key(key(KeyCode::Char('v'), false));
        let offered: Vec<String> = app
            .configs
            .values()
            .next()
            .map(|c| c.picker.options.clone())
            .unwrap_or_default();
        assert!(
            offered.contains(&"heatmap".to_string()),
            "two tags and a number declare a heatmap: {offered:?}"
        );
        assert!(
            !offered.contains(&"gauge".to_string()),
            "a gauge wants exactly one number, and this node has two: {offered:?}"
        );

        let f = frame(&mut app, 140, 24);
        assert!(
            f.contains("not drawn yet"),
            "an unbuilt view is offered without saying so:\n{f}"
        );

        // Choosing writes `view`, NOT `node` — one picker serves both lists.
        let at = offered
            .iter()
            .position(|v| v == "bars")
            .expect("bars is declared");
        for _ in 0..at {
            app.handle_key(key(KeyCode::Down, false));
        }
        app.handle_key(key(KeyCode::Enter, false));
        let cfg = app.pane_config(subject).1;
        assert_eq!(
            cfg.get("view").and_then(|v| v.as_str()),
            Some("bars"),
            "the choice did not reach `view`: {cfg}"
        );
        assert_eq!(
            cfg.get("node").and_then(|v| v.as_str()),
            Some("viz"),
            "and it must not have overwritten the node: {cfg}"
        );
    }

    /// **Editing a param writes it to the database.**
    ///
    /// The form is only a picture of settings unless what is typed is stored
    /// and reaches the node. `Enter` opens the field, typing edits it, `Enter`
    /// commits — and a field cleared to nothing REMOVES the answer so the
    /// manifest's default applies again, rather than storing an empty string
    /// over it.
    #[test]
    fn editing_a_param_saves_it_to_the_database() {
        use crate::console::widget::store::Store;
        use crate::node::schema::Schema;

        let cfg_dir = shared_test_config_dir();

        let mut app = App::new(Tile::split(
            SplitLayout::Tabbed,
            vec![Tile::split(SplitLayout::Cols, vec![Tile::leaf("table")]).named("w")],
        ));
        app.slide_ms = 0;
        let schema: Schema = serde_json::from_value(serde_json::json!({
            "measurement": "m",
            "tags": [{"id": "k"}],
            "fields": [{"id": "v", "type": "integer"}],
            "params": [{ "id": "rate", "type": "integer", "default": 20 }],
        }))
        .expect("a well-formed schema");
        {
            let mut bus = app.bus.lock().expect("the bus");
            bus.declare("cfgnode", schema).expect("declared");
        }
        let _ = frame(&mut app, 140, 24);
        let subject = app.focused_pane().map(Tile::id).expect("a pane");
        app.set_leaf_config(subject, &serde_json::json!({ "node": "cfgnode" }));
        app.do_action("config", None);
        app.handle_key(key(KeyCode::Char('P'), false));

        // Enter opens the field, pre-filled with what it is running with.
        app.handle_key(key(KeyCode::Enter, false));
        let f = frame(&mut app, 140, 24);
        assert!(f.contains("editing"), "the field did not open:\n{f}");

        // Clear it and type a new value.
        for _ in 0..4 {
            app.handle_key(key(KeyCode::Backspace, false));
        }
        for c in "200".chars() {
            app.handle_key(key(KeyCode::Char(c), false));
        }
        app.handle_key(key(KeyCode::Enter, false));

        let stored = Store::open(&cfg_dir)
            .expect("the store opens")
            .node_config("cfgnode")
            .expect("read")
            .expect("a row was written");
        assert_eq!(
            stored.get("rate").and_then(|v| v.as_i64()),
            Some(200),
            "the typed value did not reach the database: {stored}"
        );

        // CLEARING removes the answer, so the declared default applies again —
        // rather than storing "" over it.
        app.handle_key(key(KeyCode::Enter, false));
        for _ in 0..8 {
            app.handle_key(key(KeyCode::Backspace, false));
        }
        app.handle_key(key(KeyCode::Enter, false));
        let stored = Store::open(&cfg_dir)
            .expect("opens")
            .node_config("cfgnode")
            .expect("read")
            .expect("row");
        assert!(
            stored.get("rate").is_none(),
            "clearing stored an empty value over the default: {stored}"
        );
    }

    /// **The PARAMS tab is generated from the node's manifest.**
    ///
    /// Not a hand-written form: a node declares what it can be asked for, and
    /// this draws that list. A console with a form per node would need editing
    /// every time a node changed, which is the thing self-describing plugins
    /// exist to stop.
    ///
    /// The VALUE column says where each value came from — a stored answer and a
    /// declared default look identical otherwise and behave differently:
    /// clearing an answer restores the default, clearing a default does nothing.
    #[test]
    fn the_params_tab_is_built_from_what_the_node_declares() {
        use crate::node::schema::Schema;

        let mut app = App::new(Tile::split(
            SplitLayout::Tabbed,
            vec![Tile::split(SplitLayout::Cols, vec![Tile::leaf("table")]).named("w")],
        ));
        app.slide_ms = 0;
        let schema: Schema = serde_json::from_value(serde_json::json!({
            "measurement": "m",
            "tags": [{"id": "k"}],
            "fields": [{"id": "v", "type": "integer"}],
            "params": [
                { "id": "rate", "type": "integer", "default": 20 },
                { "id": "slug", "type": "text" },
            ],
        }))
        .expect("a well-formed schema");
        {
            let mut bus = app.bus.lock().expect("the bus");
            bus.declare("gen", schema).expect("declared");
        }
        let _ = frame(&mut app, 140, 24);
        let subject = app.focused_pane().map(Tile::id).expect("a pane");
        app.set_leaf_config(subject, &serde_json::json!({ "node": "gen" }));
        app.do_action("config", None);

        // `P` is the rail's mnemonic for it.
        app.handle_key(key(KeyCode::Char('P'), false));
        let f = frame(&mut app, 140, 24);
        assert!(f.contains("PARAMS"), "the tab is not on the rail:\n{f}");
        assert!(
            f.contains("rate") && f.contains("slug"),
            "the manifest's params are not listed:\n{f}"
        );
        assert!(
            f.contains("20") && f.contains("default"),
            "a declared default is not shown as one:\n{f}"
        );

        // `j` moves the cursor over the DECLARED rows — they are not grid
        // rules, so the count comes from the manifest and not from a rule list.
        let before = app.configs.values().next().map(|c| c.row);
        app.handle_key(key(KeyCode::Char('j'), false));
        let after = app.configs.values().next().map(|c| c.row);
        assert_ne!(before, after, "`j` did not move over the declared params");
    }

    /// **A config pane with no node asks that first, and nothing else.**
    ///
    /// Everything the editor shows is derived from the node's manifest — which
    /// tabs there are, what the settings form asks for, which visualizations
    /// are offered. Before there is a node there is nothing to derive, so five
    /// rails of empty forms would invite an operator to go hunting for the
    /// setting that binds it: the one setting that is not on any of them.
    ///
    /// A pane that CANNOT take a feed is not asked. `health` has no node and
    /// never will, and its filters, alerts and actions apply perfectly well
    /// without one.
    #[test]
    fn a_config_pane_asks_which_node_before_it_shows_anything_else() {
        let mut app = App::new(Tile::split(
            SplitLayout::Tabbed,
            vec![Tile::split(
                SplitLayout::Cols,
                vec![Tile::leaf("table"), Tile::leaf("health")],
            )
            .named("w")],
        ));
        app.slide_ms = 0;
        let _ = frame(&mut app, 140, 24);
        let panes: Vec<u64> = app.leaf_hits.iter().map(|h| h.id).collect();
        let (table, health) = (panes[0], panes[1]);

        // On the TABLE: one question, and no rail behind it.
        app.focused_layer_mut().focus_leaf(table);
        app.do_action("config", None);
        let f = frame(&mut app, 140, 24);
        assert!(f.contains("which node?"), "the editor does not ask:\n{f}");
        assert!(
            !f.contains("FILTERS") && !f.contains("KEYMAP"),
            "it drew tabs over an unanswered question:\n{f}"
        );

        // ANSWERED WITH THE KEYBOARD, which is the only way an operator has:
        // the list owns every key while the question is up.
        let target = app.config_target().expect("an editor is open");
        // Read the highlight off the editor's OWN list rather than naming a
        // node: `reconcile_configs` keeps that list in step with the registry,
        // and what is registered is a property of the machine, not of this
        // test.
        let want = app
            .configs
            .values()
            .next()
            .and_then(|c| c.nodes.value().map(str::to_string));
        let Some(want) = want else {
            eprintln!("SKIPPED: no nodes registered on this machine");
            return;
        };
        app.handle_key(key(KeyCode::Enter, false));
        assert_eq!(
            app.pane_config(target)
                .1
                .get("node")
                .and_then(|v| v.as_str()),
            Some(want.as_str()),
            "choosing from the list did not bind the pane"
        );
        let f = frame(&mut app, 140, 24);
        assert!(!f.contains("which node?"), "still asking:\n{f}");
        assert!(f.contains("SOURCE"), "the rail did not come back:\n{f}");

        // On HEALTH: never asked, because it has no node to pick.
        let mut app = App::new(Tile::split(
            SplitLayout::Tabbed,
            vec![Tile::split(SplitLayout::Cols, vec![Tile::leaf("health")]).named("w")],
        ));
        app.slide_ms = 0;
        let _ = frame(&mut app, 140, 24);
        app.focused_layer_mut().focus_leaf(health);
        app.do_action("config", None);
        let f = frame(&mut app, 140, 24);
        assert!(
            !f.contains("which node?"),
            "a pane that cannot take a feed was asked for one:\n{f}"
        );
        assert!(f.contains("SOURCE"), "and lost its editor:\n{f}");
    }

    /// **TWO config panes, each with its own state, each taking keys when it has
    /// the focus.**
    ///
    /// The state was a single `Option<ConfigEdit>` on `App`. `config` was
    /// already a placeable kind, so a second config pane could always be put on
    /// screen — and only whichever one held the slot had a tab, a cursor, a
    /// target or a keystroke. The other drew a hard-coded default and was inert,
    /// indistinguishable on screen from the live one.
    ///
    /// It failed in both directions and this covers both. Placing a second
    /// editor OVERWROTE the first one's state, so the tab and cursor an operator
    /// had set up vanished; and once two were placed, keys pressed on one editor
    /// were applied to the other, because the slot answered for every pane.
    #[test]
    fn two_config_panes_each_keep_their_own_state_and_take_their_own_keys() {
        use super::super::super::widget::config::Tab;

        let mut app = sample_app();
        app.slide_ms = 0;
        // A second subject, so the two editors have DIFFERENT targets — with one
        // target between them the "wrong editor took the key" half of the bug is
        // invisible.
        app.tree
            .add_widget(app.selected, super::super::tile::WidgetSpec::new("table"));
        let _ = frame(&mut app, 160, 40);
        let mut subjects = Vec::new();
        app.tree.leaf_ids(&mut subjects);
        assert_eq!(subjects.len(), 2, "two panes to configure");
        let (p1, p2) = (subjects[0], subjects[1]);
        // The second subject is a `table`, which CAN take a feed — so its
        // editor would open on the "which node?" screen. This test is about the
        // editor past that point, so it answers the question.
        app.set_leaf_config(p2, &serde_json::json!({ "node": "gen" }));

        // Editor A, opened on the first subject.
        assert!(app.focused_layer_mut().focus_leaf(p1));
        app.handle_key(alt(KeyCode::Char('c')));
        let a = app.focused_pane().map(Tile::id).expect("editor A's pane");

        // Editor B, opened on the second. As a slot this ASSIGNMENT was the bug:
        // it replaced A's state outright.
        assert!(app.focused_layer_mut().focus_leaf(p2));
        app.handle_key(alt(KeyCode::Char('c')));
        let b = app.focused_pane().map(Tile::id).expect("editor B's pane");
        assert_ne!(a, b, "two editors, in two panes");
        let _ = frame(&mut app, 160, 40);

        assert_eq!(
            app.configs.len(),
            2,
            "one state per config pane, not one between them: {:?}",
            app.configs.keys().collect::<Vec<_>>()
        );
        assert_eq!(
            (
                app.configs.get(&a).map(|c| c.target),
                app.configs.get(&b).map(|c| c.target)
            ),
            (Some(p1), Some(p2)),
            "and each still configures the pane it was opened on"
        );

        // A takes the keys while A has the focus. `C` is the mnemonic the rail
        // underlines for a`C`tions.
        assert!(app.focused_layer_mut().focus_leaf(a));
        assert_eq!(app.input_owner(), Owner::Form, "A has the keyboard");
        assert_eq!(app.config_target(), Some(p1), "and reports A's target");
        app.handle_key(key(KeyCode::Char('C'), false));
        assert_eq!(
            (
                app.configs.get(&a).map(|c| c.tab),
                app.configs.get(&b).map(|c| c.tab)
            ),
            (Some(Tab::Actions), Some(Tab::default())),
            "`C` moved A's tab and left B where it was"
        );

        // And B takes its own while B has the focus — without disturbing A.
        assert!(app.focused_layer_mut().focus_leaf(b));
        assert_eq!(app.input_owner(), Owner::Form, "B has the keyboard");
        assert_eq!(app.config_target(), Some(p2), "and reports B's target");
        app.handle_key(key(KeyCode::Char('F'), false));
        assert_eq!(
            (
                app.configs.get(&a).map(|c| c.tab),
                app.configs.get(&b).map(|c| c.tab)
            ),
            (Some(Tab::Actions), Some(Tab::Filters)),
            "`F` moved B's tab and A kept the one it was left on"
        );

        // Both are on screen, each drawing ITS OWN tab. A slot could only ever
        // have drawn one of them from real state.
        let f = frame(&mut app, 160, 40);
        assert_eq!(
            f.matches("SOURCE").count(),
            2,
            "both editors drew their rail:\n{f}"
        );

        // Closing one leaves the other alone — including its state, which as a
        // slot was the only state there was.
        assert!(app.focused_layer_mut().focus_leaf(a));
        app.handle_key(alt(KeyCode::Char('c')));
        let _ = frame(&mut app, 160, 40);
        assert_eq!(
            app.configs.keys().copied().collect::<Vec<_>>(),
            vec![b],
            "A's pane and A's state went, B's stayed"
        );
        assert_eq!(
            app.configs.get(&b).map(|c| c.tab),
            Some(Tab::Filters),
            "and B is still on the tab it was left on"
        );
    }

    /// **The pane being CONFIGURED going away must not take the editor's own
    /// pane with it.**
    ///
    /// Two panes, two lifetimes. As an overlay those were one — it was drawn on
    /// its subject, so the subject vanishing meant the editor had nowhere to
    /// be. A widget in its own pane outlives its target, and closing the target
    /// must leave a pane that says so rather than one that silently edits
    /// nothing, or half-writes into an id that no longer resolves.
    #[test]
    fn the_target_going_away_does_not_close_the_editors_pane() {
        let mut app = sample_app();
        app.slide_ms = 0;
        // A second pane, so closing the target is not closing the last one.
        app.tree
            .add_widget(app.selected, super::super::tile::WidgetSpec::new("health"));
        let _ = frame(&mut app, 120, 30);

        app.handle_key(alt(KeyCode::Char('c')));
        let editor = app.focused_pane().map(Tile::id).expect("a pane");
        let target = app.config_target().expect("a target");
        assert_ne!(editor, target, "two panes, two lifetimes");
        let panes = app.tree.pane_count();

        // Close the TARGET, from its own pane.
        assert!(app.focused_layer_mut().focus_leaf(target));
        app.handle_key(alt(KeyCode::Char('q')));
        let f = frame(&mut app, 120, 30);

        assert_eq!(app.tree.pane_count(), panes - 1, "the target went away");
        let mut ids = Vec::new();
        app.tree.leaf_ids(&mut ids);
        assert!(ids.contains(&editor), "and the editor's own pane did not");
        assert!(!f.trim().is_empty(), "the frame still draws:\n{f}");
    }

    /// **A config pane survives any terminal size.**
    ///
    /// It used to be a centred float, whose rect the console chose and could
    /// keep sane. In a PANE the rect is whatever the tiling gives it, which on
    /// a small terminal with several panes is a very few columns — and every
    /// widget has to survive that, because an operator resizing a terminal is
    /// not asking to be told it cannot be done.
    #[test]
    fn a_config_pane_does_not_panic_at_any_terminal_size() {
        for (w, h) in [(20, 6), (30, 8), (40, 10), (60, 14), (100, 30)] {
            let mut app = sample_app();
            app.slide_ms = 0;
            app.tree
                .add_widget(app.selected, super::super::tile::WidgetSpec::new("config"));
            app.tree
                .add_widget(app.selected, super::super::tile::WidgetSpec::new("health"));
            // Both the driven editor and the drawn-only pass, at each size.
            let _ = frame(&mut app, w, h);
            app.handle_key(alt(KeyCode::Char('c')));
            let _ = frame(&mut app, w, h);
        }
    }

    /// **Closing the editor's pane by any other route must not capture the
    /// console.**
    ///
    /// `$mod-q` closes the focused pane. If that pane is the config editor's,
    /// the editor's state outlives it — and a state that says "a config editor
    /// is open" while its pane is gone is an `Owner::Form` holding the keyboard
    /// with nothing on screen, which is the frozen console every owner test
    /// exists to prevent.
    #[test]
    fn closing_the_editors_pane_any_other_way_releases_the_keyboard() {
        let mut app = sample_app();
        app.slide_ms = 0;
        let _ = frame(&mut app, 120, 30);
        let before = app.tree.pane_count();

        app.handle_key(alt(KeyCode::Char('c')));
        assert!(app.focused_config().is_some(), "the editor is open");
        let _ = frame(&mut app, 120, 30);

        // Close it as a PANE, not as an editor — the route a widget has that an
        // overlay did not.
        app.handle_key(alt(KeyCode::Char('q')));
        let f = frame(&mut app, 120, 30);

        assert_eq!(app.tree.pane_count(), before, "the pane went away");
        assert!(
            app.configs.is_empty(),
            "and the editor state went with it, or it owns the keyboard forever: {:?}",
            app.configs.keys().collect::<Vec<_>>()
        );
        assert_eq!(
            app.input_owner(),
            Owner::None,
            "nothing is capturing the keyboard"
        );
        // The overlays still draw — the status bar is the cheapest proof the
        // render did not bail out early.
        assert!(!f.trim().is_empty(), "the frame is not blank:\n{f}");
    }

    /// **The scope stack: bare keys mean what the LEVEL says, and `$mod` means
    /// the same thing at every level.**
    ///
    /// The whole of `docs/planning/notes.md` in one test. `o` goes out, `i`
    /// comes back, `Esc` drops the selection, and bare `hjkl` moves the focus at
    /// PANE and the SELECTION at CONTAINER — while `$mod-h` moves the focus from
    /// either, which is what makes it the one motion that survives being inside
    /// a widget.
    #[test]
    fn levels_decide_what_a_bare_key_means() {
        // A tree with a real INTERMEDIATE container: the workspace holds a
        // Cols, and one of its children is a Rows of two panes. `sample_app`'s
        // pane sits directly in the workspace, which `focus_parent` treats as
        // the floor — so there would be nothing for `o` to select.
        let tree = workspace(Tile::split(
            SplitLayout::Cols,
            vec![
                Tile::split(
                    SplitLayout::Rows,
                    vec![Tile::leaf("health"), Tile::leaf("health")],
                ),
                Tile::leaf("health"),
            ],
        ));
        let mut app = App::new(tree);
        app.slide_ms = 0;
        let _ = frame(&mut app, 120, 30);
        assert_eq!(app.tree.pane_count(), 3, "three panes to move between");

        // PANE rests: nothing selected, bare `hjkl` move the focus.
        assert_eq!(app.level(), "pane");
        let first = app.focused_pane().map(Tile::id).expect("a pane");
        app.handle_key(key(KeyCode::Char('h'), false));
        let after_h = app.focused_pane().map(Tile::id).expect("a pane");
        app.handle_key(key(KeyCode::Char('l'), false));
        let after_l = app.focused_pane().map(Tile::id).expect("a pane");
        assert!(
            after_h != first || after_l != after_h,
            "bare hjkl moved the focus at PANE level"
        );

        // Into the NESTED container, so there is a parent to select that is not
        // the workspace — `focus_parent` treats the workspace as the floor.
        app.handle_key(key(KeyCode::Char('h'), false));
        assert_eq!(
            app.tree.focus_path().len(),
            3,
            "focus is inside the nested container"
        );

        // `o` goes OUT — a container is selected, so the level changes and the
        // same letters now mean something else.
        app.handle_key(key(KeyCode::Char('o'), false));
        assert!(app.selected.is_some(), "`o` selected the parent container");
        assert_eq!(app.level(), "container", "which changes the level");

        // `$mod-j` still moves the FOCUS from here — unchanged from today, and
        // the reason the modified form is not merely an alias for the bare one.
        // Down, because the nested container is Rows and there is a sibling
        // that way.
        let focused = app.focused_pane().map(Tile::id);
        app.handle_key(alt(KeyCode::Char('j')));
        assert_ne!(
            app.focused_pane().map(Tile::id),
            focused,
            "$mod-j reaches the focus through a level"
        );
        assert!(
            app.selected.is_some(),
            "and the selection is still up, so the level did not change"
        );

        // Esc drops the selection and lands back at PANE.
        app.handle_key(key(KeyCode::Esc, false));
        assert!(app.selected.is_none(), "Esc unselected");
        assert_eq!(app.level(), "pane", "and we are back where we rest");

        // `i` at PANE enters the WIDGET — when the pane has one. A `health`
        // pane draws its own rows and has no levels of its own, and it says so
        // rather than doing nothing silently: "`i` does nothing" and "there is
        // nothing to enter" are different facts and only one is a bug.
        app.handle_key(key(KeyCode::Char('i'), false));
        assert!(
            app.status().0.contains("no levels to enter"),
            "`i` reports why it cannot descend: {}",
            app.status().0
        );
        assert_eq!(app.level(), "pane", "and it stayed at rest");
    }

    /// **A feed pane draws through the GRID, so live data can be filtered.**
    ///
    /// `Grid` carries the cursor, filters, highlights, alerts, search and the
    /// column window, and it had NO production caller: feed panes rendered rows
    /// themselves, so none of that reached live data and the console was slowly
    /// re-growing the parts of it that were easiest to notice missing — a row
    /// cursor, column ops, an action menu.
    ///
    /// This is `console-plugins.md` §6 — "a subscription to a topic plus a view
    /// over the materialised table". The subscription is the topic; the grid is
    /// the view.
    #[test]
    fn a_feed_pane_is_a_view_over_its_topic_and_can_be_filtered() {
        use crate::node::schema::Schema;

        let mut app = App::new(Tile::split(
            SplitLayout::Tabbed,
            vec![Tile::split(SplitLayout::Cols, vec![Tile::leaf("table")]).named("w")],
        ));
        app.slide_ms = 0;
        let schema: Schema = serde_json::from_value(serde_json::json!({
            "measurement": "m",
            "tags": [{"id": "sym"}],
            "fields": [{"id": "px", "type": "decimal"}],
        }))
        .expect("a well-formed schema");
        {
            let mut bus = app.bus.lock().expect("the bus");
            bus.declare("gen", schema.clone()).expect("declared");
            for (sym, px) in [("AAA", "10"), ("BBB", "200"), ("CCC", "3000")] {
                let p = schema
                    .decode_point(&serde_json::json!({
                        "tags": {"sym": sym}, "fields": {"px": px}, "time": 1,
                    }))
                    .expect("a decodable point");
                bus.publish("gen", p).expect("landed");
            }
        }
        let pane = {
            let _ = frame(&mut app, 120, 20);
            app.focused_pane().map(Tile::id).expect("a pane")
        };

        let f = frame(&mut app, 120, 20);
        for sym in ["AAA", "BBB", "CCC"] {
            assert!(f.contains(sym), "{sym} is missing before filtering:\n{f}");
        }

        // A FILTER, in the pane's own config — the same key the config editor
        // writes, which is the point: one config surface for live data.
        app.set_leaf_config(
            pane,
            &serde_json::json!({ "filters": [{ "col": "px", "op": "gt", "value": 100 }] }),
        );
        let f = frame(&mut app, 120, 20);
        assert!(
            !f.contains("AAA"),
            "the filter did not reach the live feed — px 10 is not > 100:\n{f}"
        );
        assert!(
            f.contains("BBB") && f.contains("CCC"),
            "the filter removed rows it should have kept:\n{f}"
        );

        // AND THE CURSOR IS THE GRID'S, so it moves within what is visible.
        app.handle_key(key(KeyCode::Char('i'), false));
        app.handle_key(key(KeyCode::Char('G'), false));
        assert_eq!(
            app.row_cursor(pane),
            1,
            "`G` went past the filtered end — a cursor that does not know what \
             a filter hid selects rows nobody can see"
        );
    }

    /// **Per-pane state is pruned when its pane closes.**
    ///
    /// Pane ids come from a monotonic counter and are never reused, so a map
    /// keyed by one grows forever unless something removes the dead entries.
    /// `configs` had that rule; `pane_scroll`, `col_undo` and
    /// `grids` were added afterwards and did not — which is the shape of the
    /// mistake rather than any one of them being careless. In a process this
    /// codebase says runs for weeks, opening and closing panes is ordinary
    /// work.
    ///
    /// The assertion is on the WHOLE of the per-pane state rather than on the
    /// four names, so a fifth map added without a prune fails here rather than
    /// leaking quietly for a release.
    #[test]
    fn every_per_pane_map_is_pruned_when_its_pane_closes() {
        use crate::node::schema::Schema;

        let mut app = sample_app();
        app.slide_ms = 0;
        let schema: Schema = serde_json::from_value(serde_json::json!({
            "measurement": "m",
            "tags": [{"id": "k"}],
            "fields": [{"id": "v", "type": "integer"}],
        }))
        .expect("a well-formed schema");
        {
            let mut bus = app.bus.lock().expect("the bus");
            bus.declare("gen", schema.clone()).expect("declared");
            for k in ["a", "b"] {
                let p = schema
                    .decode_point(&serde_json::json!({
                        "tags": {"k": k}, "fields": {"v": 1}, "time": 1,
                    }))
                    .expect("a decodable point");
                bus.publish("gen", p).expect("landed");
            }
        }

        // Open a table pane, give every per-pane map a reason to hold an entry
        // for it, then close it — twenty times, which is a quiet afternoon.
        for _ in 0..20 {
            app.tree
                .add_widget(None, super::super::tile::WidgetSpec::new("table"));
            let _ = frame(&mut app, 120, 20);
            let pane = app.focused_pane().map(Tile::id).expect("the new pane");
            app.handle_key(key(KeyCode::Char('i'), false));
            app.handle_key(key(KeyCode::Char('j'), false)); // grids
            app.handle_key(key(KeyCode::Char('l'), false)); // the column mark
            app.handle_key(key(KeyCode::Char('d'), false));
            app.handle_key(key(KeyCode::Char('d'), false)); // col_undo
            app.pane_scroll.insert(pane, 3); // pane_scroll
            app.close_focused_pane();
            let _ = frame(&mut app, 120, 20);
        }

        let live = app.all_panes();
        for (what, keys) in [
            (
                "pane_scroll",
                app.pane_scroll.keys().copied().collect::<Vec<_>>(),
            ),
            ("grids", app.grids.keys().copied().collect()),
            ("col_undo", app.col_undo.keys().copied().collect()),
            ("configs", app.configs.keys().copied().collect()),
        ] {
            let dead: Vec<u64> = keys.into_iter().filter(|k| !live.contains(k)).collect();
            assert!(
                dead.is_empty(),
                "`{what}` still holds state for {} closed pane(s): {dead:?} — a map \
                 keyed by pane id must be pruned with the panes",
                dead.len()
            );
        }
    }

    /// **A direction key reaches a sibling TAB, as i3 does.**
    ///
    /// `notes.md` recorded this as an open question: `Orientation::Stack`
    /// matched no direction, so the ascent walked past every tabbed container
    /// and `g t` was the only way in — at any depth. The answer is i3's: a
    /// tabbed container's titles run across the top, so `h`/`l` walk them; a
    /// stacked container's run down the side, so `j`/`k` do.
    #[test]
    fn a_direction_key_reaches_a_sibling_tab() {
        use super::super::tile::WidgetSpec;

        // A workspace holding a TABBED container of two panes.
        let mut app = App::new(Tile::split(
            SplitLayout::Tabbed,
            vec![Tile::split(
                SplitLayout::Tabbed,
                vec![
                    Tile::leaf("health").named("one"),
                    Tile::leaf("perf").named("two"),
                ],
            )
            .named("ws")],
        ));
        app.slide_ms = 0;
        let _ = frame(&mut app, 120, 24);
        let first = app.focused_pane().map(Tile::id).expect("a pane");

        app.do_action("focus-right", None);
        let second = app.focused_pane().map(Tile::id).expect("a pane");
        assert_ne!(second, first, "`l` did not reach the next tab");

        app.do_action("focus-left", None);
        assert_eq!(
            app.focused_pane().map(Tile::id),
            Some(first),
            "and `h` did not come back"
        );

        // A STACKED container runs the other way: its titles are down the side.
        let mut app = App::new(Tile::split(
            SplitLayout::Tabbed,
            vec![Tile::split(
                SplitLayout::Stacked,
                vec![Tile::leaf("health"), Tile::leaf("perf")],
            )
            .named("ws")],
        ));
        app.slide_ms = 0;
        let _ = frame(&mut app, 120, 24);
        let top = app.focused_pane().map(Tile::id).expect("a pane");
        app.do_action("focus-right", None);
        assert_eq!(
            app.focused_pane().map(Tile::id),
            Some(top),
            "a stacked container is vertical: `l` is not its axis"
        );
        app.do_action("focus-down", None);
        assert_ne!(
            app.focused_pane().map(Tile::id),
            Some(top),
            "`j` did not reach the next entry of a stack"
        );
        let _ = WidgetSpec::new("table");
    }

    /// **A direction key never leaves the workspace it is in.**
    ///
    /// The ROOT container is `Tabbed` — its children are the workspaces — so
    /// the moment tabbed containers became navigable by direction, `l` from the
    /// rightmost pane of workspace 1 could walk into workspace 2. A focus key
    /// that silently changes workspace is not a focus key.
    ///
    /// Workspaces are reached by `$mod-1..9` and `$mod-Tab`, deliberately, and
    /// that is the whole reason the root is not a spatial container.
    #[test]
    fn a_direction_key_stays_inside_its_workspace() {
        let mut app = App::new(default_layout());
        app.slide_ms = 0;
        let _ = frame(&mut app, 120, 24);
        let ws = app.tree.focus_path().first().copied().expect("a workspace");

        // Walk right until it stops moving, then once more.
        for _ in 0..12 {
            app.do_action("focus-right", None);
        }
        assert_eq!(
            app.tree.focus_path().first().copied(),
            Some(ws),
            "focus-right walked out of the workspace it started in"
        );
        for _ in 0..12 {
            app.do_action("focus-down", None);
        }
        assert_eq!(
            app.tree.focus_path().first().copied(),
            Some(ws),
            "focus-down walked out of the workspace it started in"
        );
    }

    /// **`3j` moves three rows — counts come free from the trie.**
    ///
    /// The concrete payoff of making the widget's keys DATA. They were a
    /// `match` on the key code, and a `match` cannot count: the only reason the
    /// grid ever grew a separate half-page key was that `Ctrl-d` could be
    /// written where `10j` could not. Rebinding and non-stale help come from
    /// the same change.
    #[test]
    fn a_count_applies_to_a_widgets_own_keys() {
        use crate::node::schema::Schema;

        let mut app = App::new(Tile::split(
            SplitLayout::Tabbed,
            vec![Tile::split(SplitLayout::Cols, vec![Tile::leaf("table")]).named("w")],
        ));
        app.slide_ms = 0;
        let schema: Schema = serde_json::from_value(serde_json::json!({
            "measurement": "m",
            "tags": [{"id": "k"}],
            "fields": [{"id": "v", "type": "integer"}],
        }))
        .expect("a well-formed schema");
        {
            let mut bus = app.bus.lock().expect("the bus");
            bus.declare("gen", schema.clone()).expect("declared");
            for k in ["a", "b", "c", "d", "e", "f"] {
                let p = schema
                    .decode_point(&serde_json::json!({
                        "tags": {"k": k}, "fields": {"v": 1}, "time": 1,
                    }))
                    .expect("a decodable point");
                bus.publish("gen", p).expect("landed");
            }
        }
        let _ = frame(&mut app, 120, 20);
        let pane = app.focused_pane().map(Tile::id).expect("a pane");
        app.handle_key(key(KeyCode::Char('i'), false));

        app.handle_key(key(KeyCode::Char('3'), false));
        app.handle_key(key(KeyCode::Char('j'), false));
        assert_eq!(
            app.row_cursor(pane),
            3,
            "a count did not reach the widget's own key"
        );

        // And `G` / `g g` still work, which is what the count must not break.
        app.handle_key(key(KeyCode::Char('G'), false));
        assert_eq!(app.row_cursor(pane), 5, "G is the last row");
        app.handle_key(key(KeyCode::Char('g'), false));
        app.handle_key(key(KeyCode::Char('g'), false));
        assert_eq!(app.row_cursor(pane), 0, "`g g` is the first");

        // `g t` is inherited from `normal` and must still resolve INSIDE a
        // widget — a bare `g` bound here would have eaten its first key.
        assert_eq!(app.level(), "widget", "still inside");
    }

    /// **A bound pane says how to get into it, and stops once you are in.**
    ///
    /// PANE is a resting level, so bare keys move the FOCUS and not the cursor.
    /// That is the design and it is invisible: the first thing anyone does with
    /// a table full of rows is press `j`, watch the focus jump to the next
    /// pane, and conclude the grid does not scroll. It was reported the moment
    /// it was tried, which is as good a signal as a test.
    #[test]
    fn a_bound_pane_says_how_to_enter_it_until_you_have() {
        use crate::node::schema::Schema;

        let mut app = App::new(Tile::split(
            SplitLayout::Tabbed,
            vec![Tile::split(SplitLayout::Cols, vec![Tile::leaf("table")]).named("w")],
        ));
        app.slide_ms = 0;
        let schema: Schema = serde_json::from_value(serde_json::json!({
            "measurement": "m",
            "tags": [{"id": "k"}],
            "fields": [{"id": "v", "type": "integer"}],
        }))
        .expect("a well-formed schema");
        {
            let mut bus = app.bus.lock().expect("the bus");
            bus.declare("gen", schema.clone()).expect("declared");
            for k in ["a", "b"] {
                let p = schema
                    .decode_point(&serde_json::json!({
                        "tags": {"k": k}, "fields": {"v": 1}, "time": 1,
                    }))
                    .expect("a decodable point");
                bus.publish("gen", p).expect("landed");
            }
        }

        let f = frame(&mut app, 120, 20);
        let hint = crate::console::widget::feed::enter_hint();
        assert!(
            f.contains(&hint),
            "a focused pane full of rows does not say how to select one:\n{f}"
        );

        app.handle_key(key(KeyCode::Char('i'), false));
        let f = frame(&mut app, 120, 20);
        assert!(
            !f.contains(&hint),
            "the hint is still up after stepping in, answering a question \
             nobody is asking:\n{f}"
        );
    }

    /// **A frame drawn from INSIDE a widget must not deadlock the console.**
    ///
    /// `render` takes the bus lock once for the whole walk, and the status bar
    /// it draws afterwards asks the bus again — `focused_context` reads the row
    /// count to put the widget level on the breadcrumb. A `std::sync::Mutex` is
    /// not reentrant, so holding the guard across that hung the render thread
    /// against ITSELF: no output, no panic, no timeout. In a suite it looks like
    /// a hang; in the console it is a frozen terminal.
    ///
    /// A real hazard, not a hypothetical — it shipped the moment the breadcrumb
    /// grew its widget tail, and the whole suite stopped finishing. This draws a
    /// frame in exactly that state.
    #[test]
    fn drawing_while_inside_a_widget_does_not_deadlock() {
        use crate::node::schema::Schema;

        let mut app = App::new(Tile::split(
            SplitLayout::Tabbed,
            vec![Tile::split(SplitLayout::Cols, vec![Tile::leaf("table")]).named("w")],
        ));
        app.slide_ms = 0;
        let schema: Schema = serde_json::from_value(serde_json::json!({
            "measurement": "m",
            "tags": [{"id": "k"}],
            "fields": [{"id": "v", "type": "integer"}],
        }))
        .expect("a well-formed schema");
        {
            let mut bus = app.bus.lock().expect("the bus");
            bus.declare("gen", schema.clone()).expect("declared");
            let p = schema
                .decode_point(&serde_json::json!({
                    "tags": {"k": "a"}, "fields": {"v": 1}, "time": 1,
                }))
                .expect("a decodable point");
            bus.publish("gen", p).expect("landed");
        }
        let _ = frame(&mut app, 120, 20);
        app.handle_key(key(KeyCode::Char('i'), false));
        assert_eq!(app.level(), "widget", "the fixture is inside");

        // The frame that used to hang. Reaching the assertion IS the result.
        let f = frame(&mut app, 120, 20);
        assert!(
            f.contains("row 1/1"),
            "the breadcrumb's widget level is not on screen:\n{f}"
        );
        // And the bus is free afterwards, not left locked by the frame.
        assert!(
            app.bus.try_lock().is_ok(),
            "the render kept the bus lock after it was done with it"
        );
    }

    /// **The breadcrumb grows a widget-owned tail once you step in.**
    ///
    /// That tail is what makes the path answer "how many `Esc` presses are
    /// left". At PANE it ends at the leaf; one level deeper it does not, and
    /// the row cursor is the widget's own contribution — the console does not
    /// invent it.
    #[test]
    fn the_breadcrumb_gains_a_widget_level_when_you_enter_one() {
        use crate::node::schema::Schema;

        let mut app = App::new(Tile::split(
            SplitLayout::Tabbed,
            vec![Tile::split(SplitLayout::Cols, vec![Tile::leaf("table")]).named("w")],
        ));
        app.slide_ms = 0;
        let schema: Schema = serde_json::from_value(serde_json::json!({
            "measurement": "m",
            "tags": [{"id": "k"}],
            "fields": [{"id": "v", "type": "integer"}],
        }))
        .expect("a well-formed schema");
        {
            let mut bus = app.bus.lock().expect("the bus");
            bus.declare("gen", schema.clone()).expect("declared");
            for k in ["a", "b", "c"] {
                let p = schema
                    .decode_point(&serde_json::json!({
                        "tags": {"k": k}, "fields": {"v": 1}, "time": 1,
                    }))
                    .expect("a decodable point");
                bus.publish("gen", p).expect("landed");
            }
        }
        let _ = frame(&mut app, 140, 20);

        let at_rest = app.focused_context();
        assert!(
            !at_rest.contains("row "),
            "the path names a widget level while resting at PANE: {at_rest}"
        );

        app.handle_key(key(KeyCode::Char('i'), false));
        app.handle_key(key(KeyCode::Char('j'), false));
        let inside = app.focused_context();
        assert!(
            inside.contains("row 2/3"),
            "the path does not say where the cursor is: {inside}"
        );
        assert!(
            inside.starts_with(&at_rest),
            "the tail replaced the path instead of extending it: {inside}"
        );

        app.handle_key(key(KeyCode::Esc, false));
        assert_eq!(
            app.focused_context(),
            at_rest,
            "leaving the widget did not take its level off the path"
        );
    }

    /// **`i` enters a table's widget; inside it, bare keys are the widget's.**
    ///
    /// The one real behavioural change `notes.md` names — PANE as a resting
    /// level where the widget does NOT hold the keyboard. Before it, a focused
    /// table swallowed `h`/`j`/`k`/`l` and the PANE bindings that declare them
    /// as "focus left/down/up/right" never fired: the keymap said one thing and
    /// the console did another.
    #[test]
    fn bare_keys_belong_to_the_pane_until_i_hands_them_to_the_widget() {
        use crate::node::schema::Schema;

        let mut app = App::new(Tile::split(
            SplitLayout::Tabbed,
            vec![Tile::split(
                SplitLayout::Cols,
                vec![Tile::leaf("table"), Tile::leaf("table")],
            )
            .named("w")],
        ));
        app.slide_ms = 0;
        let schema: Schema = serde_json::from_value(serde_json::json!({
            "measurement": "m",
            "tags": [{"id": "k"}],
            "fields": [{"id": "v", "type": "integer"}],
        }))
        .expect("a well-formed schema");
        {
            let mut bus = app.bus.lock().expect("the bus");
            bus.declare("gen", schema.clone()).expect("declared");
            for k in ["a", "b", "c"] {
                let p = schema
                    .decode_point(&serde_json::json!({
                        "tags": {"k": k}, "fields": {"v": 1}, "time": 1,
                    }))
                    .expect("a decodable point");
                bus.publish("gen", p).expect("landed");
            }
        }
        let _ = frame(&mut app, 140, 20);
        let panes: Vec<u64> = app.leaf_hits.iter().map(|h| h.id).collect();
        let (a, b) = (panes[0], panes[1]);
        app.focused_layer_mut().focus_leaf(a);

        // AT PANE: `l` moves the FOCUS to the next pane, as the binding says.
        assert_eq!(app.level(), "pane");
        app.handle_key(key(KeyCode::Char('l'), false));
        assert_eq!(
            app.focused_pane().map(Tile::id),
            Some(b),
            "bare `l` at PANE must move the focus, which is what the keymap declares"
        );
        assert!(
            app.row_cursor(b) == 0 && app.row_cursor(a) == 0,
            "and must not have moved a row cursor instead"
        );

        // `i` steps IN. Now the same keys are the widget's.
        app.handle_key(key(KeyCode::Char('i'), false));
        assert_eq!(app.level(), "widget", "`i` descended");
        app.handle_key(key(KeyCode::Char('j'), false));
        assert_eq!(app.row_cursor(b), 1, "inside, `j` moves the row cursor");
        assert_eq!(
            app.focused_pane().map(Tile::id),
            Some(b),
            "and does NOT move the focus"
        );

        // `Esc` steps back out, ONE level.
        app.handle_key(key(KeyCode::Esc, false));
        assert_eq!(app.level(), "pane", "Esc left the widget");
        app.handle_key(key(KeyCode::Char('h'), false));
        assert_eq!(
            app.focused_pane().map(Tile::id),
            Some(a),
            "and bare keys are the console's again"
        );

        // Moving the focus LEAVES the widget on its own: a console still
        // driving a grid the operator navigated away from is the defect the
        // per-pane shape prevents.
        app.focused_layer_mut().focus_leaf(b);
        app.handle_key(key(KeyCode::Char('i'), false));
        assert_eq!(app.level(), "widget");
        app.handle_key(alt(KeyCode::Char('h')));
        let _ = frame(&mut app, 140, 20);
        assert_eq!(
            app.level(),
            "pane",
            "$mod-h moved the focus and left the widget"
        );
    }

    /// **The breadcrumb says how deep you are and which container is selected.**
    ///
    /// A mode letter was enough for three fixed levels. The stack has no fixed
    /// depth, so the operator needs a path — it is what makes `Esc` bounded
    /// rather than guesswork, and the only thing that says WHICH of several
    /// nested containers `o` and `i` are moving between.
    #[test]
    fn the_breadcrumb_shows_the_path_and_marks_the_selection() {
        let tree = workspace(Tile::split(
            SplitLayout::Cols,
            vec![
                Tile::split(
                    SplitLayout::Rows,
                    vec![Tile::leaf("health"), Tile::leaf("health")],
                ),
                Tile::leaf("health"),
            ],
        ));
        let mut app = App::new(tree);
        app.slide_ms = 0;
        let _ = frame(&mut app, 120, 30);
        app.handle_key(key(KeyCode::Char('h'), false));

        // Root to leaf, deepest last, and no brackets while nothing is selected.
        let at_pane = app.focused_context();
        assert!(
            at_pane.contains('›'),
            "the path has more than one step: {at_pane}"
        );
        assert!(
            at_pane.contains("rows"),
            "the nested container is named: {at_pane}"
        );
        assert!(
            !at_pane.contains('['),
            "nothing is selected at PANE level: {at_pane}"
        );

        // `o` selects a container — the path says WHICH one. It SKIPS the
        // pane's own container: with nothing selected the console already acts
        // on that one, so the first `o` widens beyond it. Here that is the
        // workspace, which is labelled by its number rather than its layout.
        app.handle_key(key(KeyCode::Char('o'), false));
        let at_container = app.focused_context();
        assert!(
            at_container.starts_with('['),
            "the mark is on the workspace, past the pane's own container: {at_container}"
        );
        assert!(
            !at_container.contains("[rows]"),
            "and not on the container the pane sits in: {at_container}"
        );
        assert!(
            at_container.contains("› rows › health"),
            "which is still on the path, just unmarked: {at_container}"
        );

        // And it is on screen, not merely computed.
        let f = frame(&mut app, 120, 30);
        assert!(f.contains("› rows › health"), "the bar draws it:\n{f}");
    }

    /// A level claims only the keys that mean something there; everything
    /// global still resolves through it.
    ///
    /// The inheritance rule, asserted directly — without it each level would
    /// need its own copy of the global table, which is the drift a single
    /// registry exists to prevent.
    #[test]
    fn every_level_inherits_the_global_chords() {
        let map = super::super::super::input::trie::Keymap::default();
        for level in ["pane", "container", "resize"] {
            let mut p = super::super::super::input::trie::Pending::default();
            let got = map.resolve_preview(level, &p, alt_chord(KeyCode::Char('f')));
            assert_eq!(got.as_deref(), Some("fullscreen"), "$mod-f reaches {level}");
            p.reset();
        }
        // And a level binding WINS over the inherited one for the same key.
        let p = super::super::super::input::trie::Pending::default();
        assert_eq!(
            map.resolve_preview("container", &p, bare_chord(KeyCode::Char('v')))
                .as_deref(),
            Some("layout-rows"),
            "bare `v` is the container's, not normal's"
        );
    }

    fn alt_chord(code: KeyCode) -> super::super::super::input::trie::Chord {
        super::super::super::input::trie::Chord {
            code,
            ctrl: false,
            alt: true,
        }
    }

    fn bare_chord(code: KeyCode) -> super::super::super::input::trie::Chord {
        super::super::super::input::trie::Chord {
            code,
            ctrl: false,
            alt: false,
        }
    }

    /// Put the console into the state that gives `owner` the keyboard.
    fn set_up_owner(app: &mut App, owner: Owner) {
        match owner {
            Owner::Help => app.help = true,
            Owner::Rename => {
                let id = app.focused_pane().map(Tile::id).expect("a pane");
                app.focus.open(Focus::Rename(super::super::render::Rename {
                    target: super::super::render::RenameTarget::Pane(id),
                    buf: "x".into(),
                }));
            }
            Owner::Palette => app.open_find(""),
            Owner::CommandLine => app.handle_key(key(KeyCode::Char(':'), false)),
            Owner::Picker => app.open_picker(Place::Add),
            // A config PANE, placed and focused — which is what gives the form
            // the keyboard now that state is per-pane. It used to fill a slot,
            // and a slot could be filled without any config pane existing at
            // all: the fixture put the console into a state production could
            // not reach, and every owner test that leaned on it was asserting
            // about a shape that only the fixture built.
            Owner::Form => app.do_action("config", None),
            Owner::Dropdown => {
                app.do_action("config", None);
                let id = app.focused_pane().map(Tile::id).expect("the editor's pane");
                let c = app.configs.get_mut(&id).expect("the editor's own state");
                c.picker.open = true;
                c.picker.options = vec!["gen".into()];
            }
            // A table pane with a feed, a row under the cursor and an offer on
            // it — the same fixture the drawn-owner sweep uses, so the two
            // cannot disagree about what "a menu is open" means.
            Owner::RowMenu | Owner::RowForm => {
                open_row_menu_fixture(app, owner == Owner::RowForm);
            }
            Owner::TopicPick => open_topic_pick_fixture(app),
            // Nobody owns it — nothing to set up.
            Owner::None => {}
        }
    }

    /// A published label, pressed at the app as a real key event.
    fn as_event(c: Chord) -> KeyEvent {
        let mut modifiers = KeyModifiers::NONE;
        if c.ctrl {
            modifiers |= KeyModifiers::CONTROL;
        }
        if c.alt {
            modifiers |= KeyModifiers::ALT;
        }
        KeyEvent {
            code: c.code,
            modifiers,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        }
    }

    /// Labels that are genuinely NOT a keystroke, and why.
    ///
    /// The opt-out is a NAMED LIST, not a `continue` in the parser: a class
    /// test that silently skips what it cannot read is a class test that has
    /// stopped testing, and this one exists precisely because the tests it
    /// replaces had stopped testing. Anything unreadable that is not written
    /// down here fails.
    const NOT_A_KEYSTROKE: &[(&str, &str)] = &[
        // `:` opens the command line and `w` is then typed INTO it, so this is
        // two surfaces and neither of them is the config editor. The command
        // itself is covered by `input::command` (`write`, alias `w`).
        (":w", "a command line, not a key the editor handles"),
    ];

    /// Every key a handler answers to, as chords — the sweep the reverse class
    /// test presses.
    ///
    /// Deliberately everything a terminal can send and not a hand-written list
    /// of "the interesting ones": the whole point is to find the binding nobody
    /// remembered to write down, and a list written by the same person who
    /// forgot it would forget it again.
    fn every_pressable_chord() -> Vec<Chord> {
        let mut out = Vec::new();
        for c in ' '..='~' {
            out.push(Chord {
                code: KeyCode::Char(c),
                ctrl: false,
                alt: false,
            });
            if c.is_ascii_alphabetic() {
                out.push(Chord {
                    code: KeyCode::Char(c.to_ascii_lowercase()),
                    ctrl: true,
                    alt: false,
                });
                // The MODIFIED spellings matter most of all: the mod key is the
                // window layer's, so a widget that answers `Alt-j` has taken
                // "focus down" away from the operator. Leaving these out of the
                // sweep is what let the handler swallow them unnoticed.
                out.push(Chord {
                    code: KeyCode::Char(c.to_ascii_lowercase()),
                    ctrl: false,
                    alt: true,
                });
                out.push(Chord {
                    code: KeyCode::Char(c.to_ascii_uppercase()),
                    ctrl: false,
                    alt: true,
                });
            }
        }
        for code in [
            KeyCode::Left,
            KeyCode::Right,
            KeyCode::Up,
            KeyCode::Down,
            KeyCode::PageUp,
            KeyCode::PageDown,
            KeyCode::Home,
            KeyCode::End,
            KeyCode::Enter,
            KeyCode::Esc,
            KeyCode::Tab,
            KeyCode::BackTab,
            KeyCode::Backspace,
            KeyCode::Delete,
            KeyCode::Insert,
        ] {
            out.push(Chord {
                code,
                ctrl: false,
                alt: false,
            });
            out.push(Chord {
                code,
                ctrl: false,
                alt: true,
            });
            out.push(Chord {
                code,
                ctrl: true,
                alt: false,
            });
        }
        for n in 1..=12 {
            out.push(Chord {
                code: KeyCode::F(n),
                ctrl: false,
                alt: false,
            });
        }
        out
    }

    /// Parse a whole published table up front, so an unreadable label fails
    /// LOUDLY rather than leaving the surface half-pressed.
    fn chords_of(
        surface: &str,
        table: super::super::super::input::keys::KeyTable,
    ) -> Vec<(&'static str, Vec<Chord>)> {
        use super::super::super::input::keys::parse_label;
        table
            .iter()
            .filter_map(|(label, what)| match parse_label(label) {
                Ok(cs) => Some((*label, cs)),
                Err(why) => {
                    let opted = NOT_A_KEYSTROKE
                        .iter()
                        .find(|(opted, _)| opted == label)
                        .map(|(_, reason)| *reason)
                        .unwrap_or_else(|| {
                            panic!(
                                "{surface} publishes `{label}` ({what}) and this test \
                                 cannot press it: {why}. Either spell it the way the \
                                 other tables do, or — if it genuinely is not a \
                                 keystroke — add it to NOT_A_KEYSTROKE with the \
                                 reason. Do NOT let it be skipped: an unpressed entry \
                                 is an unchecked promise."
                            )
                        });
                    assert!(
                        !opted.trim().is_empty(),
                        "`{label}` opts out of being pressed and says why in no words \
                         at all — an unexplained opt-out is how this test dies"
                    );
                    None
                }
            })
            .collect()
    }

    /// A grid with something in it, and the columns that describe it.
    #[allow(clippy::type_complexity)]
    fn grid_fixture() -> (
        Vec<super::super::super::widget::grid::Column>,
        Vec<super::super::super::widget::grid::GridRow>,
    ) {
        use super::super::super::widget::grid::{Column, GridCell, GridRow};
        let columns = ["a", "b"]
            .iter()
            .map(|k| Column {
                key: (*k).into(),
                title: (*k).into(),
                align: super::super::super::paint::row::Align::Left,
            })
            .collect();
        let rows = ["r1", "r2", "r3"]
            .iter()
            .map(|k| GridRow {
                key: (*k).into(),
                cells: vec![GridCell::text(*k), GridCell::text("x")],
            })
            .collect();
        (columns, rows)
    }

    /// **THE class test: a widget may not publish a key it does not handle.**
    ///
    /// A key surface has a list an operator READS and a `match` that ANSWERS,
    /// and written as prose they drift silently — the operator presses the key
    /// the console told them to press and nothing happens. It had happened
    /// three times: the grid's help page offered `i` to configure a pane when
    /// the handler had bound `e`; the config editor's KEYMAP tab still listed
    /// `F5`, `e`, `^E`, `E`, `+ -` and a `D` tab long after the query box and
    /// the `D` tab were deleted; and its status row named seven more that
    /// nothing had handled in as long.
    ///
    /// Each of those had a test named for the invariant. Each compared the
    /// list's TEXT to some other text, which a lie satisfies as well as the
    /// truth. So this one PRESSES the keys: every entry of every published
    /// `KeyTable` is parsed back into the events it names and fed to that
    /// surface's handler, which must say it consumed it.
    ///
    /// **Adding a key surface means adding it here.** Publish a `KeyTable`,
    /// render the help from it, give the handler a consumed/not-consumed
    /// return, and extend this test.
    #[test]
    fn every_published_key_is_one_its_handler_consumes() {
        use super::super::super::widget::grid::{self, Grid, GridEvent};

        // Its keys span the widget's MODES — `y` yanks only in visual, `/`
        // searches only in normal — so a key counts as handled when one of the
        // modes an operator can be in answers it. Normal is primed with `j`,
        // which puts a mark on a row: `Esc` clears the mark, and clearing
        // nothing is deliberately NOT consumed (it falls through to close an
        // overlay instead).
        let (columns, rows) = grid_fixture();
        for (label, chords) in chords_of("the grid's help_keys()", grid::help_keys()) {
            for c in chords {
                // Each key gets a FRESH grid per mode — a key that only works
                // after another key has run is a key with a hidden prerequisite,
                // and this test would hide it too.
                let answered = ['j', 'v'].iter().any(|prime| {
                    let mut g = Grid::from_config(&std::collections::BTreeMap::new());
                    g.handle_key(
                        Chord {
                            code: KeyCode::Char(*prime),
                            ctrl: false,
                            alt: false,
                        },
                        &columns,
                        &rows,
                    );
                    g.handle_key(c, &columns, &rows) != GridEvent::Ignored
                });
                assert!(
                    answered,
                    "the grid's help page publishes `{label}`, and pressing \
                     {} does nothing in any of its modes — the page names a key \
                     the handler never bound",
                    c.display()
                );
            }
        }

        // ---- THE PANE CONFIG EDITOR -----------------------------------
        //
        // Both of its published tables: the KEYMAP tab's full list, and the
        // per-tab status row. Each key is pressed at a FRESHLY opened editor on
        // the tab whose row named it, because `Esc` closes the editor and a
        // shared one would leave every later key pressed at nothing.
        use super::super::super::input::keys::KeyTable;
        use super::super::super::widget::config::{self, Tab};
        let mut tables: Vec<(String, Tab, KeyTable)> = vec![(
            "the config editor's KEYMAP tab".into(),
            Tab::Source,
            config::KEYMAP,
        )];
        for tab in Tab::ALL {
            tables.push((
                format!("the config editor's {} status row", tab.as_str()),
                tab,
                config::tab_keys(tab),
            ));
        }
        for (surface, tab, table) in tables {
            for (label, chords) in chords_of(&surface, table) {
                for c in chords {
                    let mut app = sample_app();
                    set_up_owner(&mut app, Owner::Form);
                    let pane = app.focused_pane().map(Tile::id).expect("the editor's pane");
                    app.configs.get_mut(&pane).expect("editor state").tab = tab;
                    assert!(
                        app.form_key(&as_event(c)),
                        "{surface} publishes `{label}`, and the editor's handler \
                         does not consume {} on the {} tab — the list names a key \
                         that does nothing",
                        c.display(),
                        tab.as_str()
                    );
                }
            }
        }

        // ---- THE TABLE PANE -------------------------------------------
        //
        // The third key surface, and the one that had no published table at
        // all: its keys lived only in the `match` inside `App::table_key`, so
        // nothing could render a hint from them. The pane that most needed to
        // say "press this to attach a feed" therefore said `set \`topic\` to
        // one of these` — a config-file instruction for a gesture that has
        // worked since the picker was built.
        //
        // Resolved through the TRIE, in the widget's own mode — which is where
        // these keys live now. They used to be a `match` and this test used to
        // call it directly; the assertion is the same one and it is now
        // stronger, because it goes through the thing that actually decides
        // what a key does rather than a function that happened to agree.
        let app = sample_app();
        for (label, chords) in chords_of("the table pane", super::super::super::widget::feed::KEYS)
        {
            let mut pending = super::super::super::input::trie::Pending::default();
            let mut last = super::super::super::input::trie::Resolve::None;
            for c in &chords {
                last = app.keymap.resolve("widget", &mut pending, *c);
                assert!(
                    !matches!(last, super::super::super::input::trie::Resolve::None),
                    "the table publishes `{label}`, and {} resolves to nothing \
                     in mode `widget` — a published key nothing binds",
                    c.display()
                );
            }
            assert!(
                matches!(
                    last,
                    super::super::super::input::trie::Resolve::Action { .. }
                ),
                "`{label}` never completes: it leaves the trie waiting for a key \
                 the table does not publish"
            );
        }
    }

    /// **A pane not drawing a feed says how to attach one, and it works.**
    ///
    /// The end-to-end shape of the thing an operator came here to do: services
    /// are running, and a pane has to be pointed at one. Every piece of that
    /// worked already — the picker, the write, the redraw — and the pane said
    /// `set \`topic\` to one of these`, which is an instruction to go and edit a
    /// file. The gesture was two presses and nothing on screen mentioned it.
    ///
    /// Asserted as one chain rather than three tests, because what failed was
    /// never a step: it was that the steps existed and the screen did not join
    /// them up. The hint is read off the SCREEN and the key is taken from
    /// `feed::KEYS`, so this cannot pass on a pane that offers one key and
    /// answers another.
    #[test]
    fn a_pane_says_how_to_attach_a_feed_and_that_key_attaches_it() {
        use crate::node::schema::Schema;
        let mut app = App::new(workspace(Tile::split(
            SplitLayout::Cols,
            vec![Tile::leaf("table")],
        )));
        app.slide_ms = 0;

        // TWO feeds, so the console declines to guess and has to ask.
        {
            let mut bus = app.bus.lock().expect("the bus");
            for node in ["gen", "news"] {
                let schema: Schema = serde_json::from_value(serde_json::json!({
                    "measurement": "m",
                    "tags": [{"id": "k"}],
                    "fields": [{"id": "v", "type": "integer"}],
                }))
                .expect("a well-formed schema");
                bus.declare(node, schema.clone()).expect("declared");
                let p = schema
                    .decode_point(&serde_json::json!({
                        "tags": {"k": node}, "fields": {"v": 1}, "time": 1,
                    }))
                    .expect("a decodable point");
                bus.publish(node, p).expect("landed");
            }
        }

        let f = frame(&mut app, 100, 20);
        assert!(
            f.contains("several feeds are running"),
            "the pane must say it is declining to guess:\n{f}"
        );
        let hint = super::super::super::widget::feed::attach_hint();
        assert!(
            f.contains(&hint),
            "the pane lists the feeds and never says how to pick one — it drew \
             no `{hint}`:\n{f}"
        );
        assert!(
            !f.contains("set `topic`"),
            "and does not send the operator to a config file for something a \
             key does:\n{f}"
        );

        // The key the hint names — taken from the published table, not typed
        // here, so the two cannot drift.
        let (label, _) = super::super::super::widget::feed::KEYS
            .iter()
            .find(|(_, what)| what.starts_with("act on"))
            .expect("the table publishes the row key");
        let chords =
            super::super::super::input::keys::parse_label(label).expect("a pressable label");
        for c in chords {
            app.handle_key(as_event(c));
        }
        assert!(
            app.topic_pick.is_some(),
            "the key the pane advertises did not open the picker"
        );

        app.handle_key(key(KeyCode::Enter, false));
        let f = frame(&mut app, 100, 20);
        assert!(
            f.contains("gen.m") && !f.contains("several feeds"),
            "choosing a feed did not bind the pane to it:\n{f}"
        );
    }

    /// **A pane whose topic went away can be re-pointed from the pane.**
    ///
    /// It could not. `open_topic_pick` opened only from `Ambiguous`, so a stored
    /// `topic` naming a node that is no longer running — renamed, disabled, or
    /// mistyped — drew "no such topic" and answered nothing at all. The one
    /// state where an operator most needs to re-point a pane was the only state
    /// with no way to, and the config editor was the way back.
    #[test]
    fn a_pane_whose_topic_is_gone_can_still_be_re_pointed() {
        let mut app = bound_table_pane();
        let pane = app.focused_pane().map(Tile::id).expect("a pane");
        app.set_leaf_config(pane, &serde_json::json!({ "topic": "gen.gone" }));

        let f = frame(&mut app, 100, 20);
        assert!(
            f.contains("no such topic"),
            "the pane owes the operator the reason:\n{f}"
        );
        assert!(
            f.contains(&super::super::super::widget::feed::attach_hint()),
            "and the way out, because a feed IS running:\n{f}"
        );

        app.handle_key(key(KeyCode::Enter, false));
        assert!(
            app.topic_pick.is_some(),
            "a pane pointed at a topic that is gone must still offer the ones \
             that are there"
        );
    }

    /// **Nothing the console DRAWS may name a chord that does nothing.**
    ///
    /// The other direction of the same class, and the one the published-table
    /// test cannot reach: a `KeyTable` is checked because a surface chose to
    /// publish it, and every hint that went stale did so by being a string
    /// literal that no table knew about. Three were live at once —
    ///
    /// * the opening status line, first thing on every session's first frame,
    ///   advertising `Ctrl-w n add` for as long as the window leader had been
    ///   single Alt chords;
    /// * the query box, on the tab an operator opens to attach a source, saying
    ///   `press e to write one, F5 to run it` after the query editor was
    ///   deleted;
    /// * `--help`, which had the same rot and got the FIRST version of this
    ///   test (`the_help_text_only_advertises_real_bindings`, in `main.rs`).
    ///
    /// That test read one string. This one reads the SCREEN, in the states an
    /// operator actually sees, so a hint cannot escape it by being drawn from
    /// somewhere nobody thought to check.
    ///
    /// Chord-SHAPED tokens only — `C-r`, `A-d`, `F5`, and the `Ctrl-`/`alt-`
    /// spellings that are how the rot arrived. Bare-letter hints (`Enter to
    /// choose one`) are the published tables' job, above: a bare letter cannot
    /// be told from an ordinary word, and guessing would make this test
    /// unmaintainable rather than strict.
    #[test]
    fn no_drawn_hint_names_a_key_that_does_nothing() {
        // Reserved keys, answered in code rather than through the keymap. Both
        // are refused by `parse_binding` on purpose, so they can never appear
        // in a binding and would otherwise fail every frame that mentions them.
        const RESERVED: &[&str] = &["Esc", "esc"];

        /// A state worth looking at: what to call it, and how to reach it.
        type State = (&'static str, fn() -> App);

        let states: Vec<State> = vec![
            ("the opening frame", sample_app),
            ("a bound table pane", bound_table_pane),
            ("a table pane with nothing running", || {
                App::new(workspace(Tile::split(
                    SplitLayout::Cols,
                    vec![Tile::leaf("table")],
                )))
            }),
            ("a table pane whose topic is gone", || {
                let mut app = bound_table_pane();
                let pane = app.focused_pane().map(Tile::id).expect("a pane");
                app.set_leaf_config(pane, &serde_json::json!({ "topic": "nope.gone" }));
                app
            }),
            ("the config editor", || {
                let mut app = bound_table_pane();
                app.do_action("config", None);
                app
            }),
            ("the help page", || {
                let mut app = sample_app();
                app.help = true;
                app
            }),
        ];

        let modes = ["normal", "pane", "container", "resize"];
        let mut checked = 0;
        for (what, build) in states {
            let mut app = build();
            let text = frame(&mut app, 120, 30);
            for tok in text.split_whitespace() {
                let tok = tok.trim_matches(|c: char| matches!(c, '·' | ',' | '(' | ')' | '`'));
                let shaped = tok.len() >= 2
                    && (tok.starts_with("C-")
                        || tok.starts_with("A-")
                        || tok.starts_with("Ctrl-")
                        || tok.starts_with("alt-")
                        || (tok.starts_with('F') && tok[1..].chars().all(|c| c.is_ascii_digit())));
                if !shaped || RESERVED.contains(&tok) {
                    continue;
                }
                // Spelled the way the console displays chords (`C-r`), which
                // `Chord::parse` reads as `ctrl-r` — the same normalisation the
                // keybinding file gets.
                let spelling = tok.replace("C-", "ctrl-").replace("A-", "alt-");
                let Some(chord) = Chord::parse(&spelling) else {
                    panic!(
                        "{what} draws `{tok}`, which is not even a parseable chord — \
                         an operator reading it has been told to press nothing"
                    );
                };
                let bound = modes.iter().any(|m| {
                    app.keymap
                        .resolve_preview(m, &Pending::default(), chord)
                        .is_some()
                });
                assert!(
                    bound,
                    "{what} draws `{tok}`, and no binding in any mode answers it. \
                     A hint is a promise; render it from the keymap \
                     (`Keymap::key_for`) or from the surface's `KeyTable`, never \
                     as a literal.\n{text}"
                );
                checked += 1;
            }
        }
        assert!(
            checked >= 4,
            "only {checked} chord-shaped hints were found on screen — either the \
             console stopped naming keys, or the states above stopped drawing \
             the ones they were chosen for, and this test has gone inert"
        );
    }

    /// A focused `table` pane, bound to one live topic with two rows.
    ///
    /// The state every table-pane key needs to be pressed in. Published
    /// directly onto the bus rather than through a subprocess, so what is being
    /// tested is the console and not whether python is installed — that the
    /// real scripts agree with this shape is `node::manager`'s to prove.
    fn bound_table_pane() -> App {
        use crate::node::schema::Schema;
        let mut app = App::new(Tile::split(
            SplitLayout::Tabbed,
            vec![Tile::split(SplitLayout::Cols, vec![Tile::leaf("table")]).named("w")],
        ));
        app.slide_ms = 0;
        let schema: Schema = serde_json::from_value(serde_json::json!({
            "measurement": "market",
            "tags": [{"id": "symbol"}],
            "fields": [
                {"id": "px", "type": "decimal"},
                {"id": "venue", "type": "text"},
            ],
        }))
        .expect("a well-formed schema");
        let mut bus = app.bus.lock().expect("the bus");
        bus.declare("gen", schema.clone()).expect("declared");
        for (sym, px) in [("AAPL", "184.90"), ("MSFT", "412.05")] {
            let p = schema
                .decode_point(&serde_json::json!({
                    "tags": {"symbol": sym},
                    "fields": {"px": px, "venue": "XNAS"},
                    "time": 1,
                }))
                .expect("a decodable point");
            bus.publish("gen", p).expect("landed");
        }
        drop(bus);
        app
    }

    /// **The class test, run backwards: a handler may not answer a key its
    /// surface never published.**
    ///
    /// The forwards test catches a list that promises too much. This catches a
    /// list that promises too little, which is the same drift and just as
    /// silent — the operator never learns the key exists. It was already true
    /// twice over: the grid answered `PgUp`/`PgDn`/`Home`/`End` while its help
    /// page named only the vim spellings, so the operator those keys exist for
    /// — the one who has not learned vim — was the one not told about them; and
    /// the config editor answered `d` and its KEYMAP tab did not say so. Both
    /// also answered every MODIFIED spelling of their own letters, so a focused
    /// pane took `Alt-j`, `Alt-d` and `Alt-e` away from the window layer.
    ///
    /// The grid is swept in NORMAL and VISUAL, the two modes `help_keys`
    /// documents. Its EDIT mode is a separate surface with its own list and is
    /// not covered here.
    #[test]
    fn every_key_a_handler_consumes_is_one_its_surface_published() {
        use super::super::super::input::keys::{parse_label, KeyTable};
        use super::super::super::widget::grid::{self, Grid, GridEvent};

        // Every chord the table names, expanded — the set a consumed key has
        // to be in.
        fn published(table: KeyTable) -> Vec<Chord> {
            table
                .iter()
                .filter_map(|(label, _)| parse_label(label).ok())
                .flatten()
                .collect()
        }

        let (columns, rows) = grid_fixture();
        let grid_published = published(grid::help_keys());
        for (mode, prime) in [("normal", 'j'), ("visual", 'v')] {
            for c in every_pressable_chord() {
                let mut g = Grid::from_config(&std::collections::BTreeMap::new());
                g.handle_key(
                    Chord {
                        code: KeyCode::Char(prime),
                        ctrl: false,
                        alt: false,
                    },
                    &columns,
                    &rows,
                );
                if g.handle_key(c, &columns, &rows) == GridEvent::Ignored {
                    continue;
                }
                assert!(
                    grid_published.contains(&c),
                    "the grid answers {} in {mode} mode and its help page never \
                     says so — a binding an operator can only find by accident",
                    c.display()
                );
            }
        }

        // ---- THE PANE CONFIG EDITOR -----------------------------------
        use super::super::super::widget::config::{Tab, KEYMAP};
        let form_published = published(KEYMAP);
        for tab in Tab::ALL {
            for c in every_pressable_chord() {
                let mut app = sample_app();
                set_up_owner(&mut app, Owner::Form);
                let pane = app.focused_pane().map(Tile::id).expect("the editor's pane");
                app.configs.get_mut(&pane).expect("editor state").tab = tab;
                if !app.form_key(&as_event(c)) {
                    continue;
                }
                assert!(
                    form_published.contains(&c),
                    "the config editor answers {} on the {} tab and its KEYMAP \
                     tab never says so",
                    c.display(),
                    tab.as_str()
                );
            }
        }
    }

    /// The status row and the KEYMAP tab are two views of ONE list.
    ///
    /// Checked over the TABLES, not over the rendered strings. The test this
    /// sits beside looked for each key as a SUBSTRING of the KEYMAP text, so
    /// `f` was "satisfied" by the `f` in "often" and `a` by the `a` in "a tab"
    /// — it passed while the row named seven keys the KEYMAP tab did not list
    /// and no handler answered.
    #[test]
    fn the_status_line_names_only_keys_the_keymap_tab_lists() {
        use super::super::super::widget::config::{tab_keys, Tab, KEYMAP};
        for tab in Tab::ALL {
            for (label, what) in tab_keys(tab) {
                assert!(
                    KEYMAP.iter().any(|(k, _)| k == label),
                    "the {} status row offers `{label}` ({what}) and the KEYMAP \
                     tab does not list it — the two places that document this \
                     editor disagree",
                    tab.as_str()
                );
            }
        }
    }

    /// Nothing assigns the status field directly — every write goes through
    /// `say` or `note`.
    ///
    /// A class test over the SOURCE, because Rust cannot help here: privacy is
    /// per-module and all ninety-five writers live in this module, so a private
    /// field is still assignable from every one of them. Renaming it to `line`
    /// is what made the compiler find them once; this is what keeps them found.
    #[test]
    fn nothing_writes_the_status_line_except_say_and_note() {
        let source = include_str!("tiling.rs");
        // PRODUCTION code only — everything above `mod tests`. Scanning the
        // whole file would match this test's own needles, and a class test that
        // has to allow for itself is one nobody trusts the count of.
        // Split on the TEST MODULE, not on the first `#[cfg(test)]` — there are
        // several of those on helpers well inside production code, and cutting
        // at the first one would silently stop scanning two thirds of the file.
        let prod = source
            .split_once("\n#[cfg(test)]\nmod tests {")
            .map_or(source, |(before, _)| before);
        assert!(
            prod.len() < source.len() && prod.contains("fn say"),
            "the split found the test module and kept the production code"
        );
        let offenders: Vec<(usize, &str)> = prod
            .lines()
            .enumerate()
            .filter(|(_, l)| {
                let l = l.trim_start();
                // `mem::replace` is `say`/`note` swapping the slot — that IS the
                // funnel, not a bypass of it.
                (l.starts_with("self.line = ") || l.starts_with("app.line = "))
                    && !l.contains("mem::replace")
            })
            .map(|(i, l)| (i + 1, l.trim()))
            .collect();
        assert!(
            offenders.is_empty(),
            "the status line is written outside `say`/`note`: {offenders:?}"
        );
    }

    /// The startup burst leaves the WORST problem on the line and the rest on
    /// the board.
    ///
    /// Regression: startup calls `report_config_problems` for seven files in
    /// sequence, each overwriting the last, then writes the seeded-files note,
    /// the layout note and the read-only warning over that — all before the
    /// first draw. Whichever happened to be last is what the operator saw, and
    /// the other six were gone.
    #[test]
    fn the_startup_burst_keeps_the_worst_problem_and_boards_the_rest() {
        let mut app = sample_app();
        app.slide_ms = 0;
        // The shape of startup: several notes, no draw between any of them.
        app.note("sources.toml: bad `every` on `prices`", Severity::Warn);
        app.note(
            "keybindings.toml: 'ctl-w q' is not a key sequence",
            Severity::Warn,
        );
        app.note("theme.toml: unreadable — defaults in use", Severity::Error);
        app.note(
            "wrote 3 default config file(s) to /etc/quant/console",
            Severity::Info,
        );
        app.note("layout read-only — another console owns it", Severity::Warn);

        assert!(
            app.status().0.contains("theme.toml"),
            "the worst survives to the first draw, not the last written: {}",
            app.status().0
        );
        app.heartbeat();
        let board = app
            .health
            .get("status:overwritten")
            .map(|(h, _)| format!("{h:?}"))
            .unwrap_or_default();
        for lost in ["sources.toml", "keybindings.toml", "read-only"] {
            assert!(board.contains(lost), "{lost} is recoverable: {board}");
        }
        // The `Info` one is not a loss worth keeping.
        assert!(!board.contains("wrote 3"), "{board}");
    }

    /// The status line is ONE slot, and a message that loses it is no longer
    /// destroyed.
    ///
    /// Regression: about ninety-five writers assigned the field directly and
    /// none asked whether anything had already been said. Two messages between
    /// draws meant one gone with no trace — the run loop reported a route
    /// failure as `Error` and then wrote `reconnecting…` as `Warn` over it in
    /// the same iteration, and the failure is deduplicated inside the fetcher,
    /// so it was never said again until that route succeeded. The operator got a
    /// spinner and no reason for it. Startup overwrote the slot seven times
    /// before the first draw.
    #[test]
    fn a_message_that_loses_the_status_line_is_buried_rather_than_destroyed() {
        use super::super::super::paint::row::Health;
        // Through the heartbeat, which is how the board is actually filled.
        let board = |app: &mut App| -> Option<String> {
            app.heartbeat();
            app.health.get("status:overwritten").map(|(h, _)| match h {
                Health::Ok => String::new(),
                Health::Degraded(m) | Health::Down(m) => m.clone(),
            })
        };

        // BACKGROUND progress yields to a louder message nobody has read yet.
        // This is the run loop's exact sequence.
        let mut app = sample_app();
        app.slide_ms = 0;
        app.say("401 on /bots — check the token", Severity::Error);
        app.note("reconnecting…", Severity::Warn);
        assert!(
            app.status().0.contains("401"),
            "the diagnosis survived: {}",
            app.status().0
        );
        // And the note it displaced is still recoverable.
        assert!(
            board(&mut app).is_some_and(|m| m.contains("reconnecting")),
            "the yielded note is on the board"
        );

        // Once it has been DRAWN the contest is over, so the quiet
        // `reconnected` can clear the louder banner it replaces — a banner that
        // outlives its condition is its own bug.
        let mut app = sample_app();
        app.slide_ms = 0;
        app.note("reconnecting…", Severity::Warn);
        let _ = frame(&mut app, 100, 20);
        app.note("reconnected", Severity::Ok);
        assert_eq!(app.status().0, "reconnected");

        // An ANSWER to the operator always wins — they pressed a key and are
        // waiting for the response to it — but what it displaces is kept.
        let mut app = sample_app();
        app.slide_ms = 0;
        app.say("cannot write the layout", Severity::Error);
        app.say("saved", Severity::Ok);
        assert_eq!(app.status().0, "saved", "the latest answer shows");
        assert!(
            board(&mut app).is_some_and(|m| m.contains("cannot write the layout")),
            "and the error it covered is on the board"
        );

        // A message the operator DID see is not buried when it is replaced.
        let mut app = sample_app();
        app.slide_ms = 0;
        app.say("cannot write the layout", Severity::Error);
        let _ = frame(&mut app, 100, 20);
        app.say("saved", Severity::Ok);
        assert!(
            board(&mut app).is_none(),
            "nothing was lost, so nothing is kept"
        );

        // An overwritten `Ok` is not a loss worth keeping, and the list is
        // bounded and deduplicated — a loop reporting the same failure every
        // tick must not fill the board with one sentence.
        let mut app = sample_app();
        app.slide_ms = 0;
        for _ in 0..200 {
            app.say("busy", Severity::Ok);
            app.say("disk full", Severity::Error);
        }
        let said = board(&mut app).expect("something was buried");
        assert!(!said.contains("busy"), "an Ok is not a loss: {said}");
        assert_eq!(said.matches("disk full").count(), 1, "deduplicated: {said}");
        assert!(app.buried.len() <= 20, "bounded: {}", app.buried.len());
    }

    /// `A-s`/`A-v` set the container's LAYOUT and add nothing; `A-d` adds.
    ///
    /// They used to split AND place through the picker, so you could not have the
    /// first without the second — arranging what is already there and putting
    /// something new there are two acts.
    #[test]
    fn the_layout_keys_set_the_layout_without_adding_a_widget() {
        // Two panes, so the container has an orientation worth setting.
        let inner = Tile::split(
            SplitLayout::Cols,
            vec![Tile::leaf("health"), Tile::leaf("perf")],
        );
        let mut app = App::new(Tile::split(SplitLayout::Tabbed, vec![inner]));
        app.slide_ms = 0;
        let _ = frame(&mut app, 100, 24);
        let count = |a: &App| {
            let mut v = Vec::new();
            a.tree.leaf_ids(&mut v);
            v.len()
        };
        let before = count(&app);
        assert_eq!(app.tree.parent_layout(None), Some(SplitLayout::Cols));

        // `A-V` → rows. No picker, no new pane. (Shifted: the unshifted `A-v`
        // is i3's `split v`, which ADDS a container.)
        app.handle_key(alt(KeyCode::Char('V')));
        assert!(app.picker.is_none(), "no picker: this is not a placement");
        assert_eq!(app.tree.parent_layout(None), Some(SplitLayout::Rows));
        assert_eq!(count(&app), before, "and nothing was added");

        // `A-B` → cols, and it SETS rather than toggling: pressing it twice
        // leaves cols, where a toggle would have gone back to rows.
        app.handle_key(alt(KeyCode::Char('B')));
        assert_eq!(app.tree.parent_layout(None), Some(SplitLayout::Cols));
        app.handle_key(alt(KeyCode::Char('B')));
        assert_eq!(
            app.tree.parent_layout(None),
            Some(SplitLayout::Cols),
            "set, not toggled"
        );
        assert_eq!(count(&app), before, "still nothing added");

        // `A-d` is what adds — through the picker, which is what chooses a kind.
        app.handle_key(alt(KeyCode::Char('d')));
        assert!(app.picker.is_some(), "the picker opens");
        app.handle_key(key(KeyCode::Enter, false));
        assert_eq!(
            count(&app),
            before + 1,
            "a pane was added: {}",
            app.status().0
        );
    }

    /// A FIXED container refuses every layout key, and says so.
    #[test]
    fn a_fixed_container_refuses_the_layout_keys() {
        let mut app = sample_app();
        app.slide_ms = 0;
        let _ = frame(&mut app, 100, 20);
        app.handle_key(alt(KeyCode::Char('V')));
        let pinned = app.tree.parent_layout(None);
        app.run_command("fixed");
        // Every key that SETS a layout: rows, cols, stacked, tabbed, toggle.
        for c in ['V', 'B', 's', 'w', 'e'] {
            app.say(String::new(), Severity::Info);
            app.handle_key(alt(KeyCode::Char(c)));
            assert_eq!(app.tree.parent_layout(None), pinned, "A-{c} refused");
            assert!(
                app.status().0.contains("fixed"),
                "A-{c} says why rather than looking broken: {}",
                app.status().0
            );
        }
    }

    #[test]
    fn alt_enter_adds_into_the_focused_layer() {
        let mut app = App::new(default_layout());
        app.slide_ms = 0;
        let _ = frame(&mut app, 110, 26);
        app.handle_key(alt(KeyCode::Char(' ')));
        let mut tiled_before = Vec::new();
        app.tree.leaf_ids(&mut tiled_before);
        assert_eq!(app.floats[0].tile.pane_count(), 1);

        app.handle_key(alt(KeyCode::Enter));
        assert_eq!(
            app.floats[0].tile.pane_count(),
            2,
            "it landed in the float: {}",
            app.status().0
        );
        let mut tiled_after = Vec::new();
        app.tree.leaf_ids(&mut tiled_after);
        assert_eq!(
            tiled_after, tiled_before,
            "and not behind it, in the layer nobody was looking at"
        );
    }

    /// A config problem reaches the HEALTH BOARD, not just the status line.
    ///
    /// Regression in my own fix: `sources::load_reporting`'s problems were written
    /// to `app.status`, which is one slot overwritten several times before the
    /// first draw — the seeded-config message, the layout note, the read-only
    /// warning. So the diagnostic added to end a silence was itself silent. And
    /// two problems reported only the last.
    #[test]
    fn a_config_problem_survives_on_the_health_board() {
        let mut app = sample_app();
        report_config_problems(
            &mut app,
            "config:sources",
            vec!["books: bad refresh".into(), "ticks: bad refresh".into()],
        );
        // The status line says the first AND that there are more.
        assert!(app.status().0.contains("books"), "{}", app.status().0);
        assert!(app.status().0.contains("+1 more"), "{}", app.status().0);

        // Now let anything else overwrite the status, as startup does.
        app.say("layout saved", Severity::Ok);

        // The board still has it, with BOTH problems.
        app.heartbeat();
        let board: Vec<(String, String)> = app
            .health_board()
            .into_iter()
            .map(|(who, h, _)| (who, h.why().to_string()))
            .collect();
        let entry = board
            .iter()
            .find(|(who, _)| who == "config:sources")
            .expect("on the board: {board:?}");
        assert!(entry.1.contains("books"), "{entry:?}");
        assert!(
            entry.1.contains("ticks"),
            "both, not just the last: {entry:?}"
        );
    }

    /// Window verbs act on the layer that has FOCUS.
    ///
    /// Regression, and the bad kind: with a float focused, `alt-q` closed a
    /// TILED pane — one the operator could not see, while the float they were
    /// looking at survived. Every window verb addressed `self.tree` directly;
    /// only `move` had noticed the floating layer, and it had noticed four
    /// times, once per direction.
    #[test]
    fn closing_with_a_float_focused_closes_the_float() {
        let mut app = App::new(default_layout());
        app.slide_ms = 0;
        let _ = frame(&mut app, 100, 20);
        let mut before = Vec::new();
        app.tree.leaf_ids(&mut before);

        app.handle_key(alt(KeyCode::Char(' ')));
        assert_eq!(app.floats.len(), 1, "floated: {}", app.status().0);
        let mut tiled = Vec::new();
        app.tree.leaf_ids(&mut tiled);
        assert_eq!(tiled.len(), before.len() - 1, "the pane left the tree");

        app.handle_key(alt(KeyCode::Char('q')));
        assert!(
            app.floats.is_empty(),
            "the float closed: {}",
            app.status().0
        );
        assert_eq!(
            app.float_focus, None,
            "and focus fell back to the tiling layer"
        );
        let mut after = Vec::new();
        app.tree.leaf_ids(&mut after);
        assert_eq!(
            after, tiled,
            "and the tiling layer is untouched — no pane closed behind the float"
        );
    }

    /// Closing one of several floats keeps the operator in the floating layer.
    #[test]
    fn closing_one_float_leaves_the_others() {
        let mut app = App::new(default_layout());
        app.slide_ms = 0;
        let _ = frame(&mut app, 100, 20);
        app.handle_key(alt(KeyCode::Char(' ')));
        app.handle_key(alt(KeyCode::Char('F'))); // back to the tree
        let _ = frame(&mut app, 100, 20);
        app.handle_key(alt(KeyCode::Char(' '))); // float a second pane
        assert_eq!(app.floats.len(), 2, "{}", app.status().0);

        app.handle_key(alt(KeyCode::Char('q')));
        assert_eq!(app.floats.len(), 1, "one closed: {}", app.status().0);
        assert_eq!(
            app.float_focus,
            Some(0),
            "and the survivor has focus, not the tiling layer"
        );
    }

    /// Adding or splitting while a FLOAT has focus builds inside the float.
    ///
    /// These were the last three window verbs addressing the tiling tree
    /// directly: the new pane appeared behind the float, in a layer the
    /// operator was not looking at, and a float could never hold more than the
    /// one pane it was made from.
    #[test]
    fn adding_a_pane_while_a_float_has_focus_builds_inside_the_float() {
        let mut app = App::new(default_layout());
        app.slide_ms = 0;
        let _ = frame(&mut app, 100, 24);
        app.handle_key(alt(KeyCode::Char(' ')));
        assert_eq!(app.float_focus, Some(0), "{}", app.status().0);
        let mut tiled_before = Vec::new();
        app.tree.leaf_ids(&mut tiled_before);
        assert_eq!(app.floats[0].tile.pane_count(), 1, "one pane in the float");

        // Add a pane to the float: pick the first catalog entry off the picker.
        app.handle_key(alt(KeyCode::Char('d')));
        assert!(app.picker.is_some(), "the picker opened");
        app.handle_key(key(KeyCode::Enter, false));

        assert_eq!(
            app.floats[0].tile.pane_count(),
            2,
            "the pane landed in the float: {}",
            app.status().0
        );
        let mut tiled_after = Vec::new();
        app.tree.leaf_ids(&mut tiled_after);
        assert_eq!(
            tiled_after, tiled_before,
            "and not behind it, in the layer nobody was looking at"
        );
    }

    /// A click in a float's BODY focuses the float, not the tiled pane behind
    /// it.
    ///
    /// `leaf_hits` is appended in draw order and draw order is z-order, so the
    /// topmost pane is the LAST hit containing the point. Read from the front,
    /// a click on a float went to the pane underneath — and only the tree was
    /// searched for the id, so the keyboard stayed on the tiling layer even
    /// when the right pane was found.
    #[test]
    fn a_click_inside_a_float_lands_on_the_float() {
        let mut app = App::new(default_layout());
        app.slide_ms = 0;
        let _ = frame(&mut app, 120, 30);
        app.handle_key(alt(KeyCode::Char(' ')));
        let floated = app.floats[0]
            .tile
            .focused_leaf()
            .map(Tile::id)
            .expect("a pane");
        app.handle_key(alt(KeyCode::Char('F'))); // hand focus back to the tree
        assert_eq!(app.float_focus, None);
        let _ = frame(&mut app, 120, 30);

        // A point inside the float's body that a tiled pane also covers.
        let hit = app
            .leaf_hits
            .iter()
            .find(|h| h.id == floated)
            .copied()
            .expect("the float was drawn");
        let (col, row) = (hit.inner.x + 1, hit.inner.y + 1);
        assert!(
            app.leaf_hits
                .iter()
                .any(|h| h.id != floated && rect_contains(h.outer, col, row)),
            "a tiled pane is under this point, or the test proves nothing"
        );

        app.handle_mouse_inner(col, row);
        assert_eq!(app.float_focus, Some(0), "the float took focus");
        assert_eq!(
            app.focused_pane().map(Tile::id),
            Some(floated),
            "and it is the focused pane"
        );
    }

    /// The help page is a TABLE you can act from: a highlighted row, and Enter
    /// puts its command on the `:` line — so a key you just found can be run
    /// without memorising it first.
    #[test]
    fn enter_on_a_help_row_loads_its_command() {
        let mut app = sample_app();
        app.slide_ms = 0;
        app.handle_key(key(KeyCode::F(1), false));
        app.handle_key(key(KeyCode::Char('C'), false)); // COMMANDS

        let (_, rows) = app.help_rows();
        let want = rows[1].command.clone().expect("a command");
        app.handle_key(key(KeyCode::Down, false));
        app.handle_key(key(KeyCode::Enter, false));

        assert!(!app.help, "the page steps aside");
        assert_eq!(
            app.cmdline.as_deref(),
            Some(&*format!("{want} ")),
            "the command is ON the line, with a space for its arguments"
        );
        // It is NOT run. A help page that executed on Enter would be a very
        // surprising help page — the operator sees what they are about to do.
        assert!(!app.quit, "nothing was executed");

        // A row that is a KEY rather than a command says so instead of
        // pretending — the WIDGETS tab is grid keys, which `:` cannot run.
        app.handle_key(key(KeyCode::Esc, false));
        app.handle_key(key(KeyCode::F(1), false));
        app.handle_key(key(KeyCode::Char('W'), false));
        app.handle_key(key(KeyCode::Enter, false));
        assert!(app.help, "the page stays put");
        assert!(
            app.status().0.contains("not a command"),
            "it says why: {}",
            app.status().0
        );
    }

    /// The rail is the config editor's, not a second one — same element, same
    /// mnemonics, same look.
    #[test]
    fn the_help_rail_names_every_layer_and_its_mnemonic() {
        let mut app = sample_app();
        app.slide_ms = 0;
        app.handle_key(key(KeyCode::F(1), false));
        let f = frame(&mut app, 110, 30);
        for tab in HELP_TABS {
            assert!(f.contains(tab), "the rail lists {tab}: {f}");
        }
        // Every mnemonic is distinct, or one letter would select two tabs.
        let mut seen = Vec::new();
        for t in HELP_TABS {
            let c = t.chars().next().expect("a label");
            assert!(!seen.contains(&c), "{c} is the mnemonic for two tabs");
            seen.push(c);
            assert_eq!(
                super::super::super::paint::ui::rail_mnemonic(&HELP_TABS, c),
                HELP_TABS.iter().position(|x| *x == t)
            );
        }
        // `←`/`→` walk it, wrapping both ways.
        assert_eq!(app.help_tab, 0);
        app.handle_key(key(KeyCode::Left, false));
        assert_eq!(app.help_tab, HELP_TABS.len() - 1, "wraps backwards");
        app.handle_key(key(KeyCode::Right, false));
        assert_eq!(app.help_tab, 0, "and forwards");
    }

    /// Workspaces are the top-level containers, reached by NUMBER — and the
    /// number is on the strip, because a strip of names makes the operator
    /// count along it to work out which digit to press.
    #[test]
    fn workspaces_are_numbered_and_reached_by_their_number() {
        let mut app = sample_app();
        app.slide_ms = 0;
        let f = frame(&mut app, 100, 20);
        assert!(f.contains("1 MONITOR"), "the number leads the label: {f}");

        // `Alt+N` goes there. A workspace that does not exist yet is CREATED,
        // the way i3 makes one when you switch to it.
        app.handle_key(alt(KeyCode::Char('2')));
        let two = frame(&mut app, 100, 20);
        assert!(two.contains("2 "), "workspace 2 exists now: {two}");
        assert!(
            app.status().0.contains("new"),
            "and says so: {}",
            app.status().0
        );

        let count = |app: &App| match &app.tree {
            Tile::Split { children, .. } => children.len(),
            _ => 0,
        };
        let before = count(&app);
        app.handle_key(alt(KeyCode::Char('1')));
        assert_eq!(app.status().0, "workspace 1");
        app.handle_key(alt(KeyCode::Char('2')));
        assert_eq!(before, count(&app), "revisiting does not create another");

        // Only the NEXT one can be created: jumping to 7 from 2 would conjure
        // four empty workspaces nobody asked for and now has to close.
        app.handle_key(alt(KeyCode::Char('7')));
        assert!(
            app.status().0.contains("does not exist"),
            "it says what IS next: {}",
            app.status().0
        );
        assert!(app.status().0.contains('3'), "{}", app.status().0);

        // `:workspace` reaches the same code, under every spelling.
        for cmd in ["workspace 1", "ws 1", "tab 1"] {
            app.run_command(cmd);
            assert_eq!(app.status().0, "workspace 1", "`:{cmd}`");
        }
        // Out of range is refused rather than clamped — a silent clamp would
        // send `:ws 0` somewhere the operator did not ask for.
        app.run_command("workspace 0");
        assert!(app.status().0.contains("1-9"), "{}", app.status().0);
    }

    /// **Tab on the `:` line offers what the console actually has.**
    ///
    /// Regression: the one production caller of `Completion::compute` passed
    /// `&Default::default()`, so every context-sensitive pool in `complete.rs`
    /// was handed an EMPTY `Sources` — and that module's own tests build a
    /// `Sources` by hand, so nothing there could see it. `:workspace ` offered
    /// `src.tabs`, which was `[]`: `compute` returned `None`, no popup was drawn
    /// and Tab did nothing on a console with three workspaces on screen.
    /// `:rename tab ` was worse — its pool is the focused tab's name
    /// unconditionally, so it offered ONE BLANK ROW (`score("", "")` matches)
    /// and Tab replaced the token with the empty string.
    #[test]
    fn tab_completion_is_fed_the_console_the_operator_is_looking_at() {
        let tree = Tile::split(
            SplitLayout::Tabbed,
            vec![
                Tile::split(SplitLayout::Cols, vec![Tile::leaf("health")]).named("monitor"),
                Tile::split(SplitLayout::Cols, vec![Tile::leaf("perf")]).named("markets"),
                // Never named — reachable by its NUMBER, which is what it must
                // be offered as. A blank offer inserts nothing and resolves to
                // nothing.
                Tile::split(SplitLayout::Cols, vec![Tile::leaf("perf")]),
            ],
        );
        let mut app = App::new(tree);
        let type_line = |app: &mut App, s: &str| {
            app.handle_key(key(KeyCode::Char(':'), false));
            for c in s.chars() {
                app.handle_key(key(KeyCode::Char(c), false));
            }
        };
        let offers = |app: &App| -> Vec<String> {
            app.completion
                .as_ref()
                .map(|c| c.items.iter().map(|i| i.text.clone()).collect())
                .unwrap_or_default()
        };

        type_line(&mut app, "workspace ");
        assert_eq!(
            offers(&app),
            vec![
                "3".to_string(),
                "markets".to_string(),
                "monitor".to_string()
            ],
            "every workspace is on offer — the named ones by name, the unnamed \
             one by the number that reaches it"
        );
        // And Tab puts one on the line, which is the whole point of the popup.
        app.handle_key(key(KeyCode::Tab, false));
        assert_eq!(app.cmdline.as_deref(), Some("workspace 3"));
        // What it inserted RESOLVES — an offer the command refuses would be
        // worse than no offer.
        app.handle_key(key(KeyCode::Enter, false));
        assert!(
            !app.status().0.starts_with("no tab"),
            "the completed workspace resolves: {}",
            app.status().0
        );

        // `:rename tab` seeds the current name, so it is edited rather than
        // retyped. Workspace 3 has no name, so there is nothing to seed — and
        // nothing offered, rather than a blank row that Tab would "complete" to
        // the empty string.
        type_line(&mut app, "rename tab ");
        assert!(
            app.completion.is_none(),
            "a nameless workspace offers nothing: {:?}",
            offers(&app)
        );
        app.handle_key(key(KeyCode::Tab, false));
        assert_eq!(
            app.cmdline.as_deref(),
            Some("rename tab "),
            "and Tab leaves the line alone rather than emptying the token"
        );
        app.handle_key(key(KeyCode::Esc, false));

        // Back on a named workspace, it seeds that name — and the pane's.
        app.run_command("workspace monitor");
        type_line(&mut app, "rename tab ");
        assert_eq!(offers(&app), vec!["monitor".to_string()]);
        app.handle_key(key(KeyCode::Esc, false));
        type_line(&mut app, "rename widget ");
        assert_eq!(
            offers(&app),
            vec!["health".to_string()],
            "the focused pane, named by its widget kind when it has no name"
        );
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
        assert!(matches!(app.status().1, Severity::Warn));
        assert!(app.status().0.contains("unknown command"));
        app.run_command("q");
        assert!(app.quit);
    }

    #[test]
    fn command_tab_focuses_by_index_and_name() {
        // Named WORKSPACES — `:tab <name>` reaches a workspace, and a workspace
        // is a container.
        let tree = Tile::split(
            SplitLayout::Tabbed,
            vec![
                Tile::split(SplitLayout::Cols, vec![Tile::leaf("health")]).named("one"),
                Tile::split(SplitLayout::Cols, vec![Tile::leaf("health")]).named("two"),
            ],
        );
        let mut app = App::new(tree);
        app.run_command("tab 2");
        assert!(matches!(&app.tree, Tile::Split { focused: 1, .. }));
        app.run_command("tab one");
        assert!(matches!(&app.tree, Tile::Split { focused: 0, .. }));
        app.run_command("tab nope");
        assert!(app.status().0.contains("no tab"));
    }

    // REMOVED WITH THE WIDGET LAYER: `only_the_focused_panes_cursor_is_drawn_
    // _live`. It rendered two panes side by side and counted, per column half,
    // the cells drawn in `cursor_on(true)` versus `cursor_on(false)`, proving
    // the focused pane's row cursor was lit, the unfocused one's was quiet but
    // still marked, and that both followed focus rather than position. A pane
    // has no grid and so no row cursor to draw.
    //
    // THE INVARIANTS ARE LIVE, and `theme::cursor_on` still exists to serve
    // them:
    //   - the focused pane's cursor is TELLABLE APART from an unfocused one's
    //   - an unfocused pane still marks its row, quietly; a cursor that
    //     vanishes when you look away loses the operator's place
    //   - both are a property of FOCUS, not of screen position
    // The defect this caught was never in `tone_style` but in what reached it,
    // so re-test it through the call site — a real app, real rows, rendered —
    // rather than as a unit test of the theme.

    #[test]
    fn every_typing_surface_shows_a_caret_and_names_itself() {
        for owner in Owner::ALL {
            let Some(label) = owner.typing() else {
                continue;
            };
            let mut app = sample_app();
            let _ = frame(&mut app, 110, 26);
            open_owner(&mut app, owner);
            let _ = frame(&mut app, 110, 26);
            assert_eq!(
                app.input_owner(),
                owner,
                "{owner:?}: the fixture actually put it in charge"
            );

            let mut term = Terminal::new(TestBackend::new(110, 26)).unwrap();
            term.draw(|f| app.render(f)).unwrap();
            let buf = term.backend().buffer().clone();

            // A CARET: a cell painted in the accent, which is what `ui::caret`
            // draws and what the eye finds.
            let caret = (0..buf.area.height)
                .flat_map(|y| (0..buf.area.width).map(move |x| (x, y)))
                .any(|(x, y)| {
                    buf[(x, y)].style().bg == Some(app.theme.accent) && buf[(x, y)].symbol() == " "
                });
            assert!(
                caret,
                "{owner:?} ({label}): nothing on screen says where the next character lands"
            );

            // And the status bar NAMES it. The caret above says WHERE the next
            // character lands; only the label says WHICH surface is taking it,
            // and with several overlays able to hold the keyboard a blinking
            // cell alone leaves the operator to guess.
            //
            // The reason this used to give — "so the indicator survives when the
            // caret is off the visible part of a long line" — no longer holds:
            // `4e87657` made the input scroll its own caret into view, so a
            // caret that is off screen is not a state the console has. The
            // assertion is still right; its justification was not.
            //
            // Searched over the whole frame rather than the last ROW: the `:`
            // line takes the bottom row when it is open, which pushed the bar up
            // one and made the first version of this fail on a correct console.
            let text: String = (0..buf.area.height)
                .map(|y| {
                    (0..buf.area.width)
                        .map(|x| buf[(x, y)].symbol().to_string())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n");
            assert!(
                text.contains(label),
                "{owner:?}: nothing says `{label}` while it captures:\n{text}"
            );
        }
    }

    /// Put `owner` in charge, the way an operator would.
    fn open_owner(app: &mut App, owner: Owner) {
        match owner {
            Owner::CommandLine => app.handle_key(key(KeyCode::Char(':'), false)),
            Owner::Palette => app.open_find(""),
            Owner::Rename => app.do_action("rename", None),
            Owner::Help => app.help = true,
            Owner::Picker => app.do_action("add", None),
            // A menu needs a table pane with a row under the cursor and at
            // least one offer. Built from a real schema and a real point, so
            // this exercises the same path Enter does rather than a shortcut
            // that could keep passing after that path broke.
            Owner::RowMenu | Owner::RowForm => {
                open_row_menu_fixture(app, owner == Owner::RowForm);
            }
            Owner::TopicPick => open_topic_pick_fixture(app),
            _ => {}
        }
    }

    /// A table pane with TWO feeds on the bus and the picker open.
    ///
    /// Two, because one binds itself and the picker only exists for the case
    /// where the console will not guess.
    fn open_topic_pick_fixture(app: &mut App) {
        use crate::node::schema::Schema;
        for node in ["a", "b"] {
            let schema: Schema = serde_json::from_value(serde_json::json!({
                "measurement": "m",
                "tags": [{"id": "k"}],
                "fields": [{"id": "v", "type": "integer"}],
            }))
            .expect("a well-formed schema");
            let mut bus = app.bus.lock().expect("the bus");
            bus.declare(node, schema.clone()).expect("declared");
            let p = schema
                .decode_point(&serde_json::json!({
                    "tags": {"k": "1"}, "fields": {"v": 1}, "time": 1,
                }))
                .expect("a decodable point");
            bus.publish(node, p).expect("landed");
        }
        app.tree
            .add_widget(None, super::super::tile::WidgetSpec::new("table"));
        let _ = frame(app, 120, 24);
        app.handle_key(key(KeyCode::Enter, false));
        assert!(
            app.topic_pick.is_some(),
            "the fixture did not open a picker"
        );
    }

    /// Put a table pane on screen with an action menu open on its first row.
    ///
    /// `with_form` chooses an offer that declares a param, so the form opens
    /// too — the two owners differ only by that.
    /// **The column mark follows the COLUMN, not the index it was at.**
    ///
    /// `yy`/`p` MOVES a column, and the mark has to travel with it — that is
    /// the whole feedback the operator has that the paste landed where they
    /// meant. Left behind, the mark sits on whichever column has slid into that
    /// index, and the next `dd` deletes THAT one.
    #[test]
    fn a_pasted_column_keeps_the_mark_on_it() {
        use crate::node::schema::Schema;
        let mut app = App::new(Tile::split(
            SplitLayout::Tabbed,
            vec![Tile::split(SplitLayout::Cols, vec![Tile::leaf("table")]).named("w")],
        ));
        app.slide_ms = 0;
        let schema: Schema = serde_json::from_value(serde_json::json!({
            "measurement": "market",
            "tags": [{"id": "symbol"}],
            "fields": [
                {"id": "px", "type": "decimal"},
                {"id": "venue", "type": "text"},
            ],
        }))
        .expect("a well-formed schema");
        {
            let mut bus = app.bus.lock().expect("the bus");
            bus.declare("gen", schema.clone()).expect("declared");
            let p = schema
                .decode_point(&serde_json::json!({
                    "tags": {"symbol": "AAA"},
                    "fields": {"px": "1", "venue": "X"},
                    "time": 1,
                }))
                .expect("a decodable point");
            bus.publish("gen", p).expect("landed");
        }
        let _ = frame(&mut app, 120, 20);
        let pane = app.leaf_hits.first().map(|h| h.id).expect("the table pane");
        app.handle_key(key(KeyCode::Char('i'), false));
        app.handle_key(key(KeyCode::Char('l'), false)); // mark `px`
        let marked = |app: &App| {
            let (columns, _) = app.grid_input(pane).expect("a table");
            app.grids
                .get(&pane)
                .expect("the pane's grid")
                .1
                .selected_column(&columns)
        };
        assert_eq!(marked(&app).as_deref(), Some("px"));

        // Move it to the end. `p` pastes AFTER the cursor, and the cursor is on
        // `px` itself, so it lands past `venue`.
        app.handle_key(key(KeyCode::Char('y'), false));
        app.handle_key(key(KeyCode::Char('y'), false));
        app.handle_key(key(KeyCode::Char('p'), false));
        let (_, cfg) = app.pane_config(pane);
        let order = {
            let bus = app.bus.lock().expect("the bus");
            let t = bus.topic("gen.market").expect("declared");
            crate::console::widget::feed::columns(t, &cfg)
        };
        assert_eq!(order, vec!["symbol", "venue", "px"], "the column moved");
        assert_eq!(
            marked(&app).as_deref(),
            Some("px"),
            "and the mark went with it"
        );
    }

    /// **A menu opened on a SCROLLED pane is drawn on the pane.**
    ///
    /// It was anchored on the cursor's index in the filtered list while the
    /// grid draws that row at `index - top`, so the further an operator
    /// scrolled the further the menu slid down — past the pane's own bottom
    /// edge, and then off the screen. What is left is an `Owner::RowMenu`
    /// holding every bare key with nothing on screen taking them: `Esc` closes
    /// it, but only if the operator guesses that a menu is open at all.
    ///
    /// The other half of the same bug is that the STORED grid never learned its
    /// pane's height — the walk measures a clone — so its window was one row
    /// tall and `top` never moved. Both are needed for this to pass.
    #[test]
    fn a_row_menu_on_a_scrolled_pane_is_drawn_inside_it() {
        use crate::node::schema::Schema;
        let mut app = App::new(Tile::split(
            SplitLayout::Tabbed,
            vec![Tile::split(SplitLayout::Cols, vec![Tile::leaf("table")]).named("w")],
        ));
        app.slide_ms = 0;
        let schema: Schema = serde_json::from_value(serde_json::json!({
            "measurement": "market",
            "tags": [{"id": "symbol"}],
            "fields": [{"id": "px", "type": "decimal"}],
            "actions": [{"id": "probe", "label": "probe"}],
        }))
        .expect("a well-formed schema");
        {
            let mut bus = app.bus.lock().expect("the bus");
            bus.declare("gen", schema.clone()).expect("declared");
            for i in 0..40 {
                let p = schema
                    .decode_point(&serde_json::json!({
                        "tags": {"symbol": format!("S{i:02}")},
                        "fields": {"px": "1"},
                        "time": 1,
                    }))
                    .expect("a decodable point");
                bus.publish("gen", p).expect("landed");
            }
        }
        let _ = frame(&mut app, 100, 20);
        let pane = app.leaf_hits.first().map(|h| h.id).expect("the table pane");
        app.handle_key(key(KeyCode::Char('i'), false));
        // To the LAST row — far past the bottom of a 20-line pane.
        app.handle_key(key(KeyCode::Char('G'), false));
        app.handle_key(key(KeyCode::Enter, false));
        assert!(app.row_menu.is_some(), "the menu opened");
        let screen = frame(&mut app, 100, 20);
        assert!(
            screen.contains("probe"),
            "the menu was drawn off the pane:\n{screen}"
        );
        // And ON the cursor's row — which is the last DRAWN row, so the list
        // hangs UPWARD off it (`render_row_menu`'s no-room-below branch). The
        // tolerance is the box's own height, not slack: what is being asserted
        // is that the menu is beside the row it acts on.
        let menu_line = screen
            .lines()
            .position(|l| l.contains("probe"))
            .expect("just asserted");
        let cursor_line = screen
            .lines()
            .position(|l| l.contains("S39"))
            .expect("the cursor row is on screen");
        assert!(
            menu_line.abs_diff(cursor_line) <= 3,
            "the menu hangs off the cursor row: menu {menu_line}, row {cursor_line}\n{screen}"
        );

        // AND A PAGE IS A SCREENFUL. This is the half that needs the STORED
        // grid to know how tall its pane is: measured on a clone and thrown
        // away, `area_h` stayed 0, `body_h()` was 1, and `Ctrl-d` paged by a
        // single row — indistinguishable from `j`.
        app.handle_key(key(KeyCode::Esc, false));
        app.handle_key(key(KeyCode::Char('g'), false));
        app.handle_key(key(KeyCode::Char('g'), false));
        assert_eq!(app.row_cursor(pane), 0, "back at the first row");
        app.handle_key(key(KeyCode::Char('d'), true));
        assert!(
            app.row_cursor(pane) > 1,
            "`Ctrl-d` paged by {} rows",
            app.row_cursor(pane)
        );
    }

    fn open_row_menu_fixture(app: &mut App, with_form: bool) {
        use crate::node::schema::Schema;
        let params = if with_form {
            serde_json::json!([{"id": "n", "type": "integer"}])
        } else {
            serde_json::json!([])
        };
        let schema: Schema = serde_json::from_value(serde_json::json!({
            "measurement": "market",
            "tags": [{"id": "symbol"}],
            "fields": [{"id": "px", "type": "decimal"}],
            "actions": [{"id": "probe", "label": "probe", "params": params}],
        }))
        .expect("a well-formed schema");
        {
            let mut bus = app.bus.lock().expect("the bus");
            bus.declare("gen", schema.clone()).expect("declared");
            let p = schema
                .decode_point(&serde_json::json!({
                    "tags": {"symbol": "AAPL"},
                    "fields": {"px": "1"},
                    "time": 1,
                }))
                .expect("a decodable point");
            bus.publish("gen", p).expect("landed");
        }
        // A table pane, focused.
        app.tree
            .add_widget(None, super::super::tile::WidgetSpec::new("table"));
        let _ = frame(app, 120, 24);
        // `i` first: the row menu is a WIDGET-level thing, and bare keys are
        // the pane's until an operator steps in. That ordering is the design in
        // `notes.md`, not an accident of this fixture.
        app.handle_key(key(KeyCode::Char('i'), false));
        // Then Enter opens the menu on the row under the cursor.
        app.handle_key(key(KeyCode::Enter, false));
        assert!(app.row_menu.is_some(), "the fixture did not open a menu");
        if with_form {
            // The SECOND chooses the offer. Because it declares a param, that
            // opens the form rather than running the action — which is the
            // distinction the whole feature turns on.
            app.handle_key(key(KeyCode::Enter, false));
            assert!(
                app.row_menu.as_ref().is_some_and(|m| m.form.is_some()),
                "the fixture did not open a form"
            );
        }
    }

    /// **Every overlay, at every size from 1x1 up.** A TUI gets resized to a
    /// sliver in real life — a tmux pane dragged, a terminal restored to a
    /// corner — and a draw path that assumes it has room panics inside
    /// `Terminal::draw`, which takes the whole console down.
    ///
    /// Cheap to run and it covers the arithmetic no reviewer reliably spots:
    /// `u16` subtraction on rect coordinates, a `Rect` that extends past the
    /// buffer, a slice on a string shorter than the width asked for.
    #[test]
    fn no_overlay_panics_at_any_terminal_size() {
        // WAS ALSO looped over the config editor's tabs — every overlay at
        // every size on every tab. The editor is deleted; the owners and the
        // sizes are the axes that remain.
        for owner in Owner::ALL {
            for (w, h) in [
                (1, 1),
                (1, 40),
                (40, 1),
                (2, 2),
                (3, 5),
                (5, 3),
                (9, 9),
                (12, 4),
                (20, 8),
                (31, 7),
                (80, 24),
            ] {
                let mut app = sample_app();
                let _ = frame(&mut app, 80, 24);
                open_owner(&mut app, owner);
                // The draw itself — exactly what the run loop does.
                let _ = frame(&mut app, w, h);
            }
        }
    }

    /// The same, for the surfaces that are not owners: the drawer, a float, a
    /// selected container, a progress bar and an alarm all add rows to the
    /// chrome and each has its own geometry.
    #[test]
    fn no_chrome_panics_at_any_terminal_size() {
        for (w, h) in [(1, 1), (2, 3), (4, 2), (6, 6), (10, 5), (18, 3), (80, 24)] {
            let mut app = sample_app();
            let _ = frame(&mut app, 80, 24);
            app.drawer = true;
            app.say(
                "a message long enough to need truncating somewhere".to_string(),
                Severity::Error,
            );
            let _ = frame(&mut app, w, h);

            let mut app = sample_app();
            let _ = frame(&mut app, 80, 24);
            app.do_action("float", None);
            let _ = frame(&mut app, w, h);

            let mut app = sample_app();
            let _ = frame(&mut app, 80, 24);
            app.help = true;
            let _ = frame(&mut app, w, h);
        }
    }

    /// **Wide and combining characters, everywhere text comes from outside.**
    ///
    /// This codebase has fixed "measured in chars, drawn in columns" more than
    /// once, and every fix was for one surface. The inputs an operator or a
    /// server actually controls are: a pane's NAME, a source's name, the SQL in
    /// the query box, and every cell of every row. A CJK glyph is two columns
    /// wide and one char; a combining mark is zero columns and one char; an
    /// emoji can be two columns and several chars. Any of them slicing a string
    /// by the wrong unit panics on a non-char boundary.
    #[test]
    fn wide_and_combining_characters_do_not_panic_or_overflow_a_pane() {
        // A CJK run, a zero-width combining mark, an emoji, and an RTL word.
        const NASTY: [&str; 5] = [
            "取引データベース",
            "e\u{301}\u{301}\u{301}combining",
            "\u{1f4c8}\u{1f680}\u{1f9ee}",
            "\u{5e02}\u{573a}a\u{1f4c9}b",
            "\u{202e}reversed\u{202c}",
        ];
        for nasty in NASTY {
            for (w, h) in [(3, 3), (8, 6), (14, 8), (40, 12), (80, 24)] {
                let mut app = sample_app();
                // In a pane NAME, which the border draws and truncates.
                app.do_action("rename", None);
                for c in nasty.chars() {
                    app.handle_key(key(KeyCode::Char(c), false));
                }
                app.handle_key(key(KeyCode::Enter, false));
                let _ = frame(&mut app, w, h);

                // In the QUERY box, which wraps to the pane width.
                app.handle_key(key(KeyCode::Char('e'), false));
                app.handle_key(key(KeyCode::Char('e'), false));
                for c in nasty.chars() {
                    app.handle_key(key(KeyCode::Char(c), false));
                }
                let _ = frame(&mut app, w, h);

                // WAS ALSO: a RESPONSE line, which the log pane truncated.
                // `activity::Log` has no producer and no pane to draw it, so
                // that surface cannot be exercised — restore this arm with the
                // log pane. `activity.rs` keeps its own tests meanwhile.

                // And in DATA, which the grid measures into columns.
                seed_health(&mut app);
                let _ = frame(&mut app, w, h);
            }
        }

        // **And it stays inside its pane.** Not panicking is half the class;
        // the other half is a wide glyph measured as one column, drawn as two,
        // and overwriting the pane beside it. Two panes side by side, wide text
        // in the left one: every row of the right one must still begin where it
        // should.
        for nasty in NASTY {
            let tree = Tile::split(
                SplitLayout::Cols,
                vec![Tile::leaf("health"), Tile::leaf("perf")],
            );
            let mut app = App::new(workspace(tree));
            seed_health(&mut app);
            let mut term = Terminal::new(TestBackend::new(60, 12)).unwrap();
            term.draw(|f| app.render(f)).unwrap();
            let buf = term.backend().buffer().clone();

            // The DIVIDER between the two panes, asserted on the BUFFER rather
            // than on a string rebuilt from it: ratatui stores a wide glyph in
            // one cell and pads the next, so a reconstructed row cannot be
            // measured in columns at all. The first version of this test tried
            // and failed against a correct renderer.
            //
            // The invariant that DOES hold: whatever the left pane draws, the
            // right pane's frame is still its own. If a wide glyph were
            // measured as one column and drawn as two, it would run over this.
            let divider: Vec<u16> = (0..buf.area.width)
                .filter(|&x| {
                    (2..buf.area.height - 1)
                        .all(|y| matches!(buf[(x, y)].symbol(), "│" | "┌" | "└" | "├"))
                })
                .collect();
            assert!(
                !divider.is_empty(),
                "the pane frames survive {nasty:?} in the data — a column of \
                 border glyphs is still standing"
            );
        }
    }
}
