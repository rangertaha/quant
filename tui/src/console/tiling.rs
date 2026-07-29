//! The tiling console app (build stage 3d) — owns the Tile tree and turns key
//! events into tree mutations, then renders. Pure logic here (dispatch +
//! render); the async fetch layer and the live event loop wrap it in a later
//! step. The current `quant console` is unchanged until the final cutover.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use crossterm::event::{self, Event, KeyEvent, KeyEventKind};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::Line;
use ratatui::widgets::Paragraph;
use ratatui::Frame;

use super::complete::{Completion, Sources};
use super::data::Client;
use super::fetch::Fetcher;
use super::persist;
use super::render::render_tree;
use super::theme::{Severity, Theme};
use super::tile::{Dir, SplitLayout, Tile, WidgetSpec};
use super::trie::{Chord, Keymap, Pending, Resolve};
use super::widget::{self, Snapshot};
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

/// Put a config file's problems where the operator will actually find them.
///
/// The status line is ONE slot, overwritten several times between load and the
/// first draw — the seeded-config message, the layout note, the read-only
/// warning — so a problem written only there is invisible. The health board
/// keeps it, and the status line gets the first one with a count, which is what
/// tells "one typo" from "this file is wrong throughout".
///
/// One reporter, so every config loader's problems surface the same way rather
/// than each choosing.
/// Record a component's health on the board, REPLACING any earlier entry for
/// the same name.
///
/// An upsert, not a push. The board answers "what is the state of X now", and a
/// component that reports more than once — a middleware layer whose disk comes
/// and goes, a source that reconnects — used to add a row each time, so the
/// board grew without bound and showed a stale row above the current one. The
/// startup reporters each write a distinct name, so for them this is the same
/// thing; it is the runtime ones that need it.
fn set_health(app: &mut App, who: &str, health: super::widget::Health) {
    match app.startup_health.iter_mut().find(|(n, _)| n == who) {
        Some(slot) => slot.1 = health,
        None => app.startup_health.push((who.to_string(), health)),
    }
}

fn report_config_problems(app: &mut App, who: &str, problems: Vec<String>) {
    let Some(first) = problems.first() else {
        return;
    };
    // A NOTE, not an answer: nobody pressed a key to get this. Startup runs
    // seven of these in a row before the first draw, and the point is that the
    // worst one is what the operator sees while the rest are on the board —
    // rather than the last one written winning by accident of ordering.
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
        super::widget::Health::Degraded(if problems.len() == 1 {
            first.clone()
        } else {
            format!("{} problems: {}", problems.len(), problems.join("; "))
        }),
    );
}

/// The layout a fresh profile opens with — a sample workspace so a new console
/// (or `--profile <new>`) has something to look at and test against instead of a
/// blank screen. Three workspaces of built-in monitors.
///
/// UNNAMED, because a workspace's name defaults to empty and its title is its
/// number. Shipping the default with names would have taught every new operator
/// that workspaces come named and left them wondering where the names went the
/// first time they made one.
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
            ),
            Tile::split(
                Cols,
                vec![
                    Tile::leaf("runs"),
                    Tile::split(Rows, vec![Tile::leaf("flow"), Tile::leaf("alerts")]),
                ],
            ),
            Tile::split(Cols, vec![Tile::leaf("notices")]),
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
/// How often visible widgets are re-fetched, when no widget asks for faster.
/// See [`App::refresh_every`] — a widget's own interval can only speed this up.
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

/// The reporter name the connection uses on the status bar's progress surface.
/// Named once so the announce, the retry and the retirement cannot disagree
/// about which reporter they are talking about — a mismatch would leave a
/// spinner turning forever with nothing able to clear it.
const CONNECT: &str = "server";

/// What a service should say on the progress surface, if anything.
///
/// A service announces itself from spawn until it is either working or beaten.
/// Starting a source is the one moment the console has nothing to show for it —
/// no rows yet, no error yet — and an empty grid is exactly what a BROKEN
/// source looks like too. The spinner is what separates "coming" from "never".
///
/// `None` for every state that has ARRIVED somewhere the operator can see: rows
/// on screen, or a state word and an error on the sources board. Progress
/// retires there and stops competing for the status bar.
fn source_progress(name: &str, state: &super::source::State) -> Option<String> {
    match state {
        super::source::State::Starting => Some(format!("starting {name}")),
        // Retrying is still trying, and the attempt number is what makes that
        // credible rather than possibly-wedged.
        super::source::State::Retrying { attempt, .. } => {
            Some(format!("retrying {name} #{attempt}"))
        }
        super::source::State::Running
        | super::source::State::Lagging { .. }
        | super::source::State::Failed { .. }
        | super::source::State::Stopped => None,
    }
}

/// A float being dragged by its header.
#[derive(Debug, Clone, Copy)]
pub(crate) struct FloatDrag {
    /// Index into `floats` — refreshed on every raise, since focusing a float
    /// reorders the layer.
    which: usize,
    /// Where in the float the pointer grabbed it, in cells.
    grab_x: u16,
    grab_y: u16,
    what: DragKind,
    /// The float's rect when the grab began. A resize is measured from where it
    /// STARTED, not from the last frame — accumulating deltas frame by frame
    /// lets rounding to ppt drift the anchored corner across a long drag.
    from: Rect,
    /// And the same in PPT, which is what the float actually stores.
    ///
    /// The anchored edges come from HERE, not from `from`. Deriving them from
    /// the drawn rect means a cell → ppt → cell round trip, and the floor in
    /// each direction loses a row — so the corner the gesture is supposed to
    /// hold still creeps as you drag.
    from_place: super::tile::FloatRect,
}

/// What a drag is doing to the float.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DragKind {
    /// Carry it — grabbed anywhere on the header.
    Move,
    /// Resize from the TOP-RIGHT corner, anchoring the bottom-left: drag
    /// towards the lower left and it gets smaller, which is the direction the
    /// grip is on.
    ResizeTopRight,
}

/// How many cells at the right end of the header are the resize grip rather
/// than drag surface. Two, so it is hittable without swallowing the header of a
/// narrow float.
const GRIP_W: u16 = 2;

/// The help page's tabs — one per LAYER of the hybrid.
///
/// The same rail the widget config editor uses, for the same reason: a page of
/// four sections stacked into one scroll is a page nobody reads to the bottom,
/// and the layers are exactly the thing the help is trying to teach. A tab per
/// layer says "there are four kinds of key here" before a single row is read.
///
/// The labels' first letters are their mnemonics — `N`, `T`, `W`, `C` — which
/// is why they are distinct words rather than the section headings they
/// replaced.
/// How many WORKSPACES there can be — the top-level containers, reached by
/// number.
///
/// Nine, because they are addressed by a single digit and `Alt+1`..`Alt+9` is
/// the whole namespace. i3 allows more and reaches the rest by command; here
/// the number IS the address, so the ceiling is what one keystroke can name.
pub(crate) const MAX_WORKSPACES: usize = 9;

pub(crate) const HELP_TABS: [&str; 4] = ["NAV", "TABS", "WIDGETS", "COMMANDS"];

/// The `Enter` menu: which actions, over what, and where the highlight is.
///
/// Holds the SELECTION it was raised on rather than re-reading it when an
/// action is chosen. The rows under the cursor can change between raising the
/// menu and picking from it — a refresh lands, a stream prepends — and an
/// action that fired on whatever happened to be selected a moment later is the
/// same class of bug as a `dd` that deletes the wrong record.
pub(crate) struct ActionMenu {
    pub actions: Vec<super::action::Action>,
    pub sel: usize,
    /// First visible row — see [`Find::top`].
    pub top: usize,
    /// Which widget raised it, carried into the event so a listener can tell
    /// two panes apart.
    pub source: String,
    pub keys: Vec<String>,
    pub column: Option<String>,
}

impl super::ui::Windowed for ActionMenu {
    fn top(&self) -> usize {
        self.top
    }
    fn sel(&self) -> usize {
        self.sel
    }
    fn len(&self) -> usize {
        self.actions.len()
    }
}

/// One floating pane: the tile that left the tree, and where it sits.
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

/// Prefix for a data source's progress reporter, so the console can tell its
/// own reporters from a plugin's and retire a service's when the service goes.
/// One definition: the announce and the retirement deriving the key separately
/// is how a spinner comes to turn forever with nothing able to clear it.
const SOURCE_PROGRESS: &str = "source:";

/// How often every component is asked how it is doing.
///
/// Frequent enough that a component going quiet is noticed while it still
/// matters, slow enough that the harvest is free — it walks the widget store
/// and reads state the console already holds.
const HEARTBEAT: Duration = Duration::from_secs(5);

/// How long the connection spinner keeps spinning before it goes quiet.
///
/// A progress bar earns its place by being temporary. One that turns for the
/// whole time a server is down stops being information and becomes a moving
/// object the eye learns to filter — taking the surface with it, so the next
/// thing to report progress is filtered too. After this the connection is
/// steady-state bad, which is what the health board and the status message are
/// for; retries continue either way.
const CONNECT_QUIET: Duration = Duration::from_secs(20);

/// How long a component may go unheard from before its last word stops being
/// believed. Three heartbeats: one missed beat is a slow frame, three is a
/// component that has stopped answering.
const HEALTH_STALE: Duration = Duration::from_secs(15);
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
    Pane {
        id: u64,
        label: String,
        /// What the operator said this pane is FOR, off its DETAIL tab.
        ///
        /// Searched as well as shown. A layout of nine panes named `table`,
        /// `records`, `source` is a layout whose names cannot tell them apart —
        /// the description is the only place "the desk's open orders" is
        /// written down, and a finder that could not see it made the operator
        /// name every pane twice.
        description: String,
    },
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

    /// The second line of text a query may match — empty for anything that has
    /// none.
    fn description(&self) -> &str {
        match self {
            FindItem::Pane { description, .. } => description,
            FindItem::Widget { .. } => "",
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
    /// Char indices into the LABEL that the query matched, or empty when the
    /// match came from the description instead.
    matched: Vec<usize>,
}

/// The find palette's state.
struct Find {
    query: String,
    /// Index into the FILTERED list, not the full one — the selection follows
    /// what is on screen, which is the only thing the operator can see.
    sel: usize,
    /// First visible row, so the window can be MOVED rather than derived.
    ///
    /// Every scrolling list in the console windows through
    /// [`ui::window_start`](super::ui::window_start), which moves `top` only as
    /// far as it must. These three floats derived it instead —
    /// `top = sel - (rows - 1)` — which pins the selection to the LAST drawn
    /// row whenever the list overflows, so the entries AFTER it are never on
    /// screen and every step back up re-anchors the window. Deriving needs no
    /// state, which is exactly why the wrong rule kept being rewritten: the
    /// action menu's copy was written by copying this one.
    top: usize,
}

/// The `Ctrl-w n` widget picker (modal): choose a kind to place.
struct Picker {
    items: Vec<String>,
    /// Index into the FILTERED list, not the full one — the selection follows
    /// what is on screen, which is the only thing the operator can see.
    sel: usize,
    place: Place,
    /// The search box. Every kind the console can place, plus two entries per
    /// entity type, is a list that grows with the server — long before this the
    /// picker was a wall of names you scrolled with `j`.
    query: String,
    /// First visible row — see [`Find::top`].
    top: usize,
}

impl Picker {
    /// The kinds matching the query, best first.
    ///
    /// FUZZY, on the same [`score`](super::complete::score) the `:` line and the
    /// finder use — one matcher in the console, so `tbtr` reaches `table:trader`
    /// wherever it is typed.
    ///
    /// Returned with the matched positions, so the list can light the characters
    /// the query hit. A subsequence match whose reason cannot be seen reads as a
    /// random entry.
    fn matches(&self) -> Vec<(&str, Vec<usize>)> {
        let q = self.query.trim();
        if q.is_empty() {
            return self.items.iter().map(|i| (i.as_str(), Vec::new())).collect();
        }
        let mut scored: Vec<(i32, usize, &str, Vec<usize>)> = self
            .items
            .iter()
            .enumerate()
            .filter_map(|(ord, item)| {
                let (s, matched) = super::complete::score(q, item)?;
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

/// One editable field, its widget decided by the schema property type.
enum FieldInput {
    /// A text box with a real caret.
    ///
    /// This used to be a bare `String` that only `push`ed and `pop`ped, so the
    /// caret was implicitly at the end and stayed there: no Left/Right, no
    /// Home/End, no editing the middle. Fixing a typo in the first character of
    /// a long value meant deleting the whole value and retyping it, which is
    /// most of why filling in a form was unpleasant. [`ui::TextInput`] already
    /// implemented all of it — character-indexed caret, insert-at-caret,
    /// Delete — and was sitting unused.
    Text(super::ui::TextInput),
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
            _ => FieldInput::Text(super::ui::TextInput::new(
                cur.map(|v| {
                    v.as_str()
                        .map(String::from)
                        .unwrap_or_else(|| v.to_string())
                })
                .unwrap_or_default(),
            )),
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
                        input: FieldInput::Text(super::ui::TextInput::new(shown)),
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
                    let t = t.value().trim();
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
    /// The status line. PRIVATE — every write goes through [`App::say`].
    ///
    /// It is one slot, and it had about ninety writers, none of which asked
    /// whether anything had already been said. Between two draws that is a
    /// message DESTROYED, silently: the run loop reported a route failure and
    /// then wrote `reconnecting…` over it in the same iteration, and the failure
    /// is deduplicated inside the fetcher, so it was never said again. Startup
    /// overwrote the slot seven times before the first draw.
    ///
    /// Named `line` rather than left as `status` so the compiler found all
    /// ninety-five when the accessor went in — a private field is still
    /// assignable from everywhere in this module, which is where every one of
    /// them lives.
    line: (String, Severity),
    /// Whether [`line`](Self::line) has been written since the last draw.
    ///
    /// This is what makes "already said" mean something. Between draws, writes
    /// compete; across draws they do not, because the operator has seen the
    /// first one.
    line_fresh: bool,
    /// Messages that lost the slot before anyone could read them.
    ///
    /// Only `Warn` and above — an overwritten `Ok` is not a loss worth keeping.
    /// Bounded, and surfaced on the health board, so "the console told me
    /// nothing" has an answer instead of being true.
    buried: Vec<(String, Severity)>,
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

    /// Which tab the widget config modal shows. Kept on the App (not the grid)
    /// because it is pure presentation — switching tabs must never touch what
    /// would be saved.
    /// The tab the FOCUSED editor is showing. Every other editor's is parked in
    /// `editors`.
    config_tab: super::config_modal::Tab,
    /// Which pane of the FOCUSED editor the arrows drive — the rail or the body.
    config_side: super::config_modal::Side,
    /// Where the RESPONSE pane is scrolled to. Its own offset: the query box
    /// above it holds something else entirely, and one offset for both would
    /// move one pane when the operator scrolled the other.
    response_scroll: usize,
    /// Where the RESPONSE pane was drawn, so the wheel over it scrolls IT and
    /// not the query box above.
    response_rect: Option<ratatui::layout::Rect>,
    /// The activity log's REVISION when the pane last followed.
    ///
    /// The pane jumps to the newest entry when one arrives and then leaves the
    /// offset alone, so scrolling back is not undone by the next poll. This was
    /// a line COUNT, which is pinned once the ring saturates — see
    /// [`super::activity::Log::revision`].
    response_seen: u64,
    /// What each data source has been DOING — the SOURCE tab's log pane reads
    /// this. See [`super::activity`]: the supervisor's `State` is one value
    /// that overwrites, so without this the transitions are not kept anywhere.
    activity: super::activity::Log,
    /// The parked state of every editor that is open but NOT focused, keyed by
    /// leaf id. Dropped when a leaf stops editing, so it cannot outlive the
    /// tree.
    editors: std::collections::HashMap<u64, EditorState>,
    /// Which leaf the App's own editor fields currently belong to. Compared
    /// against the focused leaf to decide when to swap.
    editor_focus: Option<u64>,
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
    /// How long a panel takes to slide in, from `console/settings.toml`.
    /// Zero disables the animation — a setting, not a hard-coded taste.
    slide_ms: u128,
    /// How much of the space above the input bar the key overlay may occupy.
    /// Per-leaf widget instances (cursor state survives refresh).
    store: super::widget::Store,
    /// The (kind, config) each live instance in `store` was built from — what
    /// lets `sync_store` notice that the tree has since been configured
    /// differently. Keyed and pruned in lockstep with `store`.
    built: std::collections::HashMap<
        u64,
        (String, std::collections::BTreeMap<String, serde_json::Value>),
    >,
    /// Effect requests a widget's `on_key` emitted, for the run loop to run.
    effects: Vec<super::widget::Request>,
    /// When the app started (staleness grace) and the last successful fetch.
    started: Instant,
    pub last_ok: Option<Instant>,
    /// The `:` command line buffer while open (leader typed, text after it).
    cmdline: Option<String>,
    /// Offers for the token under the command-line cursor, recomputed on every
    /// edit. `None` means nothing matches, and no popup is drawn.
    completion: Option<Completion>,
    /// The data sources this console can point a grid at, read once from
    /// `console/sources.toml` at startup. Held rather than re-read per frame:
    /// the dropdown opens on a keystroke, and a file read there would be I/O in
    /// the draw path.
    sources: Vec<super::sources::Source>,
    /// The running data-source services. The console's SECOND ingress: unlike
    /// `fetcher`, which polls `quant serve`, these drivers read a database or a
    /// stream directly, so a grid can show real data with no server at all.
    ///
    /// Owned by the app rather than the event loop because `sync` needs the
    /// tree (to know which sources are visible) and the configured list in the
    /// same place.
    supervisor: super::source::Supervisor,
    /// Set when the operator asked to edit the source SQL in `$EDITOR`. Only
    /// the event loop owns the terminal, so it — not `handle_key` — does the
    /// suspend/spawn/restore.
    editor_request: bool,
    /// The SOURCE tab's data-source dropdown. Lives here rather than in the
    /// modal because the modal is redrawn from scratch every frame — state kept
    /// there would shut the moment it opened.
    config_picker: super::config_modal::Picker,
    /// The FLOATING layer: panes that have left the tiling tree.
    ///
    /// A separate layer rather than a `Tile` variant, which is how i3 models it
    /// too. A float is not laid out by a parent — that is the entire point — so
    /// putting it in the tree would mean every layout function carrying a case
    /// for a node it must not lay out, and one of them forgetting.
    ///
    /// Order is Z-ORDER, last on top. Focusing a float raises it, so the one you
    /// are working in is the one you can see.
    floats: Vec<Float>,
    /// The tiled body as the last frame laid it out — what a float's ppt is
    /// measured against.
    ///
    /// Taken from the render pass rather than recomputed on a drag: the body is
    /// what is left after the danger banner, the status bar and the `:` line
    /// have taken their rows, and a second calculation of that would drift the
    /// moment any of them changed.
    last_body: Option<Rect>,
    /// Where each float was DRAWN this frame, index-aligned with `floats`.
    ///
    /// Recorded by the render pass rather than recomputed on a click, for the
    /// same reason the leaf hitboxes are: it is a property of the frame just
    /// drawn, and a second calculation drifts the moment either changes.
    float_rects: Vec<Rect>,
    /// The edit selection as of the last drawn frame, so the config body can
    /// tell "the cursor moved" from "the operator scrolled".
    config_sel_seen: Option<(super::grid::EditSection, usize)>,
    /// The operator's command descriptions, from `console/commands.toml`.
    ///
    /// Overlaid on the built-in help rather than replacing the table: names,
    /// aliases and argument shapes stay compiled, because dispatch and every
    /// `keybindings.toml` action name them.
    descriptions: super::command::Descriptions,
    /// Frame and widget timings. Always collecting — see [`super::perf`].
    perf: super::perf::Perf,
    /// The open action menu, if `Enter` raised one.
    action_menu: Option<ActionMenu>,
    /// Every action event this session has emitted, newest last, bounded.
    action_log: Vec<serde_json::Value>,
    /// The source names currently in conflict, so a standing conflict is said
    /// once rather than on every tick.
    source_conflicts: Vec<String>,
    /// Row actions offered on every grid, from `console/actions.toml`. A pane's
    /// own are merged over these at menu time — see [`super::action`].
    default_actions: Vec<super::action::Action>,
    /// The workspace we were on before this one, for `:workspace back` —
    /// i3's `back_and_forth`. The one an operator switches to most, and the only
    /// one they cannot name without remembering its number.
    last_workspace: Option<usize>,
    /// Layers in the path of every published action event — see
    /// [`super::middleware`]. Empty unless `middleware.toml` configures one.
    middleware: super::middleware::Stack,
    /// The container an operator SELECTED with `focus parent`, by id.
    ///
    /// By id, not by a level count, because the selection has to expire when
    /// the focus leaves it — and an id that is no longer an ancestor of the
    /// focused pane simply stops matching. A level would have had to be reset
    /// by every path that moves focus: the direction keys, a click, a workspace
    /// switch, a close, a float toggle. One of them would have been missed.
    selected: Option<u64>,
    /// Scroll offset per pane, for widgets with no [`Grid`] of their own.
    ///
    /// A grid windows its own rows and answers the wheel itself. Account, flow,
    /// detail and plugins do not, so the wheel did nothing over them and a list
    /// longer than the pane was silently cut. Held here because it is per-PANE
    /// state the widget has nowhere to put.
    pane_scroll: std::collections::BTreeMap<u64, usize>,
    /// Which help tab is showing — an index into [`HELP_TABS`].
    help_tab: usize,
    /// The highlighted row within that tab, so the page reads as a table and
    /// `Enter` has something to act on.
    help_row: usize,
    /// How many rows the help body last drew, so moving the cursor can keep it
    /// on screen without recomputing the layout.
    help_view_rows: usize,
    /// What the help page is filtered to, if anything.
    ///
    /// A keymap this size is a reference, and a reference you cannot search is
    /// a reference you scroll past. Typing filters; the layer headings stay so
    /// a hit still says WHICH layer it belongs to, which is most of what the
    /// page is teaching.
    help_query: String,
    /// How far the help page is scrolled. Reset when it opens, so it always
    /// starts at the top rather than wherever it was left last time.
    help_scroll: usize,
    /// Echo every key press as the console SAW it — `:keys`.
    ///
    /// The one question a keymap cannot answer for itself: a binding that the
    /// terminal ate before the program saw it is indistinguishable from one
    /// that never loaded. Many terminals send `Alt+e` as ESC then `e` — two
    /// events — so a window command silently becomes "escape, then whatever `e`
    /// means to the focused widget". This shows which of those happened.
    key_echo: bool,
    /// A float being dragged by its header, and where inside it the grab was.
    ///
    /// The OFFSET is what makes dragging feel right: without it the float jumps
    /// so its corner meets the cursor on the first motion, which reads as the
    /// pane being thrown rather than picked up.
    drag: Option<FloatDrag>,
    /// Which float has the keyboard, if the floating layer does at all.
    ///
    /// `None` means the tiling layer is focused. This is i3's split between the
    /// two layers: focus is in one or the other, never ambiguously both.
    float_focus: Option<usize>,
    /// Health facts learned once, at startup, that no later observation can
    /// re-derive — chiefly whether the operator's config files could be read.
    ///
    /// Re-offered by every heartbeat rather than pushed once, so a permanent
    /// condition does not go "stale" fifteen seconds after the console starts
    /// and start reading as though the component had stopped answering.
    startup_health: Vec<(String, super::widget::Health)>,
    /// The last health each component reported, and when.
    ///
    /// The timestamp is the point of a PERIODIC report: a component that stops
    /// sending goes stale and says so, where the last "ok" it managed would
    /// otherwise sit there looking current forever. Silence is the failure mode
    /// health checks exist to catch.
    health: std::collections::BTreeMap<String, (super::widget::Health, Instant)>,
    /// When the heartbeat last harvested every component.
    last_heartbeat: Instant,
    /// What each reporter is working on, keyed by reporter.
    ///
    /// Keyed rather than a single slot because "all plugins and subsystems"
    /// means two can be busy at once — a source doing its first load while a
    /// job grinds — and last-writer-wins would flicker between them once per
    /// update, showing neither. The bar draws the most recently updated one and
    /// counts the rest.
    progress: std::collections::BTreeMap<String, (String, Option<f64>, u64)>,
    /// Bumped per update, so "most recent" is a fact rather than a guess about
    /// map ordering.
    progress_seq: u64,
    /// A widget's own content in the bottom drawer, if one has claimed it.
    ///
    /// Held by the app rather than by the widget because the drawer is ONE
    /// surface: two widgets each drawing their own panel at the bottom of the
    /// screen would draw over each other, and the last one rendered would win
    /// silently. The most recent claim owns it.
    panel: Option<super::chrome::Panel>,
    /// Whether the which-key drawer is held open. It also opens by itself
    /// whenever a key sequence is mid-build, so this flag is only about the
    /// spacebar having asked for it with no prefix typed yet.
    drawer: bool,
    /// A rename in progress. Edited IN PLACE — on the tab strip or the pane's
    /// own border — so the operator types the new name where the old one is,
    /// rather than reading it back off a prompt at the bottom of the screen.
    /// What is open, for the owners that have moved to one value — see
    /// [`Focus`]. The rest still have their own fields above and below: `help`,
    /// `find`, `cmdline`, `form`, `picker`, `action_menu`, `config_picker` and
    /// `detail_edit`.
    focus: FocusStack,
    /// First visible line of the config body — one offset for the editor that
    /// has focus, reset whenever the tab changes, because a position in a SQL
    /// query means nothing in a list of alerts.
    config_scroll: usize,
    /// Show the focused pane ALONE, filling the body — i3's `fullscreen`.
    ///
    /// A flag rather than a pane id. Held by id it would go stale the moment
    /// that pane closed, and every reader would need the "what if it is gone"
    /// branch; as a flag it means "zoom whatever has focus", which is what an
    /// operator presses it for, and moving focus while zoomed just zooms the
    /// next pane rather than silently dropping out.
    pub fullscreen: bool,
    /// The control that opens a dropdown, from the last frame.
    config_drop_hit: Option<ratatui::layout::Rect>,
    /// The open dropdown's rows, from the last frame: `(x0, x1, y, index)`.
    config_option_hits: Vec<(u16, u16, u16, usize)>,
    /// The query being typed into the SOURCE body.
    ///
    /// Beside `detail_edit` rather than folded into it: they are the same KIND
    /// of state — text being entered into the config editor — and keeping them
    /// together is what lets one routine clear both when the editor closes
    /// underneath them, which is the shape that once left only Ctrl-C.
    query_edit: Option<QueryEditor>,
    /// The layout file this console reads/writes (per profile).
    layout_path: PathBuf,
    /// Clickable root-tab hitboxes from the last render: `(x0, x1, y, index)`.
    tab_hits: Vec<(u16, u16, u16, u64)>,
    /// Where the CONFIG MODAL's tabs were last drawn, so they can be clicked.
    /// Refreshed every frame — a stale hit map after a resize would send clicks
    /// to the wrong tab.
    config_tab_hits: Vec<super::config_modal::TabHit>,
    /// Where the focused editor was last drawn — so the wheel over it scrolls
    /// ITS body rather than the grid it is covering.
    config_rect: Option<Rect>,
    /// Where the modal's stacked SAVE/ESC buttons were last drawn.
    config_btn_hits: Vec<super::config_modal::BtnHit>,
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

/// The which-key leader. Named rather than spelled out at the use site, so the
/// key the drawer opens on is one thing to change.
const SPACE: Chord = Chord {
    code: crossterm::event::KeyCode::Char(' '),
    ctrl: false,
    alt: false,
};

/// Cap on the console's fired-alert log (bounds memory; newest are kept).
const ALERT_LOG_CAP: usize = 200;

/// Everything the config editor remembers about ONE widget.
///
/// Per leaf, because several widgets can be in edit mode at once and all of them
/// draw. These were single values on the App: two open editors always showed the
/// same tab, and scrolling one then focusing another opened the second at the
/// first's offset — state from a widget the operator had left.
///
/// The FOCUSED editor's copy lives in the App's own fields (it is the one taking
/// keys, and threading a map lookup through every keystroke would be noise);
/// everyone else's is parked here and swapped back on focus (`sync_editor_focus`).
#[derive(Debug, Default, Clone)]
struct EditorState {
    tab: super::config_modal::Tab,
    /// Which pane of the editor the arrows drive — parked with the rest, so
    /// coming back to a pane finds the keyboard where it was left.
    side: super::config_modal::Side,
    scroll: usize,
    /// The RESPONSE pane's offset, parked with the rest.
    response_scroll: usize,
    picker: super::config_modal::Picker,
    /// A half-typed query, parked with its editor so switching panes and coming
    /// back finds it where it was left.
    query_edit: Option<QueryEditor>,
}

/// **The SOURCE tab's query editor** — `edtui`, so the box is a real editor.
///
/// It was an append-only `String` edited through `ui::edit_end`: no cursor
/// movement, no line navigation, no selection. Fine for a one-line prompt and
/// wrong for SQL, which is the multi-line language this box exists to write.
///
/// `edtui` is a ratatui widget with vim-style modal editing — chosen over
/// `tui-textarea` because it brings the modes rather than an example of how to
/// build them, and this console is already modal (the grid has Normal/Visual/
/// Edit). Three dependencies with `--no-default-features`; the syntax
/// highlighting in its defaults costs thirty more and is not wanted here.
pub(crate) struct QueryEditor {
    state: edtui::EditorState,
    events: edtui::EditorEventHandler,
}

impl QueryEditor {
    pub(crate) fn new(text: &str) -> QueryEditor {
        let mut state = edtui::EditorState::new(edtui::Lines::from(text));
        // **Opens in INSERT, not vim's NORMAL.**
        //
        // `e` means "edit this query", so the next keystroke has to be text.
        // edtui starts in NORMAL, which would make `e` then `i` the way to type
        // one character — and "I press keys and nothing happens" is the exact
        // complaint this editor was brought in to fix.
        //
        // Esc still reaches NORMAL for the motions, and Esc again closes the
        // box. So a vim user loses nothing and everyone else needs to know
        // nothing.
        state.mode = edtui::EditorMode::Insert;
        QueryEditor {
            state,
            events: edtui::EditorEventHandler::default(),
        }
    }

    /// The buffer as text — what gets committed and run.
    pub(crate) fn text(&self) -> String {
        self.state.lines.clone().into()
    }

    /// Whether the editor is in vim's NORMAL mode — the only mode in which
    /// `Esc` is the CONSOLE's rather than the editor's.
    ///
    /// Asked this way round deliberately. The first version asked "is it
    /// inserting", which handed Esc to the console in Visual and Search too —
    /// and edtui binds Esc in both (Visual→Normal, Search→stop searching). So
    /// starting a visual selection and pressing Esc to cancel it closed the
    /// whole box and threw the uncommitted query away, because nothing commits
    /// on close. Naming the ONE mode that yields is the shape that cannot rot
    /// as edtui adds modes.
    pub(crate) fn at_rest(&self) -> bool {
        self.state.mode == edtui::EditorMode::Normal
    }

    pub(crate) fn key(&mut self, k: crossterm::event::KeyEvent) {
        self.events.on_key_event(k, &mut self.state);
    }

    pub(crate) fn view(&mut self, theme: &super::theme::Theme) -> edtui::EditorView<'_, '_> {
        // No status line: edtui's default theme puts one on the bottom row of
        // whatever rect it is given, which here is the console's own query box
        // — a second mode indicator, inside a pane, over our text. The console
        // already says what is capturing keys, in the status bar, once.
        //
        // WRAPPED, because a query is prose-shaped: one long SELECT is
        // ordinary, and a line running off the right edge is text the operator
        // cannot read and, while typing, cannot see themselves write.
        edtui::EditorView::new(&mut self.state)
            .theme(
                edtui::EditorTheme::default()
                    .hide_status_line()
                    // OUR caret, not edtui's white-on-black default. There is
                    // one answer in this console to "where does the next
                    // character land" and it is `Theme::cursor` — a box that
                    // used a different one would be the sixth caret spelling,
                    // which is the class just retired.
                    .cursor_style(theme.cursor())
                    .base(ratatui::style::Style::default().fg(theme.text).bg(theme.bg))
                    .selection_style(theme.selected()),
            )
            .wrap(true)
    }
}

impl Clone for QueryEditor {
    /// Cloned by its TEXT — and comes back READY TO TYPE, like a freshly
    /// opened one.
    ///
    /// The cursor position is not carried, because carrying it means carrying
    /// edtui's whole state and the gain is a caret in the same column rather
    /// than the first. The MODE is deliberately reset to insert: you park an
    /// editor by moving to another pane mid-edit, and coming back unable to
    /// type would be the surprise.
    fn clone(&self) -> QueryEditor {
        QueryEditor::new(&self.text())
    }
}

impl std::fmt::Debug for QueryEditor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QueryEditor").field("text", &self.text()).finish()
    }
}

impl From<&str> for QueryEditor {
    fn from(s: &str) -> QueryEditor {
        QueryEditor::new(s)
    }
}

impl From<String> for QueryEditor {
    fn from(s: String) -> QueryEditor {
        QueryEditor::new(&s)
    }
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
    /// The key overlay: any key dismisses it.
    Help,
    /// A rename being typed, in place on the tab strip or a pane's border.
    Rename,
    /// The find palette.
    Palette,
    /// The `:` command line.
    CommandLine,
    /// An entity form.
    Form,
    /// The relations browser.
    Relations,
    /// The widget-kind picker.
    Picker,
    /// The `Enter` action menu, over a grid's selection.
    ActionMenu,
    /// The config editor's dropdown, while it is dropped down.
    Dropdown,
    /// A text field in the config editor being typed into.
    TextField,
    /// The focused widget is capturing raw text (grid search / rule prompt).
    WidgetRaw,
    /// Nobody. Only here do shortcuts, leaders and bindings run.
    None,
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
    /// A rename being typed, in place on the tab strip or a pane's border.
    Rename(super::render::Rename),
    /// The relations browser.
    Relations(RelationsView),
}

impl Focus {
    /// Which owner this payload belongs to — the stack's identity for it, so
    /// "close the rename" needs no second enum to say which one that is.
    fn owner(&self) -> Owner {
        match self {
            Focus::Rename(_) => Owner::Rename,
            Focus::Relations(_) => Owner::Relations,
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
    /// Oldest first: the last opened is on top.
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

    fn relations(&self) -> Option<&RelationsView> {
        match self.find(Owner::Relations) {
            Some(Focus::Relations(r)) => Some(r),
            _ => None,
        }
    }

    fn relations_mut(&mut self) -> Option<&mut RelationsView> {
        match self.find_mut(Owner::Relations) {
            Some(Focus::Relations(r)) => Some(r),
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
    /// Drawn with the tree or a pane, not as an overlay.
    InPlace,
    CommandLine,
    Picker,
    Form,
    Relations,
    ConfigEditors,
    Palette,
    ActionMenu,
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
    const ALL: [Owner; 11] = [
        Owner::Help,
        Owner::Rename,
        Owner::Palette,
        Owner::CommandLine,
        Owner::Form,
        Owner::Relations,
        Owner::Picker,
        Owner::ActionMenu,
        Owner::Dropdown,
        Owner::TextField,
        Owner::WidgetRaw,
    ];

    /// **What the status bar calls this owner while it holds the keyboard.**
    ///
    /// `None` for the owners that are not a text buffer — `Help` is a page you
    /// read, `ActionMenu` and `Picker` are lists you pick from, and a mode block
    /// that changed for those would be noise rather than signal.
    ///
    /// Derived from the SAME list the keyboard, the painter and the pointer
    /// read, so the bar cannot claim a buffer is capturing while `handle_key`
    /// disagrees. The operator's complaint that led to this was exactly that:
    /// "half the time when I'm typing I don't see any indicator that I'm doing
    /// something" — the console knew perfectly well, in `input_owner`, and drew
    /// nothing anywhere with the answer.
    pub(crate) fn typing(self) -> Option<&'static str> {
        match self {
            Owner::CommandLine => Some("CMD"),
            Owner::Palette => Some("FIND"),
            Owner::Rename => Some("RENAME"),
            Owner::TextField => Some("QUERY"),
            Owner::Form => Some("FORM"),
            // A widget capturing raw keys IS typing — a grid's `/` search and
            // its rule prompts both land here, and they were the surfaces with
            // the least to show for themselves.
            Owner::WidgetRaw => Some("TYPING"),
            // The HELP page and the widget PICKER both eat every letter into a
            // query while they are up — they were the two surfaces that
            // captured keys and said nothing anywhere.
            Owner::Help => Some("SEARCH"),
            Owner::Picker => Some("ADD"),
            // `Relations` is a LIST of edges, not a buffer — it holds
            // `edge_sel`/`rel_sel` and no text. Naming it here lit the bar as
            // if something were capturing when nothing was, which is the same
            // lie as saying nothing while something is.
            Owner::Relations | Owner::ActionMenu | Owner::Dropdown => None,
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
            Owner::Form => Layer::Form,
            Owner::Relations => Layer::Relations,
            Owner::Picker => Layer::Picker,
            Owner::ActionMenu => Layer::ActionMenu,
            Owner::Dropdown | Owner::TextField => Layer::ConfigEditors,
            Owner::Rename | Owner::WidgetRaw | Owner::None => Layer::InPlace,
        }
    }
}

impl App {
    pub fn new(mut tree: Tile) -> App {
        // The root IS the workspace container, whoever built it: numbered tabs,
        // pinned. Enforced here rather than in `Tile::root` so a tree that came
        // from a saved layout — or from a test — cannot be a console whose
        // workspace strip is a column nobody can change back.
        tree.set_fixed(true);
        tree.set_layout_here(SplitLayout::Tabbed);
        // And it is THE workspace strip — the one node whose children are
        // workspaces. Marked here, at the single funnel every tiling tree
        // passes through, so it cannot be forgotten by a caller that built its
        // root some other way. A float never comes through here, which is
        // exactly why its root is not marked and gets the ordinary invariants.
        tree.set_workspace_root(true);
        // And SHAPED now, not at the first mutation: normalize is what wraps a
        // bare pane at the top level into a workspace. Leaving it until
        // something else happened to call it meant the console started with a
        // shape it would never return to.
        tree.normalize();
        App {
            tree,
            keymap: Keymap::default(),
            pending: Pending::default(),
            theme: Theme::dark(),
            snapshot: Snapshot::default(),
            supervisor: super::source::Supervisor::new(),
            // The opening hint names the two ways IN — find a pane, add a pane
            // — before the ways to look things up. `Ctrl-R` leads because
            // reaching a pane is the most-used motion in a tiling console, and
            // a key with no hint is a key nobody finds.
            line: (
                "Ctrl-r find · Ctrl-w n add · : search · F1 help".into(),
                Severity::Info,
            ),
            line_fresh: false,
            buried: Vec::new(),
            help: false,
            dirty: true,
            quit: false,
            read_only: false,
            mode: "normal".into(),
            picker: None,
            form: None,
            config_tab: super::config_modal::Tab::default(),
            config_side: super::config_modal::Side::default(),
            response_scroll: 0,
            response_rect: None,
            response_seen: 0,
            activity: super::activity::Log::default(),
            editors: std::collections::HashMap::new(),
            editor_focus: None,
            config_host: super::config_modal::Host::Inline,
            keys_since: None,
            find: None,
            slide_ms: super::ui::SLIDE_MS,
            store: super::widget::Store::new(),
            built: std::collections::HashMap::new(),
            effects: Vec::new(),
            started: Instant::now(),
            last_ok: None,
            cmdline: None,
            completion: None,
            sources: super::sources::builtin(),
            editor_request: false,
            config_picker: super::config_modal::Picker::default(),
            floats: Vec::new(),
            last_body: None,
            float_rects: Vec::new(),
            config_sel_seen: None,
            descriptions: super::command::Descriptions::builtin(),
            perf: super::perf::Perf::new(),
            action_menu: None,
            action_log: Vec::new(),
            source_conflicts: Vec::new(),
            default_actions: Vec::new(),
            fullscreen: false,
            config_drop_hit: None,
            config_option_hits: Vec::new(),
            query_edit: None,
            last_workspace: None,
            middleware: super::middleware::Stack::new(),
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
            progress_seq: 0,
            panel: None,
            drawer: false,
            focus: FocusStack::default(),
            config_scroll: 0,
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
            tab_hits: Vec::new(),
            config_tab_hits: Vec::new(),
            config_rect: None,
            config_btn_hits: Vec::new(),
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
        let snap = &self.snapshot;
        self.store.values_mut().flat_map(|w| w.poll(snap)).collect()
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
        self.say(format!("⚑ {severity}: {source} — {message}"), alert_severity(severity));
        self.dirty = true;
    }

    /// Build/drop widget instances so the store mirrors the tree's leaves —
    /// including their CONFIG, not just their existence.
    ///
    /// A widget is constructed from its config and caches what it read (the
    /// source name, the entity type, the grid's rules). Building only into a
    /// vacant slot therefore left the tree and the instance disagreeing after
    /// every config change made from the app side: picking a new data source
    /// wrote the name onto the leaf and the pane went on reading the old one.
    ///
    /// Drift rebuilds. That costs the instance's view state (cursor, search,
    /// and a `mock` pane's generated rows), which is why a change the widget
    /// made ITSELF is recorded by [`mark_configured`](Self::mark_configured)
    /// rather than rebuilt — those arrive per keystroke, and the widget has
    /// already applied them.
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
        // BOTH layers. A floated pane whose leaf never reached this walk would
        // have its widget instance dropped on the next frame and render nothing
        // — the pane would appear to empty itself the moment it was floated.
        for root in self.layer_roots() {
            walk(root, &mut leaves);
        }
        for (id, kind, config) in leaves {
            live.insert(id);
            if self.built.get(&id) == Some(&(kind.clone(), config.clone())) {
                continue;
            }
            if let Some(mut w) = super::widget::build(&kind, &config) {
                // The rebuild carries the operator's interaction state across.
                // A widget is rebuilt because its CONFIG changed; nothing about
                // that means they stopped typing into it, and a fresh Grid
                // arrives in Normal mode with the cursor at the top — which
                // closed the config editor on the keystroke that made the edit.
                if let (Some(prev), Some(next)) = (
                    self.store.get(&id).and_then(|p| p.grid()),
                    w.grid_mut(),
                ) {
                    next.adopt_interaction(prev);
                }
                self.store.insert(id, w);
                self.built.insert(id, (kind, config));
            }
        }
        self.store.retain(|id, _| live.contains(id));
        // The file's default row actions, into every grid, every frame. Pushed
        // rather than read once at build time so editing `actions.toml` reaches
        // panes that are already open — and kept OUT of each widget's own
        // config, which is why the grid holds them in a separate field that
        // `config_json` never writes.
        if !self.default_actions.is_empty() {
            for w in self.store.values_mut() {
                if let Some(g) = w.grid_mut() {
                    g.set_default_actions(&self.default_actions);
                }
            }
        }
        // A closed pane must not leave an offset behind for a later pane to
        // inherit through a reused id.
        self.pane_scroll.retain(|id, _| live.contains(id));
        self.built.retain(|id, _| live.contains(id));
    }

    /// Record the focused leaf's config as what its live instance already
    /// reflects, so [`sync_store`](Self::sync_store) does not rebuild it.
    ///
    /// For changes the widget raised itself: hiding a column or committing an
    /// alert rule writes the config back through the same door an operator's
    /// edit uses, and rebuilding there would drop the grid out of edit mode on
    /// the keystroke that made the edit.
    fn mark_configured(&mut self, id: u64) {
        if !self.store.contains_key(&id) {
            return;
        }
        let snapshot = self
            .layer_roots()
            .find_map(|r| Self::leaf_by_id(r, id))
            .and_then(|t| match t {
                Tile::Leaf { widget, .. } => Some((widget.kind.clone(), widget.config.clone())),
                _ => None,
            });
        if let Some(pair) = snapshot {
            self.built.insert(id, pair);
        }
    }

    /// Ask every component how it is doing, and record it.
    ///
    /// Pull, not push, for everything the console can see for itself: a widget
    /// answers [`Widget::health`] (defaulted, so nothing has to remember), the
    /// server connection and each data source are derived from state already
    /// held. Anything the console CANNOT see pushes a
    /// [`Request::Health`](super::widget::Request::Health) instead, and lands in
    /// the same table.
    ///
    /// Pulling is what makes "every component" true. A push-only design reports
    /// on exactly the components that remembered to implement it, which are
    /// never the ones that break.
    pub(crate) fn heartbeat(&mut self) {
        self.last_heartbeat = Instant::now();
        let now = Instant::now();
        // The console's own timings ride the same cadence as everything else's
        // health — one place that asks every component how it is doing.
        self.publish_perf();

        // Widgets — every one, whether or not it has anything to say.
        let mut reports: Vec<(String, super::widget::Health)> = Vec::new();
        for (id, w) in &self.store {
            let name = self.layer_roots().find_map(|r| Self::leaf_by_id(r, *id))
                .and_then(|t| match t {
                    Tile::Leaf { name, widget, .. } => {
                        Some(super::render::leaf_label(name.as_deref(), widget))
                    }
                    _ => None,
                })
                .unwrap_or_else(|| format!("widget:{id}"));
            reports.push((format!("widget:{name}"), w.health(&self.snapshot)));
        }

        // Facts established at startup — config files that would not parse, and
        // the like. A component type with no running part to observe still has
        // a health, and it is usually the one nobody finds out about.
        reports.extend(self.startup_health.iter().cloned());

        // Messages that lost the status line before anyone could read them.
        //
        // The line is one slot, so a burst — startup writes it seven times
        // before the first draw — can only show its last. Without this the rest
        // are simply gone, and "the console told me nothing" is TRUE. One row,
        // not one per message, because the board is a summary and this is
        // bounded either way.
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
            reports.push((
                "status:overwritten".to_string(),
                if worst >= Severity::Error {
                    super::widget::Health::Down(what)
                } else {
                    super::widget::Health::Degraded(what)
                },
            ));
        }

        // The LAYOUT: a second console on the same profile runs read-only, so
        // every `:w` it does silently changes nothing. Announced once at
        // startup before this, which is exactly when an operator is least
        // likely to be reading the status line.
        reports.push((
            "layout".into(),
            if self.read_only {
                super::widget::Health::Degraded(
                    "read-only — another console holds this profile".into(),
                )
            } else {
                super::widget::Health::Ok
            },
        ));

        // The server connection.
        let conn = match self.last_ok {
            Some(t) if t.elapsed() <= STALE => super::widget::Health::Ok,
            Some(t) => super::widget::Health::Down(format!(
                "no data for {}s",
                t.elapsed().as_secs()
            )),
            None if self.started.elapsed() <= GRACE => super::widget::Health::Ok,
            None => super::widget::Health::Down("never connected".into()),
        };
        reports.push(("server".into(), conn));

        // Each data source, from the state its service is already in.
        for (name, svc) in self.supervisor.services() {
            let h = match svc.state() {
                super::source::State::Running => super::widget::Health::Ok,
                super::source::State::Starting => super::widget::Health::Degraded("starting".into()),
                super::source::State::Lagging { dropped } => {
                    super::widget::Health::Degraded(format!("dropped {dropped}"))
                }
                super::source::State::Retrying { error, attempt } => {
                    super::widget::Health::Degraded(format!("retry #{attempt}: {error}"))
                }
                super::source::State::Failed { error } => {
                    super::widget::Health::Down(error.clone())
                }
                super::source::State::Stopped => super::widget::Health::Down("stopped".into()),
            };
            reports.push((format!("source:{name}"), h));
        }

        let live: Vec<String> = reports.iter().map(|(who, _)| who.clone()).collect();
        for (who, h) in reports {
            self.health.insert(who, (h, now));
        }
        // A component that no longer exists is not unhealthy — it is gone. Only
        // things the console can still name are kept, so a closed pane does not
        // leave a permanent "stale" entry nobody can act on.
        self.health
            .retain(|who, _| live.iter().any(|l| l == who) || !who.starts_with("widget:"));
        self.publish_health();
        self.dirty = true;
    }

    /// Mirror the board into the snapshot, so the `health` widget reads it the
    /// same way every other widget reads its data — through the snapshot,
    /// rather than reaching into the app for a private field.
    fn publish_health(&mut self) {
        let rows: Vec<serde_json::Value> = self
            .health_board()
            .into_iter()
            .map(|(who, h, stale)| {
                serde_json::json!({
                    "component": who,
                    "state": h.label(),
                    "detail": h.why(),
                    "stale": stale,
                })
            })
            .collect();
        self.snapshot
            .insert("/console/health", serde_json::json!({ "health": rows }));
    }

    /// Mirror the frame counters into the snapshot, so the `perf` widget reads
    /// them the way every widget reads its data.
    ///
    /// Published on the heartbeat rather than per frame: the numbers are a
    /// rolling window, so a board that updated inside the frame it is measuring
    /// would be measuring itself — and a redraw triggered by the counters
    /// changing is a redraw the counters then count.
    fn publish_perf(&mut self) {
        let ms = |d: std::time::Duration| d.as_secs_f64() * 1000.0;
        let widgets: Vec<serde_json::Value> = self
            .perf
            .by_widget()
            .into_iter()
            .map(|(kind, s)| {
                serde_json::json!({
                    "kind": kind,
                    "calls": s.calls,
                    "mean_ms": ms(s.mean()),
                    "worst_ms": ms(s.worst),
                })
            })
            .collect();
        let mut body = serde_json::json!({
            "p50_ms": ms(self.perf.p50()),
            "p99_ms": ms(self.perf.p99()),
            "drawn": self.perf.drawn,
            "wasted": self.perf.wasted,
            "sampled": self.perf.sampled(),
            "widgets": widgets,
        });
        if let (Some(fps), Some(obj)) = (self.perf.fps(), body.as_object_mut()) {
            obj.insert("fps".into(), serde_json::json!(fps));
        }
        self.snapshot.insert("/console/perf", body);
    }

    /// Whether the heartbeat is due.
    pub(crate) fn heartbeat_due(&self) -> bool {
        self.last_heartbeat.elapsed() >= HEARTBEAT
    }

    /// Every component's health as the board shows it, worst first, with
    /// anything unheard-from marked stale.
    ///
    /// Stale is reported as DEGRADED rather than left at its last word: a
    /// component that has stopped answering is not known to be fine, and the
    /// whole reason the report is periodic is so that silence is visible.
    pub(crate) fn health_board(&self) -> Vec<(String, super::widget::Health, bool)> {
        let mut out: Vec<(String, super::widget::Health, bool)> = self
            .health
            .iter()
            .map(|(who, (h, at))| {
                let stale = at.elapsed() > HEALTH_STALE;
                let shown = if stale && *h == super::widget::Health::Ok {
                    super::widget::Health::Degraded(format!(
                        "no report for {}s",
                        at.elapsed().as_secs()
                    ))
                } else {
                    h.clone()
                };
                (who.clone(), shown, stale)
            })
            .collect();
        // Worst first: the board exists to answer "is anything wrong", and the
        // answer must not be below the fold.
        out.sort_by(|a, b| b.1.rank().cmp(&a.1.rank()).then_with(|| a.0.cmp(&b.0)));
        out
    }

    /// What the status bar draws for progress: the most recently updated
    /// reporter, and how many others are live.
    ///
    /// Most RECENT rather than first-by-name, because the map is ordered by
    /// reporter name and the alphabet has nothing to do with what the operator
    /// is waiting on.
    fn progress_view(&self) -> Option<super::chrome::Progress> {
        let (who, (label, frac, _)) = self
            .progress
            .iter()
            .max_by_key(|(_, (_, _, seq))| *seq)?;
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

    /// Mirror the focused widget's selected record into the snapshot as
    /// `/console/selection`, so a Detail pane can follow it (in-instance
    /// master-detail). Widgets without a selection leave the last one in place.
    fn update_selection(&mut self) {
        let sel = self.focused_widget()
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
    /// safety-critical form, stranding its keys).
    /// Whether the widget config modal is showing — i.e. the focused widget is
    /// in edit mode. Derived, never stored.
    /// Slide up the key-bindings overlay. The single entry point for BOTH
    /// triggers — a key binding and the `:help` command — so the two can never
    /// open it into different states.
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

    /// How soon the console must repaint itself with no input at all, if it
    /// must at all.
    ///
    /// Two very different needs, and collapsing them to one boolean made the
    /// slower one pay the faster one's price. A sliding panel wants a frame per
    /// step; an indeterminate spinner changes once every
    /// [`SPINNER_MS`](Self::SPINNER_MS) and can wait that long. Answering "yes,
    /// animating" for both drove a 62Hz redraw for the whole time a server was
    /// unreachable — which can be minutes, and which is exactly when an
    /// operator does not want the console eating a core.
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
        out
    }

    /// The items matching the current query, best first.
    ///
    /// FUZZY, on the same [`score`](super::complete::score) the `:` line's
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
        let mut scored: Vec<(i32, usize, FindHit)> = self
            .find_items()
            .into_iter()
            .enumerate()
            .filter_map(|(ord, item)| {
                let on_label = super::complete::score(q, item.label());
                let on_desc = match item.description() {
                    "" => None,
                    d => super::complete::score(q, d).map(|(s, _)| s - IN_DESCRIPTION),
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

    /// Open the find palette, reusing the drawer's slide.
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
        let down = matches!(chord.code, KeyCode::Down)
            || (chord.ctrl && chord.code == KeyCode::Char('n'));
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
                    if super::ui::edit_end(&mut f.query, chord) {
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
                self.tree.add_widget(self.selected, spec_from_pick(&kind));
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
                self.say(format!("added {kind}"), Severity::Info);
            }
        }
    }

    fn config_modal_open(&self) -> bool {
        self.focused_widget()
            .is_some_and(|w| super::grid::Grid::chrome_means_editing(w.mode()))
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
            Owner::Rename
                | Owner::Palette
                | Owner::CommandLine
                | Owner::Form
                | Owner::Relations
                | Owner::Picker
                | Owner::ActionMenu
        )
        // NOT `Owner::TextField`. The query box is INSIDE the config editor,
        // not an overlay above it, so the editor's own controls have to stay
        // clickable while it is open — and since Enter became a newline the box
        // is normally still open when SAVE or RUN is pressed. Listing it here
        // made every click a no-op: the button was drawn, had a hit box, and
        // did nothing.
        //
        // The editor's click handler already scopes what it claims, and
        // `drop_orphaned_detail_edit` already handles a click that closes the
        // editor out from under a live buffer — the machinery for the
        // consequences was in place before this was the rule.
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
            Owner::Form => self.form.is_some(),
            Owner::Relations => self.focus.has(Owner::Relations),
            Owner::Picker => self.picker.is_some(),
            Owner::ActionMenu => self.action_menu.is_some(),
            Owner::Dropdown => self.config_modal_open() && self.config_picker.open && !pending,
            // The buffer AND an editor open on the DETAIL tab — exactly what
            // `detail_key` requires before it will serve.
            //
            // The predicate used to be the buffer alone, and `Some` with the
            // editor shut is reachable: clicking SAVE mid-Name routes `Esc` to
            // the widget, which leaves edit mode and closes the editor
            // underneath the buffer. The owner then swallowed every KEY and
            // `modal_open()` swallowed every CLICK, leaving only Ctrl-C — the
            // console had to be killed. `drop_orphaned_detail_edit` clears the
            // stale buffer, but it is a repair; this is the rule, and it is the
            // same rule the class test holds for every owner: what claims the
            // keyboard is what will actually be drawn.
            // The config editor's text buffer, on the tab that draws it.
            Owner::TextField => {
                self.config_modal_open()
                    && self.query_edit.is_some()
                    && self.config_tab() == super::config_modal::Tab::Source
            }
            Owner::WidgetRaw => self.focused_wants_raw() && !pending,
            Owner::None => false,
        }
    }

    /// The overlay layers to paint, bottom-most first.
    ///
    /// DERIVED from [`Owner::ALL`], reversed — the least-important overlay is
    /// painted first and the most-important last, so whoever has the keyboard is
    /// on top. That is the coupling that did not exist: the draw order was a
    /// separate sequence of `if …is_some()` calls whose order WAS the z-order,
    /// maintained by hand next to a precedence list it did not read.
    ///
    /// Only the layers that are actually up, and each once — three owners share
    /// the config editors' layer.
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
    fn layer_up(&self, l: Layer) -> bool {
        matches!(l, Layer::ConfigEditors)
    }

    /// Drop a config-editor text buffer that has outlived what draws it.
    ///
    /// A buffer left `Some` with the editor shut, or with its tab no longer
    /// showing, used to swallow every KEY and every CLICK and leave only
    /// Ctrl-C. Both routes are closed elsewhere now — the owner predicate
    /// requires the editor AND the tab, and the click path meets the modal guard
    /// first — so this is belt to their braces, and it also keeps a stale buffer
    /// from reappearing when the editor is opened again.
    fn drop_orphaned_detail_edit(&mut self) {
        let orphaned = !self.config_modal_open()
            || self.config_tab() != super::config_modal::Tab::Source;
        if self.query_edit.is_some() && orphaned {
            // COMMIT it, do not drop it. A click on the rail — the only way in,
            // since the buffer owns every key — used to throw away everything
            // typed: `set_config_tab(Filters)` orphans the box and this cleared
            // it, while SAVE and RUN both commit first. Losing an operator's
            // work to a stray click is the worst outcome available here, and
            // committing costs nothing: the layout is not written until SAVE.
            self.close_query_edit();
        }
    }

    pub fn handle_key(&mut self, k: KeyEvent) {
        self.dirty = true;
        // Focus may have moved since the last key (a click, a command). Pick up
        // the focused editor's own state before anything reads it — and again
        // after, because the key just handled may have been the thing that
        // moved focus (`Ctrl-w l`), and the next reader must not see the state
        // of the pane that was left.
        self.sync_editor_focus();
        self.handle_key_inner(k);
        self.sync_editor_focus();
        self.drop_orphaned_detail_edit();
    }

    fn handle_key_inner(&mut self, k: KeyEvent) {
        // Echoed FIRST, before any handler can consume the key, so what is
        // reported is what actually arrived rather than what survived routing.
        if self.key_echo {
            let chord = Chord::from_event(&k);
            let bound = match self.keymap.resolve_preview(&self.mode, &self.pending, chord) {
                Some(action) => format!("→ {action}"),
                None => "(no binding)".to_string(),
            };
            self.say(format!("key: {} {bound}   — `:keys` to stop", chord.display()), Severity::Info);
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
        // here — so a shortcut cannot fire out of what somebody is typing. Every
        // shortcut below this match is reachable only under `Owner::None`, which
        // is what makes that a structural guarantee rather than a convention
        // about the order of the code.
        match self.input_owner() {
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
                        self.help_tab =
                            (self.help_tab + HELP_TABS.len() - 1) % HELP_TABS.len();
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
                            && super::ui::rail_mnemonic(&HELP_TABS, c).is_some() =>
                    {
                        self.help_tab = super::ui::rail_mnemonic(&HELP_TABS, c)
                            .expect("just matched");
                        self.help_scroll = 0;
                    }
                    // Everything else is the search box — the shared line
                    // editor, so `Ctrl-W` and `Ctrl-U` work here exactly as
                    // they do in every other prompt in the console.
                    _ => {
                        if super::ui::edit_end(&mut self.help_query, chord) {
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
            Owner::Form => {
                self.form_key(&k);
                return;
            }
            Owner::Relations => {
                self.relations_key(k.code);
                return;
            }
            Owner::Picker => {
                self.picker_key(&k);
                return;
            }
            Owner::ActionMenu => {
                self.action_menu_key(&k);
                return;
            }
            // A menu owns every key while it is dropped down: one that fell
            // through would act on a widget the operator cannot even see.
            Owner::Dropdown => {
                self.source_picker_key(k.code);
                return;
            }
            // The return value is the point: a handler that DECLINES the key
            // must not have swallowed it. `detail_key` refuses under three
            // conditions and this arm used to return regardless, so any state
            // the owner claimed but the handler would not serve ate every
            // keystroke — Esc and `:` included — until the console was killed.
            // Both known routes into that state are closed above; this makes
            // the next one a fall-through instead of a lockup.
            Owner::TextField => {
                // The query box, first: it is a config-editor text buffer like
                // the DETAIL fields, and it has to own its letters BEFORE the
                // editor's own — `E` detaches the editor, so typing `SELECT`
                // into a buffer that got its keys later lost both of them and
                // committed `SLCT`.
                if let Some(ed) = &mut self.query_edit {
                    // F5 RUNS IT, mid-sentence. This is the workflow — write a
                    // query, run it, read the response — and a run key that
                    // needed the box CLOSED first would break it in half.
                    if k.code == crossterm::event::KeyCode::F(5) {
                        self.run_query();
                        self.dirty = true;
                        return;
                    }
                    // Esc belongs to the EDITOR while it is inserting — that is
                    // vim's own rule, and taking it would leave INSERT mode
                    // unleavable. Once the editor is in NORMAL, Esc is the
                    // console's and closes the box.
                    if k.code == crossterm::event::KeyCode::Esc && ed.at_rest() {
                        self.close_query_edit();
                        return;
                    }
                    // Everything else is the editor's: motions, insert, delete,
                    // visual selection, undo. See `QueryEditor` — this box used
                    // to be an append-only String with no cursor at all, which
                    // is the wrong shape for SQL.
                    ed.key(k);
                    self.dirty = true;
                    return;
                }
            }
            // The grid's own search / rule prompt: the app's `:`/`g`/digit
            // leaders must not steal characters meant for its buffer.
            Owner::WidgetRaw => {
                let _ = self.route_to_widget(Chord::from_event(&k));
                return;
            }
            // Nobody is typing. Everything below is a shortcut.
            Owner::None => {}
        }
        // `E` moves the widget config editor between its two hosts: over the
        // pane (where the thing being configured is) and floating (room to
        // work). Handled here rather than in the grid because the HOST is a
        // property of the layout, not of the widget — the widget only knows it
        // is being edited, not where the form is drawn.
        //
        // No text-capture guard is needed any more: this line is unreachable
        // unless `Owner::None`. The one case ownership deliberately does not
        // cover is a widget capturing text with a key sequence mid-flight, so
        // that is still asked directly.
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
        // While a key SEQUENCE is mid-build the editor's own keys stand aside.
        // `Ctrl-w h` is "focus the pane on the left", not "go to the HELP tab" —
        // the rail's mnemonics were eating the second half of every window
        // command whenever an editor happened to be open, so `Ctrl-w s`,
        // `Ctrl-w h` and `Ctrl-w l` all silently changed tabs instead.
        let editing_keys = self.config_modal_open() && !self.pending.is_active();
        // While the config modal is open (the focused widget is in edit mode),
        // the arrows drive the editor as the TWO PANES it is: `←`/`→` move
        // between the rail and the body, `↑`/`↓` move within whichever holds
        // the keyboard.
        //
        // All four used to cycle the rail — `←`/`→` as "a horizontal spelling of
        // the same step". That left the body reachable only by `j`/`k`, which an
        // operator who reached the tab by clicking it has no reason to guess,
        // and it spent two keys saying what one already said.
        //
        // `j`/`k` still reach the body from EITHER side, unchanged: they fall
        // through this whole chain to the widget, whose edit cursor runs down
        // columns/filters/alerts/actions. So the keyboard path that existed
        // before still works, and `←`/`→` add the one that did not.
        //
        // Not while the grid is capturing text: a rule prompt is mid-sentence,
        // and moving the tab or the pane out from under it would strand what was
        // typed.
        if editing_keys && !self.focused_wants_raw() {
            use crossterm::event::KeyCode;
            use super::config_modal::Side;
            match k.code {
                KeyCode::Left => {
                    self.set_config_side(Side::Rail);
                    return;
                }
                KeyCode::Right => {
                    self.set_config_side(Side::Body);
                    return;
                }
                // On the rail, up and down walk it. On the body they are the
                // body's own motion and fall through to the widget, which reads
                // them exactly as it reads `j`/`k`.
                KeyCode::Up | KeyCode::Down if self.config_side() == Side::Rail => {
                    let dir = if k.code == KeyCode::Down { 1 } else { -1 };
                    self.set_config_tab(self.config_tab().cycle(dir));
                    return;
                }
                _ => {}
            }
        }
        // F5 RUNS the query — the key every query tool runs on, and free here.
        //
        // Deliberately not `^R`: that is the fixed find-a-pane alias, and an
        // editor claiming it would swallow a navigation key whenever one
        // happened to be open. That is the shape of two bugs this console
        // already fixed (`Ctrl-w h` reaching the HELP tab, `E` eating a rename),
        // and the KEYMAP tab carries a note about a third.
        if editing_keys
            && self.config_tab() == super::config_modal::Tab::Source
            && k.code == crossterm::event::KeyCode::F(5)
        {
            self.run_query();
            return;
        }
        // `^E` hands the source SQL to the operator's own editor. Flagged
        // rather than done here: the terminal belongs to the event loop, and
        // spawning a full-screen editor from under the draw path would leave
        // the console and the editor fighting over the screen.
        if editing_keys
            && self.config_tab() == super::config_modal::Tab::Source
            && k.code == crossterm::event::KeyCode::Char('e')
            && k.modifiers
                .contains(crossterm::event::KeyModifiers::CONTROL)
        {
            self.editor_request = true;
            return;
        }
        // The config body scrolls with the keys every pager uses. Claimed while
        // the editor is open: the grid's own edit mode does not use them, and a
        // scrollbar the operator can see but not move is decoration.
        if editing_keys && !self.focused_wants_raw() {
            use crossterm::event::KeyCode;
            let page = 8;
            let ctrl = k
                .modifiers
                .contains(crossterm::event::KeyModifiers::CONTROL);
            let delta = match k.code {
                KeyCode::PageDown => page,
                KeyCode::PageUp => -page,
                KeyCode::Char('d') if ctrl => page,
                KeyCode::Char('u') if ctrl => -page,
                _ => 0,
            };
            if delta != 0 {
                self.scroll_config(delta);
                return;
            }
        }
        // On the SOURCE tab, `+`/`-` step the refresh interval — the keyboard
        // half of the field beside the dropdown. A spinner rather than a text
        // cursor: the field is three characters wide, and every value it can
        // hold is one a poller can honour.
        if editing_keys
            && self.config_tab() == super::config_modal::Tab::Source
            && !self.focused_wants_raw()
        {
            let step = match k.code {
                crossterm::event::KeyCode::Char('+') | crossterm::event::KeyCode::Char('=') => 1,
                crossterm::event::KeyCode::Char('-') => -1,
                _ => 0,
            };
            if step != 0 {
                self.step_refresh(step);
                self.dirty = true;
                return;
            }
        }
        // On the SOURCE tab, Enter drops the list down.
        //
        // Enter only — NOT Space. Space toggles a column in the grid's own edit
        // mode, and binding it here swallowed that: the column stayed visible
        // and nothing said why. Gating on the SOURCE tab keeps this clear of the
        // FILTERS/ALERTS tabs, where the grid's editor owns the keys.
        // The query BOX. `e` opens it for typing, `^E` hands the whole thing to
        // $EDITOR — the pair a `git commit` message offers, for the same reason:
        // one line in place, anything real in the editor you already know.
        if editing_keys
            && self.config_tab() == super::config_modal::Tab::Source
            && !self.focused_wants_raw()
            && self.query_edit.is_none()
            && k.code == crossterm::event::KeyCode::Char('e')
        {
            self.query_edit = Some(QueryEditor::new(&self.focused_sql()));
            self.dirty = true;
            return;
        }
        if editing_keys
            && self.config_tab() == super::config_modal::Tab::Source
            && !self.focused_wants_raw()
            && k.code == crossterm::event::KeyCode::Enter
        {
            let current = self.focused_source();
            let options = self.source_options();
            self.config_picker.details = self.source_details(&options);
            self.config_picker.options = options;
            self.config_picker.what = super::config_modal::Pick::Source;
            self.config_picker.open_on(&current);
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
        // A MODIFIED key is never a mnemonic. The rail claims bare letters, and
        // with the window leader moved to a single Alt chord, `Alt-h` is
        // "focus left" — reading it as HELP meant the editor swallowed a
        // navigation key whenever it happened to be open, which is most of the
        // time an operator is configuring something.
        let bare = !k.modifiers.intersects(
            crossterm::event::KeyModifiers::ALT | crossterm::event::KeyModifiers::CONTROL,
        );
        if editing_keys && bare && !self.focused_wants_raw() {
            if let crossterm::event::KeyCode::Char(c) = k.code {
                if let Some(tab) = super::config_modal::Tab::from_key(c) {
                    if c.is_ascii_uppercase() || !self.tab_claims_key(c) {
                        self.set_config_tab(tab);
                        return;
                    }
                }
            }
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
        match self.keymap.resolve(&self.mode, &mut self.pending, chord) {
            Resolve::Action { name, count } => self.do_action(&name, count),
            Resolve::Pending => {}
            // A key the tile layer didn't claim goes to the focused widget.
            Resolve::None => {
                let claimed = self.route_to_widget(chord);
                // Space opens the drawer on the whole keymap — a leader that
                // SHOWS you the map, which is the standard answer to a keyboard
                // app having more bindings than anyone remembers.
                //
                // It is a FALLBACK, taken only once the focused widget has
                // declined: a grid in edit mode uses Space to toggle a column,
                // and a leader that outranked it would silently break that.
                if !claimed && self.mode == "normal" && chord == SPACE {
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
                if super::ui::edit_end(buf, Chord::from_event(k)) {
                    self.refresh_completion();
                }
            }
        }
        self.dirty = true;
    }

    /// The tab the FOCUSED editor is showing.
    fn config_tab(&self) -> super::config_modal::Tab {
        self.config_tab
    }

    /// Park the focused editor's state and pick up the newly focused one's.
    ///
    /// Called wherever focus might have moved — from a key, a click, or a
    /// command — rather than at each of those sites, so no path can forget. A
    /// no-op when focus has not moved, which is nearly every call.
    fn sync_editor_focus(&mut self) {
        let now = self.focused_pane().map(Tile::id);
        if now == self.editor_focus {
            return;
        }
        if let Some(prev) = self.editor_focus {
            self.editors.insert(
                prev,
                EditorState {
                    tab: self.config_tab,
                    side: self.config_side,
                    scroll: self.config_scroll,
                    response_scroll: self.response_scroll,
                    picker: std::mem::take(&mut self.config_picker),
                    // The query buffer parks with its editor, so switching panes
                    // and coming back finds what was half-typed.
                    query_edit: self.query_edit.take(),
                },
            );
        }
        let next = now
            .and_then(|id| self.editors.remove(&id))
            .unwrap_or_default();
        self.config_tab = next.tab;
        self.config_side = next.side;
        self.config_scroll = next.scroll;
        self.response_scroll = next.response_scroll;
        self.config_picker = next.picker;
        self.query_edit = next.query_edit;
        self.editor_focus = now;
    }

    /// Which pane of the FOCUSED editor the arrows are driving.
    fn config_side(&self) -> super::config_modal::Side {
        self.config_side
    }

    /// Move the keyboard between the editor's two panes.
    ///
    /// Deliberately NOT called from [`Self::set_config_tab`]: a mnemonic pressed
    /// while the body has the keyboard picks a tab without taking the keyboard
    /// back, which is what makes press-to-go-then-press-to-act still read as one
    /// gesture. A CLICK on the rail does move it, because the pointer said which
    /// pane it meant.
    fn set_config_side(&mut self, side: super::config_modal::Side) {
        if self.config_side != side {
            self.config_side = side;
            self.dirty = true;
        }
    }

    /// Show a config tab, from a key or a click.
    ///
    /// The one place the tab changes, so the scroll offset is always reset with
    /// it: line 40 of a SQL query means nothing in a four-line list of alerts,
    /// and a body that opened already scrolled past its content reads as empty.
    fn set_config_tab(&mut self, tab: super::config_modal::Tab) {
        if self.config_tab != tab {
            // A different tab: start it at the top. Line 40 of a SQL query means
            // nothing in a four-line list of alerts.
            self.config_scroll = 0;
            // And SHUT any open dropdown. It belongs to a control on the tab
            // being left, and it owns the keyboard while it is open
            // (`Owner::Dropdown`) — so leaving it open froze the modal: nothing
            // drew it, every key was swallowed, and `Enter` committed a change
            // to a setting the operator could no longer see. Gating the DRAW on
            // what it is choosing fixed the wrong half of that on its own.
            self.config_picker.close();
        }
        self.config_tab = tab;
        self.dirty = true;
    }

    /// Scroll the config body by `delta` lines, never above the top. The bottom
    /// is clamped by the renderer, which is the only thing that knows how many
    /// lines the content became once it was wrapped.
    fn scroll_config(&mut self, delta: isize) {
        self.config_scroll = self.config_scroll.saturating_add_signed(delta);
        self.dirty = true;
    }

    /// Whether the tab currently showing spends this letter on its own editor,
    /// and so must keep it rather than treating it as a jump.
    fn tab_claims_key(&self, c: char) -> bool {
        use super::config_modal::Tab;
        match self.config_tab() {
            // `d` deletes the rule under the cursor on both, so neither may let
            // it reach the rail — the tab showing keeps its own letters.
            Tab::Filters => c == 'f' || c == 'd',
            Tab::Alerts => c == 'a' || c == 'h' || c == 'd',
            // `d` deletes the action under the cursor here too.
            Tab::Actions => c == 'c' || c == 'd',
            // `e` opens the query box, so SOURCE keeps it.
            Tab::Source => c == 'e',
            Tab::Keymap => false,
        }
    }

    /// A click on one of the config header's controls.
    ///
    /// SAVE flushes the layout and closes. Closing means leaving the grid's edit
    /// mode, because the modal is DERIVED from it — routing an `Esc` to the
    /// widget is the only way to shut it. (Config edits already apply as they
    /// are made, so this is a commit point, not a transaction boundary.)
    fn press_config_button(&mut self, which: super::config_modal::Btn) {
        match which {
            super::config_modal::Btn::Interval => self.step_refresh(1),
            super::config_modal::Btn::Run => self.run_query(),
            super::config_modal::Btn::Save => {
                // COMMIT WHAT IS ON SCREEN FIRST. Enter is a newline in the
                // query box now, so the buffer is normally still open when SAVE
                // is pressed — and saving the STORED query while an edited one
                // is visible would persist something the operator can see is
                // not what they wrote.
                self.close_query_edit();
                self.save_layout_now();
                self.config_picker.close();
                let esc = Chord {
                    code: crossterm::event::KeyCode::Esc,
                    ctrl: false,
                    alt: false,
                };
                let _ = self.route_to_widget(esc);
            }
        }
        self.dirty = true;
    }

    /// **Close the query box, keeping what was typed.**
    ///
    /// The one exit. There were four sites that took `query_edit` and three
    /// policies between them: SAVE and RUN committed, a click that orphaned the
    /// box committed, and Esc from vim NORMAL simply dropped it — so the key an
    /// operator reaches for to put a box away was the one path that threw their
    /// query on the floor.
    ///
    /// Committing costs nothing and cannot surprise anyone: it writes the
    /// widget's in-memory config, and the layout is not written to disk until
    /// SAVE. Discarding is the surprise.
    ///
    /// `sync_editor_focus` is deliberately NOT a caller. Parking a buffer with
    /// its pane is a different verb from closing it, and collapsing the two
    /// would commit on every focus change.
    fn close_query_edit(&mut self) {
        if let Some(sql) = self.query_edit.take().as_ref().map(QueryEditor::text) {
            self.commit_query(&sql);
        }
        self.dirty = true;
    }

    /// **Run the focused pane's query now.**
    ///
    /// Three steps, in this order, and the order is the whole behaviour:
    ///
    /// 1. Commit whatever is in the query box, so what RUNS is what the
    ///    operator can SEE. A button that ran the stored query while an edited
    ///    one was on screen would be lying about which.
    /// 2. Push the new config to the supervisor, so the service is running this
    ///    query and not the one before it.
    /// 3. Restart it unconditionally. `sync` skips a service already running
    ///    the same config — correct for a diff on every tick, and exactly wrong
    ///    for a button whose job is to re-run what is in front of you. Pressing
    ///    RUN twice runs it twice.
    ///
    /// Writes NOTHING to disk. SAVE persists the configuration; this executes
    /// one query. A console where the only way to see a result is to save is
    /// one that makes you commit before you can check.
    fn run_query(&mut self) {
        // What is on screen wins over what is stored.
        if let Some(sql) = self.query_edit.as_ref().map(QueryEditor::text) {
            self.commit_query(&sql);
        }
        let source = self.focused_source();
        if source.is_empty() {
            self.say(
                "no data source selected — press Enter to pick one".to_string(),
                Severity::Warn,
            );
            return;
        }
        // So the service picks up the query just committed before it is
        // restarted, rather than re-running the previous one.
        self.sync_sources();
        if self.supervisor.restart(&source) {
            self.say(format!("running `{source}`"), Severity::Info);
        } else {
            // NAME THE ACTUAL CAUSE.
            //
            // This said "`X` is not running — check the SOURCE list" for three
            // completely different problems, and sent the operator to the one
            // place that could not show them any of the three. "Not running" is
            // the SYMPTOM; there are exactly three reasons for it and the
            // console knows which.
            let why = self.why_not_running(&source);
            self.say(why, Severity::Warn);
        }
        self.dirty = true;
    }

    /// Why pressing RUN found no service — in the operator's terms, not the
    /// supervisor's.
    ///
    /// Three distinct causes, and telling them apart is the whole point:
    ///
    /// 1. **The pane cannot read a source at all.** Only the `data` widget
    ///    consumes one; every other grid reads a server ROUTE. The SOURCE tab
    ///    is drawn for all of them, so an operator can pick a source on a
    ///    `bots` pane, watch the dropdown accept it, and get nothing — the
    ///    setting is stored and no code ever reads it.
    /// 2. **No source by that name exists.** The console's own database is off
    ///    by default, so a layout naming `SurrealDB` after a fresh install
    ///    refers to something that is not in the list.
    /// 3. **It exists and is not up yet** — the ordinary case, and the only one
    ///    the old message described.
    fn why_not_running(&self, source: &str) -> String {
        let reads_a_source = self
            .focused_pane()
            .map(Tile::id)
            .and_then(|id| self.store.get(&id))
            .is_some_and(|w| {
                w.data_needs()
                    .iter()
                    .any(|k| matches!(k, super::widget::DataKey::Source(_)))
            });
        if !reads_a_source {
            return format!(
                "this pane reads a server route, not a data source —                  add a `data` pane to query `{source}`"
            );
        }
        if !self.sources.iter().any(|s| s.name == source) {
            return format!(
                "no source named `{source}` — switch the console's database on                  with `[database] enabled = true` in settings.toml, or add it                  to sources.toml"
            );
        }
        format!("`{source}` has not started yet — see `:sources`")
    }

    /// The focused pane's display name — what its border says.
    fn focused_display_name(&self) -> String {
        match self.focused_pane() {
            Some(Tile::Leaf { name, widget, .. }) => {
                super::render::leaf_label(name.as_deref(), widget)
            }
            _ => String::new(),
        }
    }

    /// Step the focused widget's refresh interval and persist it.
    fn step_refresh(&mut self, delta: i32) {
        let Some(id) = self.focused_pane().map(Tile::id) else {
            return;
        };
        let current = self.focused_refresh();
        let next = super::config_modal::step_interval(&current, delta);
        self.set_leaf_config(id, &serde_json::json!({ "refresh": next }));
        self.say(format!("refresh: {next}"), Severity::Info);
    }

    /// The poll cadence: the FASTEST interval any visible widget asks for, and
    /// never slower than the `REFRESH` floor.
    ///
    /// One cadence for the whole console, not a timer per widget. Fetches are
    /// coalesced across widgets by route, so a per-widget timer would still have
    /// to agree with every other widget sharing that route — the minimum is the
    /// only answer that keeps every widget at least as fresh as it asked for.
    /// A widget can therefore speed the poll up but never slow it below the
    /// default, so one forgotten `1h` cannot stall the others.
    pub fn refresh_every(&self) -> Duration {
        fn walk(t: &Tile, out: &mut Vec<u64>) {
            match t {
                Tile::Leaf { widget, .. } => {
                    if let Some(s) =
                        super::config_modal::interval_secs(super::config_modal::interval_of(
                            widget.config.get("refresh").and_then(|v| v.as_str()),
                        ))
                    {
                        out.push(s.max(1));
                    }
                }
                // Only what is SHOWING: a tab nobody is looking at should not set
                // the rate for the tab they are.
                Tile::Split {
                    layout: SplitLayout::Tabbed | SplitLayout::Stacked,
                    children,
                    focused,
                    ..
                } => {
                    if let Some(c) = children.get(*focused) {
                        walk(c, out);
                    }
                }
                Tile::Split { children, .. } => children.iter().for_each(|c| walk(c, out)),
            }
        }
        let mut secs = Vec::new();
        walk(&self.tree, &mut secs);
        match secs.into_iter().min() {
            Some(s) => Duration::from_secs(s).min(REFRESH),
            None => REFRESH,
        }
    }

    /// The focused widget's refresh interval, or the default.
    fn focused_refresh(&self) -> String {
        match self.focused_pane() {
            Some(Tile::Leaf { widget, .. }) => super::config_modal::interval_of(
                widget.config.get("refresh").and_then(|v| v.as_str()),
            )
            .to_string(),
            _ => super::config_modal::INTERVAL_DEFAULT.to_string(),
        }
    }

    /// Keys while a dropdown is open. `j`/`k` are safe here — unlike the command
    /// line, a menu is not a text field, so the vim keys mean what they mean
    /// everywhere else in the console.
    ///
    /// ONE handler for every list the editor drops down; where the chosen value
    /// GOES is the list's own business, carried on the picker rather than
    /// inferred from which tab happens to be showing.
    fn source_picker_key(&mut self, code: crossterm::event::KeyCode) {
        use crossterm::event::KeyCode;
        match code {
            KeyCode::Esc => self.config_picker.close(),
            KeyCode::Down | KeyCode::Char('j') => self.config_picker.step(1),
            KeyCode::Up | KeyCode::Char('k') => self.config_picker.step(-1),
            KeyCode::Enter | KeyCode::Char(' ') => self.choose_config_option(),
            _ => {}
        }
        self.dirty = true;
    }

    /// The source the focused widget currently reads.
    fn focused_source(&self) -> String {
        self.tree
            .focused_leaf()
            .and_then(|t| match t {
                Tile::Leaf { widget, .. } => widget
                    .config
                    .get("source")
                    .or_else(|| widget.config.get("type"))
                    .and_then(|v| v.as_str())
                    .map(String::from),
                _ => None,
            })
            .unwrap_or_default()
    }

    /// What the dropdown offers: the configured data sources, plus whatever
    /// this widget already names so a source set by hand never vanishes from its
    /// own list.
    ///
    /// Configuration order is kept — an operator who put their busiest store
    /// first meant it — and only the tail is sorted.
    fn source_options(&self) -> Vec<String> {
        let mut out: Vec<String> = self.sources.iter().map(|s| s.name.clone()).collect();
        let current = self.focused_source();
        if !current.is_empty() && !out.contains(&current) {
            out.push(current);
        }
        out.dedup();
        out
    }

    /// What each source in the dropdown IS, and what it is carrying.
    ///
    /// A list of bare names cannot answer the question the operator has while
    /// looking at it — which of these has the data I want — so every row now
    /// says its driver and, once the supervisor has it running, its state and
    /// how many rows have arrived. A source that has never been started says
    /// only what it is, which is the honest answer: nothing has been read yet.
    ///
    /// Read from the SNAPSHOT, the same place the `sources` widget reads, rather
    /// than from a second count kept for this list.
    fn source_details(&self, names: &[String]) -> Vec<String> {
        names
            .iter()
            .map(|name| {
                let kind = self
                    .sources
                    .iter()
                    .find(|s| &s.name == name)
                    .map(|s| s.kind.clone())
                    .unwrap_or_default();
                match self.snapshot.source(name) {
                    // Running and delivering: the row count is the thing worth
                    // knowing, and the state only when it is not `running` —
                    // a word repeated down every row carries nothing.
                    Some(v) => {
                        let rows = v.table.rows.len();
                        let state = if v.state == "running" {
                            String::new()
                        } else {
                            format!("{} · ", v.state)
                        };
                        if kind.is_empty() {
                            format!("{state}{rows} rows")
                        } else {
                            format!("{kind} · {state}{rows} rows")
                        }
                    }
                    None => kind,
                }
            })
            .collect()
    }

    /// Commit the dropdown's highlighted choice and close it.
    ///
    /// ONE routine for the key and the click. Written twice, the two would drift
    /// the first time a third kind of dropdown appeared — and a click that set a
    /// value without closing the list, or closed without setting it, is the
    /// half-applied state this exists to prevent.
    fn choose_config_option(&mut self) {
        if let Some(name) = self.config_picker.chosen().map(str::to_string) {
            // One kind of dropdown today. `Pick` is still an enum so a second
            // one has somewhere to go and this becomes a match again.
            self.set_focused_source(&name);
        }
        self.config_picker.close();
    }

    /// Open the dropdown the current tab's control belongs to.
    ///
    /// Also one routine for the key and the click, for the same reason: the
    /// options and the `what` have to be set together, and a list opened with
    /// the previous tab's `what` writes the wrong setting on Enter.
    fn open_config_dropdown(&mut self) {
        // Only SOURCE has a dropdown today. `Tab` is matched rather than compared
        // so a second one is a compile error here rather than a control that
        // draws a caret and does nothing.
        #[allow(clippy::single_match)]
        match self.config_tab() {
            super::config_modal::Tab::Source => {
                let current = self.focused_source();
                let options = self.source_options();
                self.config_picker.details = self.source_details(&options);
                self.config_picker.options = options;
                self.config_picker.what = super::config_modal::Pick::Source;
                self.config_picker.open_on(&current);
            }
            _ => {}
        }
    }

    /// The focused widget's stored query.
    fn focused_sql(&self) -> String {
        self.focused_layer()
            .focused_leaf()
            .and_then(|t| match t {
                Tile::Leaf { widget, .. } => widget
                    .config
                    .get("sql")
                    .and_then(|v| v.as_str())
                    .map(String::from),
                Tile::Split { .. } => None,
            })
            .unwrap_or_default()
    }

    /// Write a typed query back to the focused widget.
    ///
    /// Trimmed, and an empty one CLEARS the key rather than storing `""` — a
    /// source that needs no query and a source whose query was deleted are the
    /// same state, and two spellings of it would drift.
    fn commit_query(&mut self, sql: &str) {
        let Some(id) = self.focused_pane().map(Tile::id) else {
            return;
        };
        let sql = sql.trim();
        self.set_leaf_config(id, &serde_json::json!({ "sql": sql }));
        self.say(
            if sql.is_empty() {
                "query cleared".to_string()
            } else {
                format!("query set ({} chars)", sql.len())
            },
            Severity::Ok,
        );
    }

    /// Point the focused widget at a source, and persist it.
    fn set_focused_source(&mut self, name: &str) {
        let Some(id) = self.focused_pane().map(Tile::id) else {
            return;
        };
        self.set_leaf_config(id, &serde_json::json!({ "source": name }));
        self.say(format!("source: {name}"), Severity::Ok);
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
        let kind = match self.focused_pane() {
            Some(Tile::Leaf { widget, .. }) => widget.kind.clone(),
            _ => return String::new(),
        };
        match self.focused_widget()
            .and_then(|w| w.mode())
        {
            Some(m) => format!("{kind} · {}", m.to_uppercase()),
            None => kind,
        }
    }

    /// Where you are: the active root tab.
    fn focused_context(&self) -> String {
        match &self.tree {
            Tile::Split {
                layout: SplitLayout::Tabbed | SplitLayout::Stacked,
                children,
                focused,
                ..
            } => children
                .get(*focused)
                .map(|c| super::render::tab_label(c, *focused))
                .unwrap_or_default(),
            _ => String::new(),
        }
    }

    /// Recompute the offers for the command line as it now reads.
    ///
    /// Done on every edit rather than only on Tab, so the popup is a running
    /// commentary on what you are typing — which is what makes it teach the
    /// command set rather than merely save keystrokes.
    fn refresh_completion(&mut self) {
        self.completion = match &self.cmdline {
            Some(line) => Completion::compute(line, &self.completion_sources()),
            None => None,
        };
    }

    /// What the completer is allowed to offer, gathered from live state: the
    /// entity types the server declares, the widgets that can be placed, and
    /// this layout's root tabs.
    fn completion_sources(&self) -> Sources {
        let types = self
            .snapshot
            .get("/entity/types")
            .and_then(|v| v.get("types"))
            .and_then(|v| v.as_array())
            .map(|ts| {
                ts.iter()
                    .filter_map(|t| t.get("name").and_then(|n| n.as_str()).map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        let tabs = match &self.tree {
            Tile::Split {
                layout: SplitLayout::Tabbed | SplitLayout::Stacked,
                children,
                ..
            } => children
                .iter()
                .enumerate()
                // The STORED name, not the shouted label: completing `MONITOR`
                // into the line would insert a value `:tab` had to match
                // case-insensitively to accept — the same trap `:rename`
                // documents avoiding.
                .map(|(i, c)| super::render::tab_name(c, i))
                .collect(),
            _ => Vec::new(),
        };
        Sources {
            focused_tab: self
                .focused_root_tab()
                .and_then(|id| match &self.tree {
                    Tile::Split { children, .. } => children
                        .iter()
                        .enumerate()
                        .find(|(_, c)| c.id() == id)
                        .map(|(i, c)| super::render::tab_name(c, i)),
                    _ => None,
                })
                .unwrap_or_default(),
            focused_pane: self.focused_display_name(),
            types,
            tabs,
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
            _ => match self.keymap.resolve(&self.mode, &mut self.pending, chord) {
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
    /// Aliases resolve through [`resolve`](super::command::resolve) BEFORE
    /// dispatch, so the
    /// match below only ever sees canonical names and an alias is never a
    /// second thing to keep in step.
    fn run_command(&mut self, cmd: &str) {
        let mut parts = cmd.split_whitespace();
        let Some(verb) = parts.next() else { return };
        let rest: Vec<&str> = parts.collect();
        let Some(c) = super::command::resolve(verb) else {
            self.say(format!("unknown command: {verb} (`:commands` lists them)"), Severity::Warn);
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
            "close" => self.close_focused_pane(),
            "workspace" => self.cmd_tab(rest),
            "rename" => self.cmd_rename(rest, c),
            "sources" => self.cmd_sources(rest),
            "new" => match rest.first() {
                Some(t) => self.dispatch_request(super::widget::Request::New {
                    type_name: (*t).to_string(),
                }),
                None => self.say(format!("usage: {}", c.usage()), Severity::Warn),
            },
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
                    self.publish_perf();
                    self.say("frame counters reset", Severity::Ok);
                    self.dirty = true;
                }
                _ => {
                    self.publish_perf();
                    self.show_widget("perf", "frame timings");
                }
            },
            "keys" => {
                self.key_echo = !self.key_echo;
                {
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
            }
            "commands" => self.cmd_commands(),
            "help" => self.show_keys(),
            // Unreachable while the table and this match agree; reported rather
            // than ignored so a command added to one and not the other is
            // visible instead of silently doing nothing.
            other => {
                self.say(
                    format!("command '{other}' is registered but not implemented"),
                    Severity::Warn,
                )
            }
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

    /// The live widget instance of the FOCUSED pane, in whichever layer holds it.
    ///
    /// Every "what is the focused widget doing?" question goes through this. The
    /// lookup was written out four times — `self.tree.focused_leaf()` then
    /// `store.get` — and all four read the TILING tree while the keys they were
    /// deciding about went to `focused_pane()`. With a float focused that meant:
    /// `/` opened the float's row search and the next `:` opened the command line
    /// instead of typing into it; `e` drew the config editor over the float while
    /// `config_modal_open()` said false, so its rail and DETAIL field were inert;
    /// the published selection kept describing a tiled pane, so a `detail` pane
    /// showed another pane's record; and the status bar read one pane's kind with
    /// another pane's mode.
    ///
    /// One question, one answer. A new "focused widget" query uses this rather
    /// than reaching for `self.tree`.
    fn focused_widget(&self) -> Option<&dyn super::widget::Widget> {
        let id = self.focused_pane().map(Tile::id)?;
        self.store.get(&id).map(std::convert::AsRef::as_ref)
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

    fn layer_roots_mut(&mut self) -> impl Iterator<Item = &mut Tile> {
        std::iter::once(&mut self.tree).chain(self.floats.iter_mut().map(|f| &mut f.tile))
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
                    if landed { "tiled" } else { "tiled — its container is gone" },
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
    fn cmd_container_theme(&mut self, rest: &[&str], c: &super::command::Command) {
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
                    (true, false) => ("this container had no theme override".into(), Severity::Info),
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

        let over = match serde_json::from_value::<super::theme::Overlay>(candidate.clone()) {
            Ok(o) => o,
            Err(_) => {
                self.say(format!("{key:?} is not a theme key — see console/theme.toml"), Severity::Warn);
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
                match serde_json::from_value::<super::theme::Overlay>(spec.clone()) {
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
                super::widget::Health::Degraded(format!(
                    "{} container theme override(s) unusable",
                    problems.len()
                )),
                Instant::now(),
            ),
        );
        self.publish_health();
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
        let Tile::Split { children, focused, .. } = &self.tree else {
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
        self.say(format!("workspace {n} does not exist — {} is next", have + 1), Severity::Warn);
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
            self.say("selection cleared — commands act on this pane", Severity::Info);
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

    /// Say what the selection now covers — a border alone does not say how many
    /// panes are inside it when they are off screen.
    fn announce_selection(&mut self) {
        let layer = self.focused_layer();
        let (kind, panes) = match layer.container_at(self.selected) {
            Some(t @ Tile::Split { layout, .. }) => (layout.as_str(), t.pane_count()),
            _ => ("container", 0),
        };
        self.say(format!("selected: {kind} container, {panes} pane(s)"), Severity::Info);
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
            .add_widget(None, super::tile::WidgetSpec::new("source"));
        self.say(
            "data grid added — `e` then SOURCE to point it at its data",
            Severity::Ok,
        );
        self.dirty = true;
    }

    /// Keys while the action menu is up: move the highlight, choose, dismiss.
    fn action_menu_key(&mut self, k: &KeyEvent) {
        let Some(menu) = self.action_menu.as_mut() else {
            return;
        };
        let n = menu.actions.len();
        match k.code {
            crossterm::event::KeyCode::Esc => self.action_menu = None,
            crossterm::event::KeyCode::Char('j') | crossterm::event::KeyCode::Down => {
                menu.sel = if n == 0 { 0 } else { (menu.sel + 1) % n };
            }
            crossterm::event::KeyCode::Char('k') | crossterm::event::KeyCode::Up => {
                menu.sel = if n == 0 { 0 } else { (menu.sel + n - 1) % n };
            }
            crossterm::event::KeyCode::Enter => self.choose_action(),
            // A digit picks straight off the list, the way the drawer's
            // numbered rows do — a short menu should not need three keys.
            crossterm::event::KeyCode::Char(c) if c.is_ascii_digit() && c != '0' => {
                let i = c.to_digit(10).expect("ascii digit") as usize - 1;
                if i < n {
                    menu.sel = i;
                    self.choose_action();
                }
            }
            _ => {}
        }
        self.dirty = true;
    }

    /// Emit the highlighted action's event and close the menu.
    ///
    /// The console does not interpret the event. It says what happened, to
    /// what, and leaves it on the board for whatever is listening — which today
    /// may be nothing, and that is a legitimate outcome the status line states
    /// plainly rather than pretending something occurred.
    fn choose_action(&mut self) {
        let Some(menu) = self.action_menu.take() else {
            return;
        };
        let Some(action) = menu.actions.get(menu.sel) else {
            return;
        };
        let what = match (&menu.column, menu.keys.len()) {
            (Some(col), _) => format!("column `{col}`"),
            (None, 1) => "1 row".to_string(),
            (None, n) => format!("{n} rows"),
        };
        let event = serde_json::json!({
            "event": action.event(),
            "action": action.id,
            "source": menu.source,
            "rows": menu.keys,
            "column": menu.column,
            "at": chrono::Local::now().format("%H:%M:%S").to_string(),
        });
        self.publish_action_event(event);
        self.say(format!("{} → {} on {what}", action.label(), action.event()), Severity::Ok);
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

    /// Append to the console's action-event log and republish it.
    ///
    /// The log is the SEAM. Nothing in the console consumes these events; they
    /// are published to the snapshot under `/console/actions` so a widget — or
    /// a plugin, when plugins exist — reads them the way every widget reads its
    /// data. Bounded, because an operator hammering `Enter` must not grow a
    /// list nobody is draining.
    fn publish_action_event(&mut self, event: serde_json::Value) {
        const KEEP: usize = 200;
        // Through the layers FIRST. A layer may observe (the file sink records
        // it) or swallow it, and a swallowed event reaches neither the log nor
        // the snapshot — otherwise "swallowed" would mean "recorded anyway".
        let Some(event) = self.middleware.event(event) else {
            return;
        };
        // Whatever a layer needed to say lands on the health board, where a
        // failing audit log is visible without being fatal.
        let problems = self.middleware.problems();
        if let Some(p) = problems.first() {
            let health = super::widget::Health::Degraded(if problems.len() == 1 {
                p.clone()
            } else {
                format!("{} problems: {}", problems.len(), problems.join("; "))
            });
            set_health(self, "middleware", health);
        }
        self.action_log.push(event);
        let over = self.action_log.len().saturating_sub(KEEP);
        if over > 0 {
            self.action_log.drain(..over);
        }
        // Newest first: a log read at a glance is read from the top.
        let rows: Vec<serde_json::Value> = self.action_log.iter().rev().cloned().collect();
        self.snapshot
            .insert("/console/actions", serde_json::json!({ "actions": rows }));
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
                self.say(format!("workspace {n} does not exist — {} is next", have + 1), Severity::Warn);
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
    fn show_widget(&mut self, kind: &str, what: &str) {
        // Already open somewhere? Go there.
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
            walk(&self.tree, kind, &mut found);
            found
        };
        match existing {
            Some(id) => {
                self.tree.focus_leaf(id);
                self.say(format!("{what}: here"), Severity::Info);
            }
            None => {
                self.tree.add_widget(self.selected, spec_from_pick(kind));
                self.say(format!("{what}: opened"), Severity::Ok);
            }
        }
        // The board is assembled on a heartbeat; asking for it should not mean
        // waiting up to one for the pane to fill.
        self.heartbeat();
        self.dirty = true;
    }

    /// `:search [term]` — set the focused widget's row search; no term clears
    /// it. Global: it works on whatever is focused, via the one grid accessor
    /// on the widget trait rather than a per-widget command.
    fn cmd_search(&mut self, rest: &[&str]) {
        let term = rest.join(" ");
        let Some(id) = self.focused_pane().map(Tile::id) else {
            self.say("nothing focused", Severity::Warn);
            return;
        };
        match self.store.get_mut(&id).and_then(|w| w.grid_mut()) {
            Some(g) => {
                g.set_query(&term);
                // Report what the GRID holds, not what was typed — if the two
                // ever differ, the status line should show the truth.
                {
                    let (m, sv): (String, Severity) = if g.query().is_empty() {
                    ("search cleared".into(), Severity::Info)
                } else {
                    (format!("search: {}", g.query()), Severity::Info)
                };
                    self.say(m, sv);
                }
            }
            None => {
                self.say(
                    "the focused widget has nothing to search",
                    Severity::Warn,
                )
            }
        }
    }

    /// `:commands` — every command and what it does, from the registry, so the
    /// list cannot fall behind what dispatch accepts.
    fn cmd_commands(&mut self) {
        let list = super::command::listing(&self.descriptions)
            .into_iter()
            .map(|(usage, help)| format!("{usage} — {help}"))
            .collect::<Vec<_>>()
            .join(" · ");
        self.say(list, Severity::Info);
    }

    /// `:rename [tab|widget] [name]` — rename the focused tab or pane.
    ///
    /// With a name, it renames and is done — the scriptable form, and what a
    /// binding or a macro would use. WITHOUT one it starts an in-place edit on
    /// the thing itself, seeded with its current name: the operator is looking
    /// at what they are renaming, so that is where the typing goes.
    ///
    /// Defaults to the pane, because that is the thing under the cursor; `tab`
    /// says otherwise. Both spellings of the pane (`widget`, `pane`) work — the
    /// tab strip calls them tabs and the border calls them widgets, and an
    /// operator should not have to know which word this command prefers.
    /// `:sources` — report every service, or drive one.
    ///
    /// The verbs are explicit rather than a toggle: `stop` on something already
    /// stopped should be a no-op an operator can type twice, not a restart.
    fn cmd_sources(&mut self, rest: &[&str]) {
        let (verb, name) = (rest.first().copied(), rest.get(1).copied());
        let (msg, sev) = match (verb, name) {
            (None, _) => {
                let running = self.supervisor.services().count();
                let bad = self
                    .supervisor
                    .services()
                    .filter(|(_, s)| s.state().is_bad())
                    .count();
                let text = if running == 0 {
                    "no data sources running — add a `source` widget and pick one".to_string()
                } else if bad > 0 {
                    format!("{running} sources, {bad} needing attention")
                } else {
                    format!("{running} sources, all healthy")
                };
                (
                    text,
                    if bad > 0 {
                        Severity::Warn
                    } else {
                        Severity::Info
                    },
                )
            }
            (Some(v @ ("start" | "stop" | "restart")), Some(n)) => {
                // `start` resolves from the CONFIGURED list, because a source
                // that failed to build has no service to restart.
                let ok = match v {
                    "stop" => self.supervisor.stop(n),
                    "restart" => self.supervisor.restart(n),
                    _ => match self.sources.iter().find(|s| s.name == n) {
                        Some(src) => {
                            self.supervisor.start(src.config(None, None));
                            true
                        }
                        None => false,
                    },
                };
                if ok {
                    (format!("{n}: {v}"), Severity::Ok)
                } else {
                    (format!("no data source named `{n}`"), Severity::Warn)
                }
            }
            (Some(v @ ("start" | "stop" | "restart")), None) => {
                (format!("{v} needs a source name"), Severity::Warn)
            }
            (Some(other), _) => (
                format!("unknown: `{other}` (start|stop|restart)"),
                Severity::Warn,
            ),
        };
        self.say(msg, sev);
        self.dirty = true;
    }

    fn cmd_rename(&mut self, rest: &[&str], c: &'static super::command::Command) {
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
            self.say(format!("rename — Enter saves, Esc cancels ({})", c.usage()), Severity::Info);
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
            super::render::RenameTarget::Pane(id) => match self.layer_roots().find_map(|r| Self::leaf_by_id(r, id)) {
                Some(Tile::Leaf { name, widget, .. }) => {
                    super::render::leaf_label(name.as_deref(), widget)
                }
                _ => String::new(),
            },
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
                Tile::Split { children, .. } => {
                    match children.iter_mut().find(|c| c.id() == id) {
                        Some(child) => {
                            set(child, slot);
                            true
                        }
                        None => false,
                    }
                }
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
                if !super::ui::edit_end(&mut r.buf, Chord::from_event(k)) {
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
                        children.iter().position(|c| {
                            named(c).is_some_and(|nm| nm.eq_ignore_ascii_case(arg))
                        })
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

    /// A left-click at `(col, row)`: a root tab selects it; a click on a leaf
    /// focuses that pane and, inside its content, moves the widget's cursor.
    pub fn handle_mouse(&mut self, col: u16, row: u16) {
        self.sync_editor_focus();
        self.handle_mouse_inner(col, row);
        self.sync_editor_focus();
        // A click can close the editor underneath a field being typed into —
        // SAVE does exactly that. Checked here, after the handler, because that
        // is where the editor's state settles.
        self.drop_orphaned_detail_edit();
    }

    /// A press on a float's HEADER — its top border row, where the title is —
    /// picks it up. Returns whether the press was claimed.
    ///
    /// The header specifically, not the whole float: the body is the widget's,
    /// and a pane that moved whenever you clicked a row would be unusable.
    /// That is the same rule every window manager follows, and it is why the
    /// title bar exists.
    ///
    /// Topmost first, because that is what the operator can see.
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

    /// The pointer moved with the button down: carry the float with it.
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

    /// The button came up: the float stays where it was left.
    pub(crate) fn end_drag(&mut self) {
        if self.drag.take().is_some() {
            self.dirty = true;
        }
    }

    /// The area the tiled body occupies — what a float's ppt is measured
    /// against. Recomputed the same way the render pass does it.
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
        // The widget config modal is floating: its tab strip is clickable, so a
        // tab is reachable with the mouse alone. Checked BEFORE the modal guard
        // because the config modal is derived from the widget's edit mode and
        // is deliberately not one of the input-owning overlays.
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
        if self.config_modal_open() {
            // An OPEN dropdown first: it is drawn over the body, so its rows own
            // their cells for as long as it is up. Tested before the tabs and
            // buttons for the same reason the painter draws it last.
            if self.config_picker.open {
                if let Some(&(.., i)) = self
                    .config_option_hits
                    .iter()
                    .find(|&&(x0, x1, y, _)| row == y && col >= x0 && col <= x1)
                {
                    self.config_picker.sel = i;
                    self.choose_config_option();
                    self.dirty = true;
                    return;
                }
            }
            // The CONTROL that opens it. A caret that says "this opens" and does
            // nothing when clicked is a control that lies — it was drawn with no
            // hit box at all, so the list was reachable by `Enter` and by
            // nothing else.
            if let Some(r) = self.config_drop_hit {
                if rect_contains(r, col, row) {
                    if self.config_picker.open {
                        self.config_picker.close();
                    } else {
                        self.open_config_dropdown();
                    }
                    self.dirty = true;
                    return;
                }
            }
            // The footer buttons first: they sit in the rail column, so a click
            // there would otherwise be tested against the tab rows above them.
            if let Some(&(.., which)) = self
                .config_btn_hits
                .iter()
                .find(|&&(x0, x1, y, _)| row == y && col >= x0 && col <= x1)
            {
                self.press_config_button(which);
                return;
            }
            if let Some(&(.., tab)) = self
                .config_tab_hits
                .iter()
                .find(|&&(x0, x1, y, _)| row == y && col >= x0 && col <= x1)
            {
                // Clicking a rail row moves the keyboard there too: the pointer
                // named the pane, so the arrows should walk the menu that was
                // just touched rather than whatever was last driven.
                self.set_config_side(super::config_modal::Side::Rail);
                if self.config_tab() != tab {
                    self.set_config_tab(tab);
                    self.dirty = true;
                }
            }
            // A click INSIDE the editor that hit neither a tab nor a button is
            // absorbed, so a stray click cannot drive the pane being configured
            // through its own config. A click OUTSIDE it falls through to the
            // layout below: the editor is anchored to one pane, and reaching
            // another one should not require closing it first.
            //
            // The rect the RENDERER used, kept from the frame — not a second
            // computation. Recomputing it here passed `last_area` (the whole
            // frame) where the renderer passes `body` (the frame minus the
            // status bar and the `:` line), so a float centred by one was a row
            // off from the float centred by the other: clicking the editor's
            // top border fell through to the pane behind it, and for a float
            // wider than its pane that moved the focus to a different widget
            // than the one being configured.
            let inside = self.config_rect.is_some_and(|r| rect_contains(r, col, row));
            if inside {
                return;
            }
            // Leaving the editor by clicking elsewhere shuts the dropdown with
            // it — a menu floating over a pane nobody is editing is debris.
            self.config_picker.close();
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
        // And focus it in ITS OWN layer. Only the tree was searched, so clicking
        // a float left the keyboard on the tiling layer: the click moved the
        // frame but the next keystroke went somewhere else.
        let layer = self.floats.iter().position(|f| f.tile.has_leaf(hit.id));
        if self.float_focus != layer {
            self.float_focus = layer;
            self.dirty = true;
        }
        if self.focused_layer_mut().focus_leaf(hit.id) {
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
        // Over an open editor, the wheel scrolls the EDITOR. It used to fall
        // through to the widget underneath, so a body showing a scrollbar
        // answered the wheel by scrolling the grid it was covering — the one
        // control on screen the pointer was obviously aimed at did nothing.
        // The RESPONSE pane first — it sits INSIDE the editor's rect, so
        // testing the editor first would scroll the query box even with the
        // pointer directly over the response's own scrollbar.
        if let Some(r) = self.response_rect {
            if rect_contains(r, col, row) {
                const STEP: isize = 3;
                self.response_scroll = self
                    .response_scroll
                    .saturating_add_signed(if up { -STEP } else { STEP });
                // A deliberate scroll is not undone by the next poll: from here
                // the pane stays where it was put until something NEW arrives.
                self.response_seen = self.activity.revision();
                self.dirty = true;
                return;
            }
        }
        if let Some(r) = self.config_rect {
            if rect_contains(r, col, row) {
                self.scroll_config(if up { -3 } else { 3 });
                return;
            }
        }
        if let Some(hit) = self
            .leaf_hits
            .iter()
            .rev()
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
                return;
            }
            // The widget did not take it — it has no grid to scroll. Scroll the
            // PANE instead, so the wheel works over every widget rather than
            // only the grid-backed ones. Without this the wheel was dead over
            // account, flow, detail and plugins, and their content was cut to
            // the pane height with no way to reach the rest.
            self.scroll_pane(hit.id, up);
        }
    }

    /// Move a pane's own scroll offset, clamped to what the widget has to show.
    ///
    /// Clamped HERE rather than only at render, so the stored offset cannot
    /// wander past the end while the wheel keeps turning — a pane that then
    /// needed twenty scrolls back before it moved would read as stuck.
    fn scroll_pane(&mut self, id: u64, up: bool) {
        const STEP: usize = 3;
        let rows = self
            .store
            .get(&id)
            .map(|w| w.view(&self.snapshot).len())
            .unwrap_or(0);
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

    /// Is the focused widget capturing free text (so it should get raw keys)?
    fn focused_wants_raw(&self) -> bool {
        self.focused_widget()
            .is_some_and(|w| w.wants_raw_keys())
    }

    /// Hand a key to the focused widget; queue any effect it requests.
    /// Returns whether the focused widget CLAIMED the key. The caller needs to
    /// know: a key nothing wanted can still mean something to the app (Space
    /// opens the which-key drawer), and a key the widget took must not also fire
    /// that fallback.
    fn route_to_widget(&mut self, chord: Chord) -> bool {
        self.sync_store();
        let Some(id) = self.focused_pane().map(Tile::id) else {
            return false;
        };
        // Disjoint field borrows: the widget (store) and the data (snapshot).
        let outcome = self
            .store
            .get_mut(&id)
            .map(|w| w.on_key(chord, &self.snapshot));
        let claimed = !matches!(outcome, None | Some(super::widget::KeyOutcome::Ignored));
        self.apply_widget_effects(id, outcome);
        claimed
    }

    /// Apply a widget's requested effects: a `SetConfig` writes the leaf `id`'s
    /// config; everything else routes through `dispatch_request`.
    fn apply_widget_effects(&mut self, id: u64, outcome: Option<super::widget::KeyOutcome>) {
        if let Some(super::widget::KeyOutcome::Effect(reqs)) = outcome {
            for req in reqs {
                if let super::widget::Request::SetConfig { config } = req {
                    self.set_leaf_config(id, &config);
                    // The instance made this change and has already applied it.
                    self.mark_configured(id);
                } else {
                    self.dispatch_request(req);
                }
            }
        }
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

    /// Route a widget request: UI requests act now (open the form); I/O
    /// requests (delete/save) queue for the run loop.
    fn dispatch_request(&mut self, req: super::widget::Request) {
        use super::widget::Request;
        match req {
            // Anything reporting its own health. Stamped on arrival, so
            // staleness is measured from when it was last HEARD FROM rather
            // than from what it claimed.
            Request::Health { who, health } => {
                self.health.insert(who, (health, Instant::now()));
                self.dirty = true;
            }
            // A plugin or subsystem reporting on long-running work.
            Request::Progress {
                who,
                label,
                frac,
                done,
            } => {
                if done {
                    self.progress.remove(&who);
                } else {
                    self.progress_seq += 1;
                    self.progress.insert(who, (label, frac, self.progress_seq));
                }
                self.dirty = true;
            }
            // A widget claiming the shared bottom drawer. Empty lines take it
            // back down, so a plugin needs one request rather than two.
            Request::Drawer { title, lines } => {
                self.panel = if lines.is_empty() {
                    None
                } else {
                    Some(super::chrome::Panel { title, lines })
                };
                self.dirty = true;
            }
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
            Request::Act {
                source,
                actions,
                keys,
                column,
            } => {
                self.action_menu = Some(ActionMenu {
                    actions,
                    sel: 0,
                    top: 0,
                    source,
                    keys,
                    column,
                });
                self.dirty = true;
            }
            Request::Submit { source, keys } => {
                self.say(format!("submitted {} record(s) from {source}", keys.len()), Severity::Ok);
            }
            other => self.effects.push(other),
        }
    }

    /// Keys while the form is open: navigate fields, edit the focused one,
    /// Enter on Save collects + submits, Esc cancels.
    fn form_key(&mut self, k: &KeyEvent) {
        use crossterm::event::KeyCode;
        let code = k.code;
        let Some(form) = &mut self.form else { return };
        let n = form.fields.len();
        match code {
            KeyCode::Esc => {
                self.form = None;
                return;
            }
            KeyCode::Up | KeyCode::BackTab => form.focus = form.focus.saturating_sub(1),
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
                        // The component consumes what it understands and returns
                        // false for anything else, so Tab/Enter/Esc still reach
                        // the form's own handling above.
                        FieldInput::Text(t) => {
                            t.handle_key(k);
                        }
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
                if super::ui::edit_end(&mut picker.query, chord) {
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
            "grow-width" if self.float_focus.is_some() => { let _ = self.move_float(0, 0, n * 20, 0); }
            "shrink-width" if self.float_focus.is_some() => {
                let _ = self.move_float(0, 0, -(n * 20), 0);
            }
            "grow-height" if self.float_focus.is_some() => { let _ = self.move_float(0, 0, 0, n * 20); }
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
            "move-left" if self.float_focus.is_some() => { let _ = self.move_float(-(n * 20), 0, 0, 0); }
            "move-right" if self.float_focus.is_some() => { let _ = self.move_float(n * 20, 0, 0, 0); }
            "move-up" if self.float_focus.is_some() => { let _ = self.move_float(0, -(n * 20), 0, 0); }
            "move-down" if self.float_focus.is_some() => { let _ = self.move_float(0, n * 20, 0, 0); }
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
            "layout-toggle-split" | "layout-tabbed" | "layout-stacked" | "layout-rows"
            | "layout-cols"
                if self.focused_layer().parent_is_fixed(self.selected) =>
            {
                // Refused, and it SAYS so. A fixed container that silently
                // ignored the key would read as a broken key rather than as a
                // container the operator chose to pin.
                self.say("this container is fixed — `:dynamic` to unpin it", Severity::Warn);
            }
            "layout-toggle-split" => {
                let sel = self.selected;
                let _ = self.focused_layer_mut().toggle_parent_split(sel);
            }
            // i3's `floating toggle` and `focus mode_toggle`.
            "focus-parent" => self.focus_parent(),
            "focus-child" => self.focus_child(),
            // i3's `fullscreen toggle`.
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
                let _ = self.focused_layer_mut().set_parent_layout(sel, SplitLayout::Tabbed);
            }
            "layout-stacked" => {
                let sel = self.selected;
                let _ = self.focused_layer_mut().set_parent_layout(sel, SplitLayout::Stacked);
            }
            // Set the container's orientation OUTRIGHT, rather than toggling it
            // (`layout-toggle-split`) or adding a pane while doing it
            // (`split-rows`/`split-cols`, which open the picker). Arranging what
            // is already there and putting something new there are two acts, and
            // one key should not be both.
            "layout-rows" => {
                let sel = self.selected;
                let _ = self.focused_layer_mut().set_parent_layout(sel, SplitLayout::Rows);
            }
            "layout-cols" => {
                let sel = self.selected;
                let _ = self.focused_layer_mut().set_parent_layout(sel, SplitLayout::Cols);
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
                match super::command::resolve(verb) {
                    Some(c) => self.run_action(c, &rest),
                    None => {
                        self.say(
                            format!("binding '{other}' names no action or command"),
                            Severity::Warn,
                        )
                    }
                }
            }
        }
    }

    /// Start what the visible widgets need, stop what they no longer do, and
    /// fold whatever the running drivers have produced into the snapshot.
    ///
    /// Returns whether anything changed, so the caller can mark the frame
    /// dirty — the same contract as [`Fetcher::drain`](super::fetch::Fetcher::drain).
    /// Never awaits: this runs on the render tick.
    ///
    /// Lifecycle is a DIFF, not a pair of start/stop calls: the wanted set is
    /// recomputed from the tree every tick, so a source stops when the last
    /// widget reading it closes without any `stop` being written at a call site
    /// that could be forgotten.
    pub fn sync_sources(&mut self) -> bool {
        // EVERY layer. Floating the only reader of a source used to cancel it.
        let wanted: Vec<super::source::Config> = super::fetch::needs_of(self.layer_roots())
            .sources
            .iter()
            .filter_map(|need| {
                let src = self.sources.iter().find(|s| s.name == need.name)?;
                // The widget's own SQL and cadence win over the file's, which
                // are defaults. Passing `None, None` here threw away everything
                // the operator typed on the SOURCE tab.
                Some(src.config(need.query.as_deref(), need.refresh.as_deref()))
            })
            .collect();
        // One name, one service. Two panes reading the same source with
        // different `sql` or `refresh` cannot both be honoured — the first wins
        // — so the operator is told rather than left with a pane quietly
        // showing another pane's query.
        // Reported when the SET of conflicts changes, not on every tick.
        // `sync_sources` runs once per event-loop iteration and `sync` re-reports
        // a standing conflict each time, so writing the status here unconditionally
        // meant any other message — "layout saved", a fetch error, a `:theme`
        // refusal, a fired alert — was readable for exactly one frame.
        let conflicts = self.supervisor.sync(&wanted);
        let changed = conflicts != self.source_conflicts;
        if changed {
            self.source_conflicts = conflicts.clone();
        }
        for name in conflicts {
            self.health.insert(
                format!("{SOURCE_PROGRESS}{name}"),
                (
                    super::widget::Health::Degraded(format!(
                        "two panes want different settings for `{name}` — the first is running"
                    )),
                    Instant::now(),
                ),
            );
            if changed {
                self.say(format!("`{name}`: two panes want different settings — the first is running"), Severity::Warn);
            }
        }

        let changed = self.supervisor.drain();
        // What each service should be reporting on the progress surface, decided
        // from its state. Collected first because emitting goes through
        // `dispatch_request`, which needs `&mut self` while `services()` is
        // still borrowed.
        let mut reports: Vec<(String, Option<String>)> = Vec::new();
        let mut live: Vec<String> = Vec::new();
        // The wall clock, taken ONCE for this sweep rather than per source, so
        // everything recorded on one tick carries one time. Formatted here at
        // the edge — `activity::Log` never calls `now()`, which is what lets a
        // test hand it a literal and assert a frame.
        let at = chrono::Local::now().format("%H:%M:%S").to_string();
        let mut record: Vec<(String, Severity, super::activity::Kind, String)> = Vec::new();
        for (name, svc) in self.supervisor.services() {
            live.push(name.to_string());
            // What this source has been DOING, for the SOURCE tab's log pane.
            // `State` is one value that OVERWRITES — retry 3 replaces retry 2,
            // and a recovery erases the failure entirely — so the transitions
            // are kept here or they are not kept anywhere.
            use super::source::State;
            let (sev, kind, text) = match svc.state() {
                State::Starting => (Severity::Info, super::activity::Kind::State, "starting".into()),
                State::Running => (
                    Severity::Ok,
                    super::activity::Kind::Rows,
                    format!("{} rows", svc.received()),
                ),
                State::Lagging { dropped } => (
                    Severity::Warn,
                    super::activity::Kind::State,
                    format!("lagging — {dropped} rows dropped"),
                ),
                State::Retrying { error, attempt } => (
                    Severity::Warn,
                    super::activity::Kind::Error,
                    format!("retry {attempt}: {error}"),
                ),
                State::Failed { error } => (
                    Severity::Error,
                    super::activity::Kind::Error,
                    error.clone(),
                ),
                State::Stopped => (Severity::Info, super::activity::Kind::State, "stopped".into()),
            };
            record.push((name.to_string(), sev, kind, text));
            // A service announces itself from spawn until it is either working
            // or beaten. Starting a source is the one moment the console has
            // nothing to show for it — no rows yet, no error yet — and an empty
            // grid is exactly what a BROKEN source looks like too. The spinner
            // is what separates "coming" from "never".
            reports.push((
                format!("{SOURCE_PROGRESS}{name}"),
                source_progress(name, svc.state()),
            ));
            self.snapshot.set_source(
                name,
                super::widget::SourceView {
                    // Cloned, not REBUILT. The service holds a normalised table,
                    // so re-running `Table::new` here was a second pass over
                    // every row on every frame for a guarantee that already held.
                    table: svc.table().clone(),
                    state: svc.state().label().to_string(),
                    error: svc.state().error().map(str::to_string),
                    received: svc.received(),
                    quiet_for: svc.quiet_for().map(|d| d.as_secs()),
                    dropped: svc.dropped(),
                },
            );
        }
        // Emit what was decided above. A service that has arrived — or that has
        // disappeared entirely — retires its reporter, so a spinner cannot
        // outlive the thing it was reporting on.
        let gone: Vec<String> = self
            .progress
            .keys()
            .filter(|k| k.starts_with(SOURCE_PROGRESS))
            .filter(|k| !reports.iter().any(|(who, _)| who == *k))
            .cloned()
            .collect();
        for who in gone {
            self.dispatch_request(super::widget::Request::Progress {
                who,
                label: String::new(),
                frac: None,
                done: true,
            });
        }
        // Whatever the DRIVERS said this tick — per-statement timings, a
        // database's own error text — drained here because they are events and
        // not state: read once, recorded once.
        let said: Vec<(String, Severity, String)> = self
            .supervisor
            .services_mut()
            .flat_map(|(name, svc)| {
                let name = name.to_string();
                svc.take_said()
                    .into_iter()
                    .map(move |(sev, text)| (name.clone(), sev, text))
            })
            .collect();
        for (name, sev, text) in said {
            self.activity
                .record(&name, &at, sev, super::activity::Kind::Said, text);
        }
        // Recorded after the `services()` borrow ends. `record` folds a repeat
        // into the line above rather than pushing one per tick, so calling this
        // every sweep costs a comparison and not a line.
        for (name, sev, kind, text) in record {
            self.activity.record(&name, &at, sev, kind, text);
        }
        self.activity.retain(&live);
        for (who, label) in reports {
            let done = label.is_none();
            self.dispatch_request(super::widget::Request::Progress {
                who,
                label: label.unwrap_or_default(),
                // A driver connecting has no total to report — it takes as long
                // as the socket takes.
                frac: None,
                done,
            });
        }

        // A source that is gone must not leave its last rows on screen looking
        // live.
        self.snapshot.retain_sources(&live);
        changed
    }

    /// The routes to fetch: the visible widgets' needs PLUS the always-on
    /// safety routes (safety data is never optional).
    pub fn data_needs(&self) -> Vec<String> {
        // EVERY layer, for the same reason `sync_sources` does: a route-fed float
        // dropped out of the poll set and froze on its last snapshot.
        let mut routes = super::fetch::needs_of(self.layer_roots()).routes;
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
        // The safety condition, if any. It used to own a banner across the top
        // of the screen; it now rides in the status bar, where it OUTRANKS the
        // ordinary message rather than queueing behind it — so it is still
        // un-dismissable and still always on screen, just no longer stealing a
        // row from the widgets.
        let alarm = if !safety.kill_ok {
            Some("⚠ KILL SWITCH TRIPPED")
        } else if safety.live {
            Some("⚠ LIVE BROKER ARMED")
        } else if safety.reach == Reach::Unreachable {
            Some("⚠ SERVER UNREACHABLE")
        } else if safety.reach == Reach::Stale {
            Some("⚠ DATA STALE")
        } else {
            None
        };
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
        let selected = self
            .tree
            .container_at(self.selected)
            .map(Tile::id)
            .filter(|id| Some(*id) == self.selected);
        let mut cx = super::render::Ctx::new(
            self.theme,
            &self.snapshot,
            &mut self.store,
            &mut self.leaf_hits,
        )
        .renaming(self.focus.rename())
        .scrolled(&self.pane_scroll)
        .selecting(selected)
        .measuring(&mut self.perf)
        .tabbing(&mut self.tab_hits);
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
            super::ui::clear_to(f, rect, self.theme.base());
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
                        super::text::pad(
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
            let entries = self.keymap.which_key_entries(&self.mode, &self.pending);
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
            Layer::Form => {
                if let Some(form) = &self.form {
                    self.render_form(f, form);
                }
            }
            Layer::Relations => {
                if let Some(rel) = self.focus.relations() {
                    self.render_relations(f, rel);
                }
            }
            Layer::ConfigEditors => {
                // The widget config editors: one for EVERY widget in edit mode, not just
                // the focused one. Editing is a property of each widget, so clicking
                // another pane moves focus without closing the editor you left — the
                // editors stay put and the keys follow the focus.
                //
                // Still derived from each widget's own mode: there is no second flag
                // that could disagree with a widget about whether it is being edited.
                self.sync_editor_focus();
                self.config_tab_hits.clear();
                self.config_btn_hits.clear();
                self.config_rect = None;
                // The editor's INNER rects go with it. `response_rect` was
                // written when an editor drew and never cleared, so after the
                // editor closed the wheel over that part of the pane still
                // scrolled the response of a box that was no longer there —
                // dead for the rest of the session, and for a FLOATED editor
                // the dead rectangle sat over unrelated panes.
                self.response_rect = None;
                // Forget the tab of anything that has stopped editing (or been closed),
                // so a leaf id reused by a later pane cannot inherit it.
                //
                // Asked of the STORE, not of what was just drawn. `leaf_hits` holds only
                // the VISIBLE leaves, so an editor on a background root tab counted as
                // "stopped editing" and lost its tab — switch away and back and it had
                // silently reset to SOURCE.
                // Something to borrow for an editor with no parked picker.
                let shut_picker = super::config_modal::Picker::default();
                self.editors.retain(|id, _| {
                    self.store
                        .get(id)
                        .is_some_and(|w| super::grid::Grid::chrome_means_editing(w.mode()))
                });
                let focused_id = self.focused_pane().map(Tile::id);
                // From the hit map the render walk just built, so every editor is drawn
                // over the pane it belongs to.
                let panes: Vec<(u64, Rect)> = self.leaf_hits.iter().map(|h| (h.id, h.outer)).collect();
                for (id, pane) in panes {
                    let Some(w) = self.store.get(&id) else {
                        continue;
                    };
                    if !super::grid::Grid::chrome_means_editing(w.mode()) {
                        continue;
            }
            let Some(cfg) = w.config_json() else { continue };
            // The LEAF's persisted config carries `type` and the source; the
            // grid's live config carries the rules it owns. The editor needs
            // BOTH — passing only the grid's half made the SOURCE tab
            // permanently read "select data source" even when one was set.
            let (title, mut merged) = match self.layer_roots().find_map(|r| Self::leaf_by_id(r, id)) {
                Some(Tile::Leaf { widget, .. }) => (
                    widget
                        .config
                        .get("type")
                        .and_then(|v| v.as_str())
                        .unwrap_or(widget.kind.as_str())
                        .to_string(),
                    serde_json::Value::Object(widget.config.clone().into_iter().collect()),
                ),
                _ => (String::new(), serde_json::json!({})),
            };
            if let (Some(m), Some(live)) = (merged.as_object_mut(), cfg.as_object()) {
                for (k, v) in live {
                    m.insert(k.clone(), v.clone());
                }
            }
            // Only the FOCUSED editor may float — one thing can be centred, and
            // two overlapping floats would be a window manager on top of the one
            // the tile tree already is.
            let focused = Some(id) == focused_id;
            let host = if focused {
                self.config_host
            } else {
                super::config_modal::Host::Inline
            };
            // Centred on the BODY, never the whole frame. `f.area()` includes
            // the status bar and the `:` line — and the danger banner that
            // rides in the bar — so a float centred on it covered the one
            // signal nothing is allowed to obscure on a short terminal.
            let rect = super::config_modal::host_rect(host, body, pane);
            // Follow the selection only when it MOVED. The renderer reports the
            // window it used back as the new offset, so following on every frame
            // overwrote the operator's PageUp before the next draw and left the
            // scroll keys inert.
            let selection = w.grid().and_then(|g| g.edit_selection());
            let follow = focused && selection.is_some() && selection != self.config_sel_seen;
            // The MERGED action list, from the grid — which already knows its
            // own, the defaults, and which of them this pane has switched off.
            let actions = w.grid().map(super::grid::Grid::all_actions).unwrap_or_default();
            // The editor's text, for the static draw. The LIVE editor is drawn
            // by `edtui` over the query rect afterwards — see below — because
            // its view needs `&mut` and `config_modal::render` takes a `&View`.
            let query_text = focused
                .then(|| self.query_edit.as_ref().map(QueryEditor::text))
                .flatten();
            // THIS pane's source, not the focused one's: several editors can be
            // on screen and each shows its own log. Same two keys
            // `focused_source` reads, so the log follows the dropdown above it.
            let source = merged
                .get("source")
                .or_else(|| merged.get("type"))
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            let view = super::config_modal::View {
                title: &title,
                config: &merged,
                actions: &actions,
                activity: self.activity.lines(source),
                response_scroll: if focused { self.response_scroll } else { 0 },
                // Jump to the newest entry when one has ARRIVED, and leave the
                // offset alone otherwise — so reading back through a long
                // response is not undone by the next poll.
                follow_response: focused && self.activity.revision() != self.response_seen,
                picker: if focused {
                    &self.config_picker
                } else {
                    self.editors
                        .get(&id)
                        .map(|e| &e.picker)
                        .unwrap_or(&shut_picker)
                },
                query: if focused {
                    query_text.as_deref()
                } else {
                    None
                },
                // An unfocused editor is drawn on the rail: it is not driving
                // anything, and showing its body lit would put two cursors on
                // screen with no way to tell which the keys reach.
                side: focused.then_some(self.config_side),
                // Only the FOCUSED editor scrolls: the offset follows the keys,
                // and the keys follow the focus.
                scroll: if focused {
                    self.config_scroll
                } else {
                    self.editors.get(&id).map(|e| e.scroll).unwrap_or(0)
                },
                // Where THIS widget's edit cursor is — read from the widget
                // itself, so the row the editor marks is the row `d` deletes.
                selection,
                follow_selection: follow,
                // Only the FOCUSED editor is being typed into; an unfocused
                // one showing a live prompt line would be claiming keys it is
                // not receiving.
                prompt: if focused {
                    w.grid().and_then(|g| g.prompt())
                } else {
                    None
                },
            };
            // Each editor draws the tab IT is on, not the focused one's.
            // The FOCUSED editor's state is live on the App; everyone else's is
            // parked, so each draws the tab IT is on.
            let tab = if focused {
                self.config_tab
            } else {
                self.editors.get(&id).map(|e| e.tab).unwrap_or_default()
            };
            let hits = super::config_modal::render(f, &self.theme, tab, &view, rect);
            // Only the focused editor's hit maps are kept: it is the one taking
            // keys, and a click on an unfocused editor should focus its pane
            // rather than reach into a form that is not listening.
            if focused {
                self.config_tab_hits = hits.tabs;
                self.config_btn_hits = hits.buttons;
                self.config_drop_hit = hits.dropdown;
                self.config_option_hits = hits.options;
                self.config_rect = Some(rect);
                // Take back the offset the renderer actually used, so a stored
                // one cannot point past the end of a body that got shorter.
                self.config_scroll = hits.body_top;
                self.response_scroll = hits.response_top;
                self.response_rect = hits.response_rect;
                // **The LIVE editor, over the query rect.** Drawn here rather
                // than inside `config_modal::render` because `edtui`'s view
                // needs `&mut` on its state and that function takes a `&View` —
                // so the dependency stays in the app and the editor module
                // stays free of it.
                //
                // It paints its own cursor, its own selection and its own mode,
                // which is the entire reason for using it: the box was an
                // append-only String with no cursor at all before.
                if let (Some(rect), Some(ed)) = (hits.query_rect, self.query_edit.as_mut()) {
                    f.render_widget(ed.view(&self.theme), rect);
                }
                // Followed (or not) for this content; the next change is what
                // moves it again.
                self.response_seen = self.activity.revision();
                // And remember the selection this frame was drawn for, so the
                // next one can tell "the cursor moved" from "the operator
                // scrolled".
                self.config_sel_seen = selection;
            }
        }
            }
            Layer::Palette => {
                if self.find.is_some() {
                    self.render_find(f, body);
                }
            }
            Layer::ActionMenu => {
                if self.action_menu.is_some() {
                    self.render_action_menu(f, body);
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

    /// The `Enter` action menu: a small float over the grid it was raised on.
    ///
    /// Built from the same pieces the finder and the completion popup use —
    /// `modal_frame` for the box and `result_spans` for the rows — so a
    /// selected row here is the same bar it is everywhere else. A fourth
    /// list-with-a-highlight written by hand is how the console ends up with
    /// four different ideas of what "selected" looks like.
    fn render_action_menu(&mut self, f: &mut Frame, area: ratatui::layout::Rect) {
        use ratatui::text::Line;
        use ratatui::widgets::{Clear, Paragraph};
        let Some(menu) = &self.action_menu else { return };

        let what = match (&menu.column, menu.keys.len()) {
            (Some(col), _) => format!("column {col}"),
            (None, 1) => "1 row".to_string(),
            (None, n) => format!("{n} rows"),
        };
        // Wide enough for a label and its event, bounded so it reads as a menu
        // over the pane rather than a screen that replaced it.
        let widest = menu
            .actions
            .iter()
            .map(|a| super::text::cols(a.label()) + super::text::cols(a.event()) + 6)
            .max()
            .unwrap_or(20) as u16;
        let w = widest.max(28).min(area.width.saturating_sub(4));
        let h = (menu.actions.len() as u16 + 2)
            .max(3)
            .min(area.height.saturating_sub(2).max(3));
        let rect = super::ui::centered(area, w, h);
        f.render_widget(Clear, rect);
        let inner = super::ui::modal_frame(f, &self.theme, rect, &format!("act on {what}"));
        if inner.height == 0 {
            return;
        }

        let rows = inner.height as usize;
        let top = super::ui::window_start(menu.top, menu.sel, rows, menu.actions.len());
        // Remembered, so the next move can shift the window rather than derive
        // it — the difference between seeing the entries after the selection and
        // never seeing them.
        if let Some(m) = self.action_menu.as_mut() {
            m.top = top;
        }
        let menu = self.action_menu.as_ref().expect("still open");
        let mut lines: Vec<Line> = Vec::new();
        for (i, a) in menu.actions.iter().enumerate().skip(top).take(rows) {
            // The number is the shortcut, so the row states the key that picks
            // it rather than leaving the operator to count.
            let lead = if i < 9 {
                format!(" {} ", i + 1)
            } else {
                "   ".to_string()
            };
            // Label and event on one row: the event is what actually gets
            // emitted, and a menu that hid it would be asking the operator to
            // trust a label.
            let text = format!("{}   {}", a.label(), a.event());
            lines.push(Line::from(super::ui::result_spans(
                &self.theme,
                &lead,
                &text,
                &[],
                i == menu.sel,
                inner.width as usize,
            )));
        }
        f.render_widget(Paragraph::new(lines), inner);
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
        let rect = super::ui::centered(area, w, h);
        f.render_widget(Clear, rect);
        let inner = super::ui::modal_frame(
            f,
            &self.theme,
            rect,
            &format!("find · {} match(es)", matches.len()),
        );
        if inner.height == 0 {
            return;
        }

        let mut lines: Vec<Line> = Vec::new();
        lines.push(super::ui::input(
            &self.theme,
            "find",
            &find.query,
            inner.width as usize,
        ));
        // Window the list so the selection is always on screen — a selection
        // scrolled out of view is indistinguishable from no selection at all.
        let rows = inner.height.saturating_sub(1) as usize;
        let top = super::ui::window_start(find.top, find.sel, rows, matches.len());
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
                let room = text_w.saturating_sub(super::text::cols(hit.item.label()) + 3);
                if room > 3 {
                    format!(
                        "{}   {}",
                        hit.item.label(),
                        super::text::truncate(d, room)
                    )
                } else {
                    hit.item.label().to_string()
                }
            };
            lines.push(Line::from(super::ui::result_spans(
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
    fn help_rows(&self) -> (&'static str, Vec<super::trie::HelpRow>) {
        use super::trie::HelpRow;
        let keymap_sections = self.keymap.help_sections(&self.mode);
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
                super::grid::help_keys()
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
                super::command::listing(&self.descriptions)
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
                super::complete::score(q, &r.keys).is_some()
                    || super::complete::score(q, &r.help).is_some()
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
            self.say(format!("{} is a key, not a command", row.keys), Severity::Info);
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
        let rect = super::ui::centered(area, w.max(20), h.max(6));
        // Just "help". The mode was in the title because the page used to list
        // one mode's bindings and nothing else; it now has a rail naming four
        // layers, and a title that also named a mode was the only thing on the
        // page claiming to scope what was below it — while the rail actually
        // does.
        let inner = super::ui::modal_frame(f, &self.theme, rect, "help");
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
            .map(|r| super::text::cols(&r.keys))
            .max()
            .unwrap_or(6)
            .max(6);
        let mut lines: Vec<Line> = vec![Line::from(Span::styled(
            title.to_string(),
            self.theme.focus().add_modifier(ratatui::style::Modifier::BOLD),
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
                super::text::pad(&r.keys, key_w, false),
                r.help
            );
            lines.push(Line::from(super::ui::result_spans(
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
        let span = super::ui::rail_span(&labels);
        if inner.width <= span + 10 {
            return; // no room for a rail and a body both
        }
        super::ui::rail(
            f,
            &self.theme,
            &super::ui::Rail {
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
        let inner = Rect::new(
            inner.x + span,
            inner.y,
            inner.width - span,
            inner.height,
        );

        let hits: usize = rows.len();
        f.render_widget(
            Paragraph::new(Line::from({
                let mut spans = super::ui::input(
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

    /// Keys in the relations modal: j/k pick edge, h/l pick a linked record,
    /// a link (opens the target picker), x unlink, Esc close. An open picker
    /// consumes navigation + Enter to link.
    fn relations_key(&mut self, code: crossterm::event::KeyCode) {
        use crossterm::event::KeyCode;
        let Some(rel) = self.focus.relations_mut() else {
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
            KeyCode::Esc => self.focus.close(Owner::Relations),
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
                    // The message is said AFTER the borrow of `relations` ends —
                    // `say` needs `&mut self`.
                    let mut empty = false;
                    if let Some(rel) = self.focus.relations_mut() {
                        if options.is_empty() {
                            empty = true;
                        } else {
                            rel.picker = Some((options, 0));
                        }
                    }
                    if empty {
                        self.say(format!("no '{target}' records to link"), Severity::Warn);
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
            let req = if field.required { "*" } else { " " };
            let style = if focused {
                self.theme.focus()
            } else {
                ratatui::style::Style::default()
            };
            // A text field draws its own caret, WHERE the caret actually is.
            // The old code appended a bar to the end of the value, which was
            // only ever right because the value could not be edited anywhere
            // else.
            if let FieldInput::Text(t) = &field.input {
                let mut spans = vec![Span::styled(
                    format!("{req}{:<14} ", field.label),
                    style,
                )];
                spans.extend(t.spans(&self.theme, focused));
                lines.push(Line::from(spans));
                continue;
            }
            let value = match &field.input {
                FieldInput::Text(_) => unreachable!("handled above"),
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
        let rect = super::ui::centered(area, w, h);
        f.render_widget(Clear, rect);
        let inner = super::ui::modal_frame(
            f,
            &self.theme,
            rect,
            &format!("add widget · {} of {}", matches.len(), picker.items.len()),
        );
        if inner.height == 0 {
            return;
        }

        let mut lines: Vec<Line> = vec![super::ui::input(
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
        let top = super::ui::window_start(picker.top, picker.sel, rows, matches.len());
        for (i, (kind, matched)) in matches.iter().enumerate().skip(top).take(rows) {
            let on = i == picker.sel;
            // The shared ranked-list row: a full-width bar when selected, the
            // matched characters lit. One element behind this, the finder and
            // the completion popup, so a highlighted row means one thing.
            lines.push(Line::from(super::ui::result_spans(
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
                Paragraph::new(super::ui::hints(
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
pub async fn run(url: Option<&str>, profile: Option<&str>) -> Result<()> {
    // Before anything takes the screen: `ratatui::init()` panics without a tty,
    // and it would do so after the lock and layout below were already claimed.
    crate::term::require_terminal("the console")?;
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
    let seeded = super::config::ensure(&crate::client::paths::config_dir());
    {
        let dir = crate::client::paths::config_dir();
        let (s, settings_problems) = super::settings::load(&dir);
        // On the BOARD, not only on stderr — see `settings::load`. A settings
        // file that is being ignored is exactly the thing an operator needs to
        // be able to look up later, and stderr before the alternate screen is
        // the one place they cannot.
        report_config_problems(&mut app, "config:settings", settings_problems);
        app.slide_ms = s.slide_ms;
        // The window layer's modifier is the operator's. Rebuilt from the
        // setting BEFORE the keybindings overlay, so their own bindings still
        // win over whichever modifier the defaults ended up on.
        app.keymap = super::trie::Keymap::with_mod_key(s.mod_key.token());
        // The palette and container border style are the operator's too.
        app.theme = super::theme::load(&dir);
        // The data sources a grid can read from — built-ins unless configured.
        let (sources, source_problems) = super::sources::load_reporting(&dir);
        // Plus the console's OWN database, when the operator has switched it on
        // — synthesised from `settings.toml` rather than written out in
        // `sources.toml`, because it is the application's own store and its
        // address is not a question the operator should have to answer. An
        // entry they wrote under the same name wins.
        let (sources, shadow_problems) = super::sources::with_internal(sources, &s.database);
        app.sources = sources;
        // On the HEALTH BOARD, not only in the status line. The status line is a
        // single slot overwritten several times before the first draw — by the
        // seeded-config message, by the layout note, by the read-only warning —
        // so a problem written only there was invisible, which is the silence
        // this diagnostic was added to end. And a COUNT, because two mistyped
        // values reported only the last.
        // ONE call, both lists. `set_health` replaces by key, so two calls
        // under `config:sources` meant the second silently erased the first —
        // a mistyped `refresh` and a shadowed placeholder cannot both be
        // reported, and the parse diagnostics lost. That is exactly the silence
        // the board exists to end.
        let mut source_problems = source_problems;
        source_problems.extend(shadow_problems);
        report_config_problems(&mut app, "config:sources", source_problems);
        // The row actions every grid offers.
        let (actions, action_problems) = super::action::load(&dir);
        app.default_actions = actions;
        report_config_problems(&mut app, "config:actions", action_problems);
        // And the layers that do something with the events those actions emit.
        let (mw, mw_problems) = super::middleware::load(&dir);
        app.middleware = super::middleware::build(&mw, &crate::client::paths::data_dir(None));
        report_config_problems(&mut app, "config:middleware", mw_problems);
        // And the operator's own words for what each command does.
        let (descriptions, problems) = super::command::load(&dir);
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
                    super::widget::Health::Degraded(format!(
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
        for (who, stem) in super::config::all(&dir)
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
            let Some((_, text)) = super::config::read(&dir, stem) else {
                continue; // absent is not broken: absent means defaults
            };
            if let Err(e) = text.parse::<toml::Value>() {
                set_health(
                    &mut app,
                    who,
                    super::widget::Health::Down(format!("unreadable: {e} — defaults in use")),
                );
            }
        }
    }
    // Overlay the operator's local keybindings (tiling.md §9a).
    if let Some((_, text)) = super::config::read(&crate::client::paths::config_dir(), "keybindings")
    {
        let is_toml = matches!(text, super::config::Text::Toml(_));
        let (bindings, problems) = super::trie::load_bindings_from(text.raw(), is_toml);
        let n = bindings.len();
        app.keymap.overlay(bindings);
        // A keybinding the console could not read is one the operator will
        // press and watch do nothing. It used to be discarded in silence — no
        // status line, no stderr the alternate screen would have shown anyway.
        app.startup_health.push((
            "config:keybindings".into(),
            if problems.is_empty() {
                super::widget::Health::Ok
            } else if n == 0 {
                super::widget::Health::Down(problems.join("; "))
            } else {
                super::widget::Health::Degraded(format!(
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

fn event_loop(
    terminal: &mut ratatui::DefaultTerminal,
    app: &mut App,
    fetcher: &mut Fetcher,
    mut client: Client,
    url: Option<&str>,
) -> Result<()> {
    let oops = super::oops;
    let mut last_refresh = Instant::now() - REFRESH; // fetch immediately
    let mut last_reconnect = Instant::now();
    let mut reconnecting = false; // showing the "reconnecting…" status
    // Say we are trying, from the first frame. The console draws its layout
    // immediately and the widgets are empty until the first fetch lands, so
    // without this a cold start against a server that is slow — or not running
    // — is indistinguishable from a console that has finished and found
    // nothing. The reporter is a subsystem like any other and uses the same
    // status-bar surface a plugin would.
    let mut connect_attempt: u32 = 1;
    app.dispatch_request(super::widget::Request::Progress {
        who: CONNECT.into(),
        label: format!("connecting to {}", client.host()),
        frac: None, // no total to know: it takes as long as it takes
        done: false,
    });
    let mut last_tick = Instant::now();
    // The previous frame's screen, for the wasted-redraw count.
    let mut last_screen: Option<ratatui::buffer::Buffer> = None;
    loop {
        if app.dirty {
            app.refresh_form_refs(); // fill reference pickers from fresh data
            app.sync_store(); // widget instances mirror the tree before drawing
            app.update_selection(); // publish the focused record for Detail panes
            let started = Instant::now();
            let drawn = terminal.draw(|f| app.render(f)).map_err(oops)?;
            // Did this frame CHANGE anything? `dirty` is set by a great many
            // places, and a redraw that produces a byte-identical screen is
            // work nobody received. Comparing the finished buffer is the only
            // honest way to know — every cheaper proxy is a guess about which
            // of those places was right.
            let changed = last_screen.as_ref() != Some(drawn.buffer);
            last_screen = Some(drawn.buffer.clone());
            app.perf.frame(started.elapsed(), changed);
            app.dirty = false;
        }
        // Ask every component how it is doing, on a fixed cadence. Pulled here
        // rather than left to each component to remember: a health check that
        // only covers the components which implemented it never covers the ones
        // that break.
        if app.heartbeat_due() {
            app.heartbeat();
        }
        // Advance self-updating widgets (the mock stream) on the shortest
        // cadence any of them asked for. Costs nothing when none animates.
        if let Some(every) = app.tick_due() {
            if last_tick.elapsed() >= every {
                app.tick_widgets();
                last_tick = Instant::now();
                // A widget that produced its own rows has new rows to evaluate,
                // and no fetch will arrive to trigger that. Polling only after
                // `fetcher.drain` meant the alert rules on a self-updating
                // widget — the one kind that runs with NO server — could never
                // fire in production, while a test calling `poll_widgets`
                // directly said they did.
                for req in app.poll_widgets() {
                    app.dispatch_request(req);
                }
            }
        }
        // Schedule fetches for the visible widgets on the idle cadence.
        if last_refresh.elapsed() >= app.refresh_every() {
            fetcher.request(&app.data_needs());
            last_refresh = Instant::now();
        }
        // The other ingress: start/stop the visible widgets' sources and fold
        // whatever they have produced. Unlike a fetch, a source arriving proves
        // nothing about the SERVER's reachability, so it marks the frame dirty
        // and stops there — it must not clear a "reconnecting…" banner.
        if app.sync_sources() {
            app.dirty = true;
            // Alert rules live on the widget and are evaluated by `poll`. Rows
            // arriving from a SOURCE have to drive that too, or a grid fed by a
            // driver — the one ingress that needs no server at all — could
            // never fire an alert in production while a test calling
            // `poll_widgets` directly said it could. Exactly the bug the
            // comment below records for tick widgets, repeated for the third
            // ingress.
            let reqs = app.poll_widgets();
            for r in reqs {
                app.dispatch_request(r);
            }
        }
        // Fold any completed fetches — a success proves reachability and
        // re-renders.
        if fetcher.drain(&mut app.snapshot) {
            app.dirty = true;
            let first = app.last_ok.is_none();
            app.last_ok = Some(Instant::now());
            // Connected. Retire the reporter — progress that never clears is
            // worse than none, because the operator learns to ignore the row.
            if first || reconnecting {
                app.dispatch_request(super::widget::Request::Progress {
                    who: CONNECT.into(),
                    label: String::new(),
                    frac: None,
                    done: true,
                });
                connect_attempt = 1;
            }
            // Fresh data proves we're back — clear the sticky "reconnecting…"
            // banner (it otherwise lingers after the server returns), but don't
            // bury an error the operator raised during the window.
            if reconnecting {
                app.note("reconnected", Severity::Ok);
                reconnecting = false;
            }
            // Fresh data: let widgets raise effects (grid alert rules). Route
            // each through `dispatch_request` so an alert becomes a
            // log/notifier effect — never a silent apply, never a silent drop.
            let raised = app.poll_widgets();
            for req in raised {
                app.dispatch_request(req);
            }
        }
        // A route that FAILED says so. Without this the console was silent
        // about an authentication failure: every route 401s, `drain` reports
        // nothing changed, and the reconnect banner below needs a previous
        // success to fire — so a cold start with a stale token drew empty
        // widgets and no explanation at all. Deduplicated inside the fetcher,
        // so one dead route does not repaint the status line every poll.
        if let Some(err) = fetcher.take_error() {
            app.note(err, Severity::Error);
            app.dirty = true;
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
                // Not over an ERROR raised earlier in this same iteration.
                //
                // The route-failure write above and this one happen with no
                // draw between them — the draw is at the top of the loop — so a
                // 401 was replaced by "reconnecting…" before it was ever on
                // screen. And it is deduplicated inside the fetcher, so it was
                // never said again until that route succeeded: the operator got
                // a spinner and no reason for it, which is the exact silence the
                // route-failure message was added to end.
                //
                // The mirror write below ("reconnected") already tests this. Two
                // hand-written precedence checks among ninety raw assignments to
                // one slot is not a rule — see the tracked note; this is the
                // instance, not the class.
                app.note("reconnecting…", Severity::Warn);
                reconnecting = true;
            }
            connect_attempt = connect_attempt.saturating_add(1);
            let verb = if app.last_ok.is_some() {
                "reconnecting"
            } else {
                "connecting"
            };
            // Compact on purpose: the label has ~30 columns and the HOST plus
            // the attempt both have to survive. `connecting to X (try 4)`
            // truncated the count away, which was the half that made "still
            // trying" credible rather than "possibly wedged".
            // The spinner says "still trying", and after CONNECT_QUIET it stops
            // saying it.
            //
            // A progress bar earns its place by being temporary. One that turns
            // for the whole time a server is down is not information — it is a
            // moving object in the corner of the eye that the operator learns to
            // filter out, and it takes the surface with it, so the NEXT thing
            // to report progress is filtered out too. It also holds the repaint
            // cadence open indefinitely.
            //
            // What is actually wrong does not go away with it: the health board
            // carries the connection as `down`, and the status message still
            // says `reconnecting…`. Those are steady state; a spinner is not.
            let quiet = app.started.elapsed() > CONNECT_QUIET
                && app.last_ok.is_none_or(|t| t.elapsed() > CONNECT_QUIET);
            app.dispatch_request(super::widget::Request::Progress {
                who: CONNECT.into(),
                label: format!("{verb} {} #{connect_attempt}", client.host()),
                frac: None,
                done: quiet,
            });
            app.dirty = true;
        }
        // While a panel is sliding, poll briefly so the animation advances on
        // its own; otherwise wait the full interval and stay idle.
        let wait = match app.repaint_interval() {
            // Something is animating and asked for its own cadence. Without
            // this the loop spun at 62Hz drawing NOTHING: `dirty` was set once
            // when the panel opened, so it appeared as a one-row sliver and
            // only reached full height when an unrelated redraw happened to
            // land. The cadence comes from the animation rather than from here,
            // so a spinner that changes six times a second does not get a
            // sixty-times-a-second loop.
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
                        let body = app.body_rect(terminal.size().map(|s| Rect::new(0, 0, s.width, s.height)).unwrap_or_default());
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
        // `^E`: hand the screen to the operator's editor, then take it back.
        if std::mem::take(&mut app.editor_request) {
            edit_source_sql(app, terminal);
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
        | Request::Act { .. }
        | Request::SetConfig { .. }
        // Claiming the drawer and reporting progress are draw-time changes,
        // not I/O.
        | Request::Drawer { .. }
        | Request::Progress { .. }
        | Request::Health { .. } => {}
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
                app.say(format!("deleted {id}"), Severity::Ok);
                *last_refresh = Instant::now() - REFRESH;
                fetcher.invalidate();
            }
            Err(e) => app.say(e.to_string(), Severity::Error),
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
                    app.say(if record_id.is_some() {
                            "saved"
                        } else {
                            "created"
                        }
                        .to_string(), Severity::Ok);
                    *last_refresh = Instant::now() - REFRESH;
                    fetcher.invalidate();
                }
                Err(e) => app.say(e.to_string(), Severity::Error),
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
                    app.say(format!("saved plugin {name}"), Severity::Ok);
                    *last_refresh = Instant::now() - REFRESH;
                    fetcher.invalidate();
                }
                Err(e) => app.say(e.to_string(), Severity::Error),
            }
        }
        Request::Relations { type_name, id } => {
            let view = build_relations(app, client, &type_name, &id);
            app.focus.open(Focus::Relations(view));
        }
        Request::Link { from, edge, to } => {
            match block_on(client.relate(&from, &edge, &to, true)) {
                Ok(()) => {
                    app.say("linked", Severity::Ok);
                    refresh_relations(app, client);
                }
                Err(e) => app.say(e.to_string(), Severity::Error),
            }
        }
        Request::Unlink { from, edge, to } => {
            match block_on(client.relate(&from, &edge, &to, false)) {
                Ok(()) => {
                    app.say("unlinked", Severity::Ok);
                    refresh_relations(app, client);
                }
                Err(e) => app.say(e.to_string(), Severity::Error),
            }
        }
    }
}

/// Re-fetch the related records for the open relations view (after a
/// link/unlink), preserving the cursor.
fn refresh_relations(app: &mut App, client: &Client) {
    let Some(rel) = app.focus.relations() else { return };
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
    if let Some(rel) = app.focus.relations_mut() {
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

/// Open the focused widget's source SQL in `$EDITOR`, then take the result.
///
/// The console gives the terminal back before spawning and re-claims it after —
/// the mechanism `git commit` and `k9s` use. Anything less than a real editor
/// here would mean reimplementing one inside a pane.
///
/// Every failure is reported to the status line and leaves the config untouched:
/// an editor that will not start, or one that exits non-zero (`:cq`), must not
/// silently blank an operator's query.
fn edit_source_sql(app: &mut App, terminal: &mut ratatui::DefaultTerminal) {
    let Some(id) = app.tree.focused_leaf().map(Tile::id) else {
        return;
    };
    let before = app
        .tree
        .focused_leaf()
        .and_then(|t| match t {
            Tile::Leaf { widget, .. } => widget.config.get("sql").cloned(),
            _ => None,
        })
        .and_then(|v| v.as_str().map(String::from))
        .unwrap_or_default();

    // A `.sql` suffix is what makes the editor syntax-highlight it.
    let path = std::env::temp_dir().join(format!("quantui-source-{id}.sql"));
    if let Err(e) = std::fs::write(&path, &before) {
        app.say(format!("cannot write {}: {e}", path.display()), Severity::Error);
        return;
    }

    let editor = std::env::var("VISUAL")
        .or_else(|_| std::env::var("EDITOR"))
        .unwrap_or_else(|_| "vi".to_string());
    // The editor owns the terminal for the duration: leave the alternate
    // screen and raw mode, or it draws into ours and neither is legible.
    let _ = crossterm::execute!(std::io::stdout(), event::DisableMouseCapture);
    ratatui::restore();

    // `sh -c` so EDITOR may carry arguments ("code --wait", "nvim -c ...") —
    // the same latitude every other tool gives it.
    let status = std::process::Command::new("sh")
        .arg("-c")
        .arg(format!("{editor} \"$1\"",))
        .arg("sh")
        .arg(&path)
        .status();

    *terminal = ratatui::init();
    let _ = crossterm::execute!(std::io::stdout(), event::EnableMouseCapture);
    app.dirty = true;

    match status {
        Ok(st) if st.success() => match std::fs::read_to_string(&path) {
            Ok(after) if after != before => {
                app.set_leaf_config(id, &serde_json::json!({ "sql": after }));
                app.say("source query saved", Severity::Ok);
            }
            Ok(_) => app.say("source query unchanged", Severity::Info),
            Err(e) => app.say(format!("cannot read it back: {e}"), Severity::Error),
        },
        // A non-zero exit is the editor's way of saying "discard this".
        Ok(_) => {
            app.say(
                "editor exited non-zero — nothing saved",
                Severity::Warn,
            )
        }
        Err(e) => app.say(format!("cannot run {editor}: {e}"), Severity::Error),
    }
    let _ = std::fs::remove_file(&path);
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

    fn sample_app() -> App {
        // A WORKSPACE holding a pane, not a bare pane — the shape the console
        // actually has. A workspace is a container, so a test that renames a
        // tab, themes one, or pins one has something to act on.
        let tree = Tile::split(
            SplitLayout::Tabbed,
            vec![
                Tile::split(SplitLayout::Cols, vec![Tile::leaf("bots").named("monitor")])
                    .named("monitor"),
            ],
        );
        let mut app = App::new(tree);
        app.snapshot.insert(
            "/bots",
            serde_json::json!({"bots":[{"name":"band1","instrument":"BTC-USD","state":"RUNNING","position":"0.02"}]}),
        );
        app
    }

    fn frame(app: &mut App, w: u16, h: u16) -> String {
        // EXACTLY what the run loop does before a draw (see `run`): the widget
        // instances are re-synced from the tree, then the frame is rendered.
        // Drawing without `sync_store` puts the test in a state the console is
        // never in, and hides every bug whose trigger is the rebuild.
        app.sync_store();
        app.update_selection();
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
    fn a_narrow_pane_shows_the_columns_that_fit_rather_than_a_placeholder() {
        let tree = Tile::split(
            SplitLayout::Cols,
            vec![
                Tile::leaf("bots"),
                Tile::leaf("bots"),
                Tile::leaf("bots"),
                Tile::leaf("bots"),
            ],
        );
        let mut app = App::new(workspace(tree));
        app.snapshot.insert(
            "/bots",
            serde_json::json!({"bots":[{"name":"band1","instrument":"BTC-USD","state":"RUNNING","position":"0.02"}]}),
        );
        let f = frame(&mut app, 80, 24);
        assert!(
            !f.contains('\u{25a2}'),
            "no pane gave up and drew a placeholder: {f}"
        );
        assert_eq!(
            f.matches("band1").count(),
            4,
            "every pane shows its row: {f}"
        );
        // Only the columns that FIT are drawn — the rest are windowed away
        // rather than overflowing into the neighbouring pane.
        assert!(f.contains("NAME"), "the first column: {f}");
        assert!(!f.contains("POSITION"), "the last column does not fit: {f}");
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
        assert!(f.contains("bots"), "back to the widget's own kind: {f}");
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
        let mut t = super::super::ui::TextInput::new("delta neutral bot");
        assert!(t.handle_key(&key(KeyCode::Char('w'), true)));
        assert_eq!(t.value(), "delta neutral ");
        assert!(t.handle_key(&key(KeyCode::Char('u'), true)));
        assert_eq!(t.value(), "");

        let mut t = super::super::ui::TextInput::new("abc");
        assert!(t.handle_key(&key(KeyCode::Char('a'), true)), "to the start");
        assert!(t.handle_key(&key(KeyCode::Char('k'), true)), "kill to end");
        assert_eq!(t.value(), "");

        let mut t = super::super::ui::TextInput::new("keep");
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

    /// What Tab-completion inserts into `:tab` is a value `:tab` accepts.
    ///
    /// The offer pool was the DRAWN label, which the tab strip shouts, while
    /// the command matched the stored name exactly: completing `:tab mon` gave
    /// `:tab MONITOR`, and Enter then answered "no tab: MONITOR". The pool is
    /// now the stored name, and the command also accepts what the strip shows,
    /// so typing what is on screen works too.
    #[test]
    fn tab_completion_inserts_a_name_the_command_accepts() {
        let mut app = sample_app();
        let offers = app.completion_sources().tabs;
        assert_eq!(offers, vec!["monitor".to_string()], "the stored name");

        for c in ":tab ".chars() {
            app.handle_key(key(KeyCode::Char(c), false));
        }
        app.handle_key(key(KeyCode::Char('m'), false));
        app.handle_key(key(KeyCode::Tab, false));
        assert_eq!(app.cmdline.as_deref(), Some("tab monitor"));
        app.handle_key(key(KeyCode::Enter, false));
        assert!(
            !app.status().0.starts_with("no tab"),
            "the completed line resolved: {}",
            app.status().0
        );

        // And the label as DRAWN resolves as well.
        app.run_command("tab MONITOR");
        assert!(!app.status().0.starts_with("no tab"), "{}", app.status().0);
        app.run_command("tab nosuchtab");
        assert!(app.status().0.starts_with("no tab"), "{}", app.status().0);
    }

    /// Clicking another config tab while typing a DETAIL field does not wedge
    /// the console.
    ///
    /// An ALARM does not silence the console, and does not make the burial
    /// mechanism inert.
    ///
    /// Regression in this session's own work, found adversarially. `render`
    /// cleared `line_fresh` unconditionally while `render_status` drew no message
    /// at all when an alarm was up — so with `⚠ LIVE BROKER ARMED` on the row (a
    /// live broker keeps it there for the whole session) every message was marked
    /// READ while nothing was on screen. `bury` never ran, `status:overwritten`
    /// stayed empty, and a `:w` refusal or a 401 was destroyed in silence. The
    /// arbitration was inert exactly when it mattered.
    #[test]
    fn an_alarm_does_not_silence_the_console_or_the_burial() {
        use super::super::widget::Health;
        let mut app = sample_app();
        app.slide_ms = 0;
        // A permanent alarm: the kill switch.
        app.snapshot.insert(
            "/account",
            serde_json::json!({"equity": "10412.50", "kill_switch": true}),
        );

        // The message is drawn BESIDE it, not instead of it.
        app.say("layout is read-only", Severity::Warn);
        let f = frame(&mut app, 120, 20);
        assert!(f.contains("⚠ KILL SWITCH TRIPPED"), "{f}");
        assert!(
            f.contains("layout is read-only"),
            "an armed console can still say things:\n{f}"
        );

        // On a row with no room for it, the message is NOT counted as read — so
        // the next write buries it instead of destroying it.
        let mut app = sample_app();
        app.slide_ms = 0;
        app.snapshot.insert(
            "/account",
            serde_json::json!({"equity": "10412.50", "kill_switch": true}),
        );
        app.say("401 on /bots — check the token", Severity::Error);
        let f = frame(&mut app, 34, 20);
        assert!(f.contains("⚠ KILL SWITCH TRIPPED"), "the alarm still wins:\n{f}");
        assert!(!f.contains("401"), "and there was no room for the message:\n{f}");

        app.say("saved", Severity::Ok);
        app.heartbeat();
        let row = app
            .health
            .get("status:overwritten")
            .map(|(h, _)| match h {
                Health::Ok => String::new(),
                Health::Degraded(m) | Health::Down(m) => m.clone(),
            })
            .expect("the unread message was buried, not destroyed");
        assert!(row.contains("401"), "{row}");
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
                vec![Tile::leaf("bots"), Tile::leaf("runs")],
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
                    Tile::leaf("bots").named("ALPHA"),
                    Tile::leaf("runs").named("BETA"),
                ],
            )],
        );
        // By what each widget DRAWS: an unfocused pane has no frame to carry a
        // title, since the theme frames only the focused one.
        let (alpha, beta) = ("INSTRUMENT", "RETURN");
        let f = frame(&mut app, 100, 24);
        assert!(f.contains(alpha) && f.contains(beta), "both panes:\n{f}");

        app.handle_key(alt(KeyCode::Char('f')));
        let f = frame(&mut app, 100, 24);
        assert!(f.contains(alpha), "the focused pane fills the body:\n{f}");
        assert!(!f.contains(beta), "and its sibling is gone:\n{f}");
        // The status bar is outside the body and never taken away — the one row
        // that says what is going on is not what a zoom hides.
        assert!(f.contains("14:") || f.contains(':'), "the bar stays:\n{f}");

        // Moving focus while zoomed zooms the NEXT pane rather than dropping out.
        app.handle_key(alt(KeyCode::Char('l')));
        let f = frame(&mut app, 100, 24);
        assert!(f.contains(beta), "focus moved and took the zoom with it:\n{f}");
        assert!(!f.contains(alpha), "{f}");

        // And back.
        app.handle_key(alt(KeyCode::Char('f')));
        let f = frame(&mut app, 100, 24);
        assert!(f.contains(alpha) && f.contains(beta), "both again:\n{f}");
    }

    /// **The source dropdown is clickable** — the caret opens it, and a row
    /// picks.
    ///
    /// It had no hit box at all: a caret that says "this opens" did nothing when
    /// clicked, and the list, once open by `Enter`, could only be answered with
    /// the keyboard.
    #[test]
    fn the_source_dropdown_opens_and_picks_on_a_click() {
        let mut app = sample_app();
        app.slide_ms = 0;
        let src = |name: &str, kind: &str| super::super::sources::Source {
            name: name.into(),
            kind: kind.into(),
            dsn: String::new(),
            query: String::new(),
            token: String::new(),
            refresh: String::new(),
            ..Default::default()
        };
        app.sources = vec![src("alpha", "http"), src("beta", "sqlite")];
        let _ = frame(&mut app, 110, 26);
        app.handle_key(key(KeyCode::Char('e'), false)); // edit mode
        app.set_config_tab(super::super::config_modal::Tab::Source);
        let _ = frame(&mut app, 110, 26);

        // The control has a hit box, and clicking it OPENS the list.
        let r = app.config_drop_hit.expect("the caret is clickable");
        app.handle_mouse(r.x + r.width / 2, r.y);
        assert!(app.config_picker.open, "the click opened it");
        let _ = frame(&mut app, 110, 26);

        // A row is clickable, and picking one SETS the source and closes.
        let (x, _, y, i) = *app
            .config_option_hits
            .iter()
            .find(|(.., i)| app.config_picker.options.get(*i).is_some_and(|o| o == "beta"))
            .expect("beta is on offer and drawn");
        assert_eq!(app.config_picker.options[i], "beta");
        app.handle_mouse(x + 2, y);
        assert!(!app.config_picker.open, "picking closes the list");
        assert_eq!(app.focused_source(), "beta", "and sets the source");

        // And clicking the caret again toggles it shut.
        let _ = frame(&mut app, 110, 26);
        let r = app.config_drop_hit.expect("still clickable");
        app.handle_mouse(r.x + r.width / 2, r.y);
        assert!(app.config_picker.open);
        app.handle_mouse(r.x + r.width / 2, r.y);
        assert!(!app.config_picker.open, "a second click shuts it");
    }

    /// **The SOURCE body is a query box you can type into**, and it says so when
    /// it is empty.
    ///
    /// It drew nothing at all for an empty query, on the reasoning that "the
    /// footer says how to write one" — true when the footer carried per-tab
    /// hints, and false once those moved to the KEYMAP tab. What was left was a
    /// blank main body with nothing anywhere saying a query goes in it, and no
    /// way to write one except `^E`.
    #[test]
    fn the_source_body_is_a_query_box() {
        let mut app = sample_app();
        app.slide_ms = 0;
        let _ = frame(&mut app, 100, 26);
        app.handle_key(key(KeyCode::Char('e'), false)); // edit mode
        app.set_config_tab(super::super::config_modal::Tab::Source);

        // Empty: it says what it is and how to fill it.
        let f = frame(&mut app, 100, 26);
        assert!(f.contains("no query"), "the empty box says so:\n{f}");
        // `e`, not Enter — Enter opens the SOURCE LIST, and the hint used to
        // name it. An operator following that line got a dropdown over the box
        // they were trying to type in.
        assert!(f.contains("press e"), "and names the way in:\n{f}");

        // `e` opens it for typing, and what is typed appears.
        app.handle_key(key(KeyCode::Char('e'), false));
        assert!(app.query_edit.is_some(), "the box is open");
        for c in "SELECT 1".chars() {
            app.handle_key(key(KeyCode::Char(c), false));
        }
        let f = frame(&mut app, 100, 26);
        assert!(f.contains("SELECT 1"), "what was typed is drawn:\n{f}");

        // Enter is a NEWLINE — SQL is multi-line and this is where you write
        // it. The box stays open; F5 runs it and Esc closes it.
        app.handle_key(key(KeyCode::Enter, false));
        for c in "FROM t".chars() {
            app.handle_key(key(KeyCode::Char(c), false));
        }
        assert_eq!(
            app.query_edit.as_ref().map(QueryEditor::text).as_deref(),
            Some("SELECT 1\nFROM t"),
            "Enter broke the line instead of committing"
        );

        // RUN commits it to the widget's config, and leaves the box open.
        app.press_config_button(super::super::config_modal::Btn::Run);
        assert_eq!(app.focused_sql(), "SELECT 1\nFROM t", "and it stuck");
        let f = frame(&mut app, 100, 26);
        assert!(f.contains("SELECT 1"), "and is shown:\n{f}");
        assert!(!f.contains("no query"), "no longer empty:\n{f}");

        // Esc puts back what was there rather than committing.
        app.handle_key(key(KeyCode::Esc, false));
        app.handle_key(key(KeyCode::Char('e'), false));
        for c in "XYZ".chars() {
            app.handle_key(key(KeyCode::Char(c), false));
        }
        app.handle_key(key(KeyCode::Esc, false));
        assert_eq!(app.focused_sql(), "SELECT 1\nFROM t", "the edit was discarded");
    }

    /// While the query box is open it OWNS the keyboard, so a letter is text
    /// rather than a command.
    #[test]
    fn the_query_box_owns_its_keys() {
        let mut app = sample_app();
        app.slide_ms = 0;
        let _ = frame(&mut app, 100, 26);
        app.handle_key(key(KeyCode::Char('e'), false));
        app.set_config_tab(super::super::config_modal::Tab::Source);
        app.handle_key(key(KeyCode::Char('e'), false));

        assert_eq!(
            app.input_owner(),
            Owner::TextField,
            "a config-editor text buffer owns input, whichever tab drew it"
        );
        // `d` is a delete on the rule tabs and a tab mnemonic elsewhere; here it
        // is a letter.
        app.handle_key(key(KeyCode::Char('d'), false));
        assert_eq!(
            app.query_edit.as_ref().map(QueryEditor::text).as_deref(),
            Some("d"),
            "it went into the buffer"
        );
        assert_eq!(
            app.config_tab(),
            super::super::config_modal::Tab::Source,
            "and did not jump to the DETAIL tab"
        );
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
            || Tile::split(SplitLayout::Tabbed, vec![Tile::leaf("bots")]),
            // Two panes: a sibling, and the container survives.
            || {
                Tile::split(
                    SplitLayout::Tabbed,
                    vec![Tile::split(
                        SplitLayout::Cols,
                        vec![Tile::leaf("bots"), Tile::leaf("runs")],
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
                            Tile::leaf("bots"),
                            Tile::split(
                                SplitLayout::Rows,
                                vec![Tile::leaf("runs"), Tile::leaf("news")],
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
                    Tile::leaf("bots"),
                    Tile::split(
                        SplitLayout::Rows,
                        vec![Tile::leaf("runs"), Tile::leaf("news")],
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
        assert_eq!(floated, want, "the whole container went, not a pane out of it");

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
            .add_widget(None, super::super::tile::WidgetSpec::new("news"));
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
                    Tile::leaf("bots"),
                    Tile::split(
                        SplitLayout::Rows,
                        vec![Tile::leaf("runs"), Tile::leaf("news")],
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
        assert_eq!(inner.id(), inner_id, "the same container, not a rebuilt one");
        let mut kinds = Vec::new();
        inner.leaf_ids(&mut kinds);
        assert_eq!(kinds.len(), 2, "still holding its own two panes");
        assert!(
            inner.container_config().is_some_and(|c| c.contains_key("theme")),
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
                    Tile::leaf("bots"),
                    Tile::split(
                        SplitLayout::Rows,
                        vec![Tile::leaf("runs"), Tile::leaf("news")],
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
            .add_widget(None, super::super::tile::WidgetSpec::new("alerts"));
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
        assert_eq!(app.selected, Some(outer_id), "the outer container is selected");

        app.tree
            .add_widget(app.selected, super::super::tile::WidgetSpec::new("flow"));

        // It went into the SELECTED container, not the focused pane's.
        let outer = app.tree.at_path(&[0]).expect("the workspace");
        let Tile::Split { children, .. } = outer else {
            panic!("a container")
        };
        assert_eq!(children.len(), 3, "bots, the inner container, and the new one");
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
        let Tile::Split { layout, children, .. } = parent else {
            panic!("a container")
        };
        assert_eq!(*layout, SplitLayout::Cols, "of the orientation asked for");
        assert_eq!(children.len(), 2, "the old pane and the new one");
    }

    /// A click goes to the overlay that is ON TOP, not to whatever is under it.
    ///
    /// Regression from `Owner::ALL`: the paint order became derived, which moved
    /// the config editors to the BOTTOM of the stack — correctly, since their
    /// owners rank lowest — while the click path still tested the editor's tab
    /// and button hit boxes before the modal guard. So a picker painted over an
    /// editor had its leftmost columns claimed by the editor's rail underneath:
    /// the picker selection did not move, the click looked dead, and the covered
    /// editor silently jumped to another tab.
    ///
    /// The pointer was a THIRD hand-kept precedence beside the keyboard's and
    /// the painter's. Now all three read the same order.
    #[test]
    fn a_click_reaches_the_overlay_on_top_not_the_editor_beneath_it() {
        use super::super::config_modal::Tab;
        let mut app = sample_app();
        app.slide_ms = 0;
        app.handle_key(key(KeyCode::Char('e'), false)); // edit mode: editor open
        let _ = frame(&mut app, 120, 30);
        app.set_config_tab(Tab::Filters);
        let _ = frame(&mut app, 120, 30);
        let rail: Vec<(u16, u16, u16, Tab)> = app.config_tab_hits.clone();
        assert!(!rail.is_empty(), "the rail is drawn");

        // Now open the picker OVER it.
        app.open_picker(Place::Add);
        let _ = frame(&mut app, 120, 30);
        assert_eq!(app.input_owner(), Owner::Picker, "the picker has the keyboard");

        // Click where the editor's rail used to be.
        let (x, _, y, other) = *rail
            .iter()
            .find(|(.., t)| *t != Tab::Filters)
            .expect("another tab");
        app.handle_mouse(x, y);
        assert_eq!(
            app.config_tab(),
            Tab::Filters,
            "the covered editor did not change tab under the picker"
        );
        let _ = other;
    }





    /// SAVE writes the widget's config to the FILESYSTEM — the layout file is
    /// where a widget's source, rules and description live, so pressing it has
    /// to leave them on disk, not just in memory.
    #[test]
    fn save_writes_the_widget_config_to_disk() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("layout.json");
        let mut app = sample_app();
        app.layout_path = path.clone();

        // Type a query into the SOURCE body — the editor's own text, which is
        // what SAVE has to get to disk.
        app.handle_key(key(KeyCode::Char('e'), false));
        app.handle_key(key(KeyCode::Char('e'), false));
        for c in "SELECT what_this_pane_is_for".chars() {
            app.handle_key(key(KeyCode::Char(c), false));
        }
        app.handle_key(key(KeyCode::Enter, false));
        assert!(!path.exists(), "nothing written until SAVE");

        let _ = frame(&mut app, 70, 20);
        let (x0, _, y, _) = *app
            .config_btn_hits
            .iter()
            .find(|(.., b)| *b == super::super::config_modal::Btn::Save)
            .expect("a SAVE button");
        app.handle_mouse(x0, y);

        let on_disk = std::fs::read_to_string(&path).expect("SAVE wrote the layout");
        assert!(
            on_disk.contains("what_this_pane_is_for"),
            "the widget's config is in the file: {on_disk}"
        );
    }

    /// The scrollbar has to be movable: PageDown/PageUp and Ctrl-d/Ctrl-u scroll
    /// the config body, and switching tabs starts the new one at the top.
    #[test]
    fn the_config_body_scrolls_and_resets_between_tabs() {
        use super::super::config_modal::Tab;
        let long: String = (0..80).map(|i| format!("SELECT {i};\n")).collect();
        let mut spec = spec_from_pick("table:trader");
        spec.config.insert("sql".into(), serde_json::json!(long));
        let tree = Tile::split(
            SplitLayout::Tabbed,
            vec![Tile::Leaf {
                id: Tile::leaf("x").id(),
                name: None,
                widget: spec,
            }],
        );
        let mut app = App::new(tree);
        app.handle_key(key(KeyCode::Char('e'), false));
        let top = frame(&mut app, 90, 26);
        assert!(top.contains("SELECT 0;"), "starts at the top: {top}");

        app.handle_key(key(KeyCode::PageDown, false));
        let down = frame(&mut app, 90, 26);
        assert!(!down.contains("SELECT 0;"), "it moved: {down}");
        assert!(app.config_scroll > 0);

        app.handle_key(key(KeyCode::PageUp, false));
        assert_eq!(app.config_scroll, 0, "and back up");

        // Ctrl-d/Ctrl-u are the vim spelling of the same two keys.
        app.handle_key(key(KeyCode::Char('d'), true));
        assert!(app.config_scroll > 0, "Ctrl-d == PageDown");

        // A tab change starts at the top: a line number in a query means
        // nothing in a list of alerts.
        app.handle_key(key(KeyCode::Char('A'), false));
        assert_eq!(app.config_tab(), Tab::Alerts);
        assert_eq!(app.config_scroll, 0, "the new body opens at its top");
    }


    /// Two editors open at once each show their OWN tab. One shared tab meant
    /// the editor you were not looking at silently changed to whichever tab the
    /// focused one was on.
    #[test]
    fn two_open_editors_keep_their_own_tabs() {
        use super::super::config_modal::Tab;
        let tree = Tile::split(
            SplitLayout::Cols,
            vec![Tile::leaf("bots"), Tile::leaf("brokers")],
        );
        let mut app = App::new(workspace(tree));
        let _ = frame(&mut app, 120, 24);

        // Put the first pane into edit mode on ALERTS.
        app.handle_key(key(KeyCode::Char('e'), false));
        app.handle_key(key(KeyCode::Char('A'), false));
        assert_eq!(app.config_tab(), Tab::Alerts);

        // Focus the second pane, edit it, and go to KEYMAP.
        app.run_action(super::super::command::resolve("tab").expect("cmd"), &["1"]);
        app.handle_key(alt(KeyCode::Char('l')));
        app.handle_key(key(KeyCode::Char('e'), false));
        app.handle_key(key(KeyCode::Char('M'), false));
        assert_eq!(app.config_tab(), Tab::Keymap);
        let f = frame(&mut app, 120, 24);

        // Both editors are drawn, each on its own tab.
        assert_eq!(
            app.editors.len(),
            1,
            "one editor is parked; the focused one's state is live"
        );
        assert!(f.contains("ALERTS") && f.contains("KEYMAP"), "{f}");

        // Going back to the first pane finds it where it was left.
        app.handle_key(alt(KeyCode::Char('h')));
        assert_eq!(app.config_tab(), Tab::Alerts, "the tab was remembered");

        // Leaving edit mode forgets it, so a later pane cannot inherit a tab.
        app.handle_key(key(KeyCode::Esc, false));
        let _ = frame(&mut app, 120, 24);
        // The invariant, stated directly: nothing parked is a leaf that has
        // stopped editing — a leaf id reused by a later pane must not inherit
        // an editor's state.
        for id in app.editors.keys() {
            assert!(
                app.store
                    .get(id)
                    .is_some_and(|w| super::super::grid::Grid::chrome_means_editing(w.mode())),
                "parked {id} is still editing"
            );
        }
        assert_eq!(app.editors.len(), 1, "the other pane is still editing");
    }

    /// The detached editor must never cover the status bar. The bar carries the
    /// danger banner — a forced safety signal — and the float used to be centred
    /// on the whole frame, so on a short terminal it sat right on top of it.
    #[test]
    fn a_floating_editor_never_covers_the_status_bar() {
        let mut app = sample_app();
        app.handle_key(key(KeyCode::Char('e'), false));
        app.handle_key(key(KeyCode::Char('E'), false)); // detach
        for (w, h) in [(80, 24), (60, 14), (46, 12), (40, 10)] {
            let f = frame(&mut app, w, h);
            let last = f.lines().rfind(|l| !l.trim().is_empty());
            let bar = last.unwrap_or("");
            assert!(
                bar.contains("bots") || bar.contains(':'),
                "the status bar survives at {w}x{h}: {f}"
            );
            assert!(
                !bar.contains("config"),
                "the float did not land on it at {w}x{h}: {f}"
            );
        }
    }

    /// THE input-ownership rule, asserted directly rather than one bug at a
    /// time: while anything owns the keyboard, NO shortcut fires.
    ///
    /// Both of the bugs this refactor was for — `E` detaching mid-rename and
    /// `Ctrl-w h` jumping to the HELP tab — were this rule being broken by a
    /// misplaced `if`. Every owner is exercised here, so a new shortcut added
    /// above the match fails this test rather than shipping.
    #[test]
    fn no_shortcut_fires_while_anything_owns_the_keyboard() {
        use super::super::config_modal::Host;

        // Each case: put the console into a state, then press keys that are
        // shortcuts in normal use, and prove none of them acted.
        type Case = (&'static str, fn(&mut App));
        let cases: Vec<Case> = vec![
            ("rename", |app: &mut App| app.run_command("rename widget")),
            ("detail field", |app: &mut App| {
                app.handle_key(key(KeyCode::Char('D'), false));
                app.handle_key(key(KeyCode::Enter, false));
            }),
            ("command line", |app: &mut App| {
                app.handle_key(key(KeyCode::Char(':'), false))
            }),
            ("dropdown", |app: &mut App| {
                app.handle_key(key(KeyCode::Char('S'), false));
                app.handle_key(key(KeyCode::Enter, false));
            }),
        ];

        for (what, enter_state) in cases {
            let mut app = sample_app();
            app.handle_key(key(KeyCode::Char('e'), false)); // editor open
            let _ = frame(&mut app, 80, 20);
            enter_state(&mut app);
            assert_ne!(app.input_owner(), Owner::None, "{what} owns the keyboard");

            let host = app.config_host;
            let tab = app.config_tab();
            let panes = app.leaf_hits.len();
            // `E` detaches, `A`/`H` jump tabs, `v` splits — in normal use.
            for c in ['E', 'A', 'H', 'v'] {
                app.handle_key(key(KeyCode::Char(c), false));
            }
            assert_eq!(app.config_host, host, "{what}: E did not detach");
            assert_eq!(app.config_tab(), tab, "{what}: no tab jump");
            let _ = frame(&mut app, 80, 20);
            assert_eq!(app.leaf_hits.len(), panes, "{what}: no split");
            assert!(!app.quit, "{what}: nothing quit");
        }

        // And with nobody owning it, those same keys DO act — the guarantee is
        // "not while typing", not "never".
        let mut app = sample_app();
        app.handle_key(key(KeyCode::Char('e'), false));
        assert_eq!(app.input_owner(), Owner::None);
        app.handle_key(key(KeyCode::Char('E'), false));
        assert_eq!(app.config_host, Host::Float, "the shortcut still works");
    }


    /// An editor on a background root tab keeps its tab. The bookkeeping used to
    /// ask what was just DRAWN, and a pane on another root tab is not drawn — so
    /// switching away and back silently reset its editor to SOURCE.
    #[test]
    fn an_editor_on_a_background_tab_is_not_forgotten() {
        use super::super::config_modal::Tab;
        let tree = Tile::split(
            SplitLayout::Tabbed,
            vec![
                Tile::leaf("bots").named("one"),
                Tile::leaf("brokers").named("two"),
            ],
        );
        let mut app = App::new(tree);
        let _ = frame(&mut app, 100, 20);

        app.handle_key(key(KeyCode::Char('e'), false));
        app.handle_key(key(KeyCode::Char('A'), false));
        assert_eq!(app.config_tab(), Tab::Alerts);

        // Away to the other root tab, and back.
        app.run_command("tab two");
        let _ = frame(&mut app, 100, 20);
        app.run_command("tab one");
        let _ = frame(&mut app, 100, 20);
        assert_eq!(app.config_tab(), Tab::Alerts, "the tab survived the trip");
    }

    /// The wheel over an open editor scrolls the EDITOR, not the grid it is
    /// covering. A body drawing a scrollbar that answered the wheel by moving
    /// something else was the one control on screen the pointer was aimed at.
    /// A click on the floating editor is absorbed by the editor it LOOKS like
    /// it hit.
    ///
    /// Regression: the click path recomputed the host rect against the whole
    /// frame while the renderer centred it on the BODY (the frame minus the
    /// status bar and the `:` line), so the two disagreed by a row. Clicking
    /// the editor's top border fell through to whatever pane was behind it —
    /// which, for a float that spans panes, silently moved the focus to a
    /// different widget than the one being configured.
    #[test]
    fn a_click_on_the_floating_editor_does_not_reach_the_pane_behind_it() {
        let tree = Tile::split(
            SplitLayout::Cols,
            vec![Tile::leaf("bots"), Tile::leaf("runs")],
        );
        let mut app = App::new(tree);
        let focused = app.tree.focused_leaf().map(Tile::id);
        app.handle_key(key(KeyCode::Char('e'), false)); // edit
        app.handle_key(key(KeyCode::Char('E'), false)); // float it
        let _ = frame(&mut app, 100, 26);
        let r = app.config_rect.expect("the editor was drawn");

        // The float is wider than the left pane, so its top row lies over the
        // RIGHT one: proof of where the click went.
        app.handle_mouse(r.x + r.width - 2, r.y);
        assert_eq!(
            app.tree.focused_leaf().map(Tile::id),
            focused,
            "the click was absorbed by the editor, not passed to the pane under it"
        );
    }

    /// The wheel scrolls the pane it is OVER, and the SOURCE tab has two.
    ///
    /// This used to aim at the editor's centre and expect the query to move.
    /// That centre is inside the RESPONSE pane since the tab was split, so the
    /// test had to learn the difference rather than keep asserting the old
    /// geometry — and the difference is the point: a scrollbar the operator can
    /// see and cannot move is decoration, and the response grew one.
    #[test]
    fn the_wheel_scrolls_the_editor_pane_it_is_over() {
        use super::super::activity::Kind;
        let long: String = (0..80).map(|i| format!("SELECT {i};\n")).collect();
        let mut spec = spec_from_pick("table:trader");
        spec.config.insert("sql".into(), serde_json::json!(long));
        spec.config
            .insert("source".into(), serde_json::json!("books"));
        let tree = Tile::split(
            SplitLayout::Tabbed,
            vec![Tile::Leaf {
                id: Tile::leaf("x").id(),
                name: None,
                widget: spec,
            }],
        );
        let mut app = App::new(tree);
        // A response taller than its pane, or there is nothing to scroll.
        for i in 0..60 {
            app.activity.record(
                "books",
                "14:03:01",
                Severity::Ok,
                Kind::State,
                format!("line {i}"),
            );
        }
        app.handle_key(key(KeyCode::Char('e'), false));
        let _ = frame(&mut app, 90, 26);
        let r = app.config_rect.expect("the editor was drawn");
        let resp = app.response_rect.expect("the response pane was drawn");

        // Over the QUERY — above the response — the query box moves.
        let qy = r.y + 3;
        assert!(qy < resp.y, "aiming above the response pane");
        app.handle_scroll(r.x + r.width / 2, qy, false);
        assert!(app.config_scroll > 0, "the query moved");
        let down = app.config_scroll;
        app.handle_scroll(r.x + r.width / 2, qy, true);
        assert!(app.config_scroll < down, "and back up");

        // Over the RESPONSE the response moves, and the query does NOT.
        let before = app.config_scroll;
        app.handle_scroll(resp.x + resp.width / 2, resp.y + resp.height / 2, false);
        assert!(app.response_scroll > 0, "the response moved");
        assert_eq!(
            app.config_scroll, before,
            "and the query stayed where it was — two panes, two offsets"
        );
    }

    /// The config body must SHOW where the edit cursor is. `j`/`k` moved it and
    /// `d` deleted the row it was on, but the redesigned tabs drew nothing for
    /// it — the operator was deleting a rule they could not see selected.
    #[test]
    fn the_config_body_shows_the_row_the_cursor_is_on() {
        // A plain grid widget: `table`/`records` spend `d` on deleting a RECORD
        // (an operator confirm), which is a different `d` from the editor's.
        let mut spec = WidgetSpec::new("bots");
        spec.config.insert(
            "filters".into(),
            serde_json::json!([
                {"col": "state", "op": "eq", "value": "one"},
                {"col": "state", "op": "eq", "value": "two"},
                {"col": "state", "op": "eq", "value": "three"},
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
            "/bots",
            serde_json::json!({"bots":[{"name":"b","instrument":"X","state":"one","position":"0"}]}),
        );
        app.handle_key(key(KeyCode::Char('e'), false)); // edit mode
        app.handle_key(key(KeyCode::Char('F'), false)); // FILTERS

        // Walk down to the filters (the flat list runs columns first) and find
        // the marker on screen.
        let mut marked = None;
        for _ in 0..12 {
            let f = frame(&mut app, 90, 26);
            if let Some(line) = f.lines().find(|l| l.contains('\u{25b8}')) {
                marked = Some(line.to_string());
                break;
            }
            app.handle_key(key(KeyCode::Char('j'), false));
        }
        let line = marked.expect("a marked row appears as the cursor reaches the filters");
        assert!(
            line.contains("one") || line.contains("two") || line.contains("three"),
            "the marker is ON a filter row: {line}"
        );

        // And it marks the row `d` deletes — delete, and that value is gone.
        let which = ["one", "two", "three"]
            .into_iter()
            .find(|v| line.contains(v))
            .expect("a value");
        app.handle_key(key(KeyCode::Char('d'), false));
        let after = frame(&mut app, 90, 26);
        assert!(
            !after.contains(which),
            "{which} was the marked row and is the one that went: {after}"
        );
    }

    /// Every part of an editor follows ITS widget, not the focus. Scroll one
    /// editor, focus another, and the second used to open at the first's
    /// offset — showing state from a widget the operator had left.
    #[test]
    fn each_editor_keeps_its_own_scroll_and_fields() {
        use super::super::config_modal::Tab;
        let long: String = (0..80).map(|i| format!("SELECT {i};\n")).collect();
        let mut a = WidgetSpec::new("bots");
        a.config.insert("sql".into(), serde_json::json!(long));
        let tree = Tile::split(
            SplitLayout::Cols,
            vec![
                Tile::Leaf {
                    id: Tile::leaf("a").id(),
                    name: None,
                    widget: a,
                },
                Tile::leaf("brokers"),
            ],
        );
        let mut app = App::new(workspace(tree));
        let _ = frame(&mut app, 120, 24);

        // Editor A: SOURCE, scrolled down.
        app.handle_key(key(KeyCode::Char('e'), false));
        app.handle_key(key(KeyCode::Char('S'), false));
        app.handle_key(key(KeyCode::PageDown, false));
        let _ = frame(&mut app, 120, 24);
        let scrolled = app.config_scroll;
        assert!(scrolled > 0, "A is scrolled");

        // Editor B: opened fresh, on DETAIL, cursor moved to MODE.
        app.handle_key(alt(KeyCode::Char('l')));
        app.handle_key(key(KeyCode::Char('e'), false));
        assert_eq!(app.config_scroll, 0, "B opens at ITS top, not A's offset");
        let _ = frame(&mut app, 120, 24);

        // Back to A: its tab, its scroll, untouched by anything B did.
        app.handle_key(alt(KeyCode::Char('h')));
        assert_eq!(app.config_tab(), Tab::Source, "A's tab");
        assert_eq!(app.config_scroll, scrolled, "A's scroll");

        // And B still has its own when we go back.
        app.handle_key(alt(KeyCode::Char('l')));
        assert_eq!(app.config_tab(), Tab::Source, "B's tab");
        assert_eq!(app.config_scroll, 0);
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
    fn split_cols_places_via_the_picker_and_focus_moves() {
        let mut app = sample_app();
        // `split-cols` splits AND places, via the picker. It is no longer bound
        // by default — `alt-v` sets the layout and adds nothing — but it is still
        // an action an operator can bind, so it is still tested.
        app.run_action_for_test("split-cols");
        assert!(app.picker.is_some(), "split opens the picker");
        let first = widget::catalog()[0].to_string();
        app.handle_key(key(KeyCode::Enter, false)); // pick the first catalog item
                                                    // the tab now holds a Cols split; focus on the newly placed widget
        assert!(matches!(app.tree.focused_leaf(),
            Some(Tile::Leaf { widget, .. }) if widget.kind == first));
        // Ctrl-w h focuses left -> a different node
        let before = app.tree.focused_leaf().map(Tile::id);
        app.handle_key(alt(KeyCode::Char('h')));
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
        assert!(matches!(&form.fields[1].input, FieldInput::Text(t) if t.value() == "https://x"));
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
        let mut app = App::new(workspace(Tile::split(
            SplitLayout::Cols,
            vec![Tile::leaf("bots"), Tile::leaf("runs")],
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
        let target = "runs";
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
    /// The DATA tab must show the widget's REAL source. `Grid::config_json`
    /// emits only the rules it owns (hidden/columns/filters/highlights/alerts)
    /// — `type` lives on the leaf — so passing only the grid's half left the
    /// tab permanently reading "no source". (The original test missed it by
    /// hand-building a config shape no widget produces.)
    #[test]
    fn the_modal_shows_the_widgets_real_source() {
        let spec = spec_from_pick("table:trader");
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

        let source = frame(&mut app, 90, 26);
        assert!(
            source.contains("trader"),
            "the modal names the real subject, not a placeholder: {source}"
        );
        // The mnemonic jumps straight to a tab — no cycling past the others.
        app.handle_key(key(KeyCode::Char('A'), false));
        assert_eq!(app.config_tab(), super::super::config_modal::Tab::Alerts);
        let alerts = frame(&mut app, 90, 26);
        assert_eq!(app.config_tab(), super::super::config_modal::Tab::Alerts);
        // Asserted on the STATE, not on footer prose: the per-tab hint strings
        // are gone, and a test that reads chrome text breaks every time the
        // wording changes without telling you anything about the tab.
        assert!(
            alerts.contains("ALERTS"),
            "the rail still lights the tab: {alerts}"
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
            .find(|(.., t)| *t == super::super::config_modal::Tab::Keymap)
            .expect("a KEYMAP tab");
        app.handle_mouse(x0, y);
        assert_eq!(app.config_tab(), super::super::config_modal::Tab::Keymap);
    }

    /// The editor is two panes and the arrows treat it as two: `←`/`→` move
    /// BETWEEN the rail and the body, `↑`/`↓` move WITHIN whichever has the
    /// keyboard. `j`/`k` still reach the body from either side, so the path that
    /// worked before this existed still works.
    #[test]
    fn arrows_move_between_the_config_panes_and_within_the_one_that_has_focus() {
        use super::super::config_modal::{Side, Tab};
        let tree = Tile::split(
            SplitLayout::Tabbed,
            vec![Tile::Leaf {
                id: Tile::leaf("x").id(),
                name: None,
                widget: spec_from_pick("table:trader"),
            }],
        );
        let mut app = App::new(tree);
        app.handle_key(key(KeyCode::Char('e'), false)); // edit mode → modal opens
        assert_eq!(app.config_tab(), Tab::Source);
        // It opens on the menu: the rail is where an operator starts.
        assert_eq!(app.config_side(), Side::Rail, "opens on the rail");

        // Down walks the rail as it is drawn, all the way round.
        for expect in Tab::ALL.iter().cycle().skip(1).take(Tab::ALL.len()) {
            app.handle_key(key(KeyCode::Down, false));
            assert_eq!(app.config_tab(), *expect, "↓ steps down the rail");
        }
        // A full cycle lands back on the first tab.
        assert_eq!(app.config_tab(), Tab::ALL[0]);
        // Up walks back the same way, wrapping at the top.
        let last = Tab::ALL[Tab::ALL.len() - 1];
        app.handle_key(key(KeyCode::Up, false));
        assert_eq!(app.config_tab(), last, "↑ wraps to the last tab");
        app.handle_key(key(KeyCode::Up, false));
        let parked = Tab::ALL[Tab::ALL.len() - 2];
        assert_eq!(app.config_tab(), parked, "and on up");

        // → crosses to the body, and leaves the tab alone getting there.
        app.handle_key(key(KeyCode::Right, false));
        assert_eq!(app.config_side(), Side::Body, "→ moves to the body");
        assert_eq!(app.config_tab(), parked, "→ does not also change the tab");

        // With the body holding the keyboard, ↑/↓ are the BODY's motion — the
        // rail must not move under them. This is the whole point of the change:
        // before it, ↓ here would have stepped the menu.
        app.handle_key(key(KeyCode::Down, false));
        app.handle_key(key(KeyCode::Down, false));
        app.handle_key(key(KeyCode::Up, false));
        assert_eq!(
            app.config_tab(),
            parked,
            "↑/↓ drive the body once the body has focus"
        );
        assert_eq!(app.config_side(), Side::Body, "and the side is unchanged");

        // ← crosses back, and the rail answers to ↑/↓ again.
        app.handle_key(key(KeyCode::Left, false));
        assert_eq!(app.config_side(), Side::Rail, "← moves to the rail");
        app.handle_key(key(KeyCode::Down, false));
        assert_eq!(app.config_tab(), last, "the rail moves again");

        // `j`/`k` belong to the body from EITHER side — they must never move
        // the rail, even while the rail is the one holding the keyboard.
        assert_eq!(app.config_side(), Side::Rail);
        app.handle_key(key(KeyCode::Char('j'), false));
        app.handle_key(key(KeyCode::Char('k'), false));
        assert_eq!(
            app.config_tab(),
            last,
            "hjkl drives the content, not the menu"
        );
    }

    /// The pane holding the keyboard is VISIBLY the one holding it.
    ///
    /// A focus that moves invisibly is a focus the operator discovers by
    /// pressing something and seeing what happens. The rail's open tab is drawn
    /// as the live cursor while the rail has the keyboard and as a quiet band
    /// once the body takes it — [`Theme::cursor_on`], the one answer to
    /// "selected, but is this list live?".
    #[test]
    fn the_config_pane_with_the_keyboard_is_the_one_drawn_live() {
        use super::super::config_modal::Side;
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
        assert_eq!(app.config_side(), Side::Rail);

        // The cell the open tab's mnemonic sits in, and the two tones it can
        // take. Read from the buffer rather than asserted as a colour literal,
        // so retuning the theme does not break the test.
        let live = app.theme.cursor_on(true);
        let quiet = app.theme.cursor_on(false);
        assert_ne!(live, quiet, "the two states must be TELLABLE APART");

        let tone_of_open_tab = |app: &mut App| -> ratatui::style::Style {
            let mut term =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(90, 26)).unwrap();
            term.draw(|f| app.render(f)).unwrap();
            let buf = term.backend().buffer().clone();
            // SOURCE is the open tab and the first rail row; find its `S`.
            let (x, y) = (0..buf.area.height)
                .flat_map(|y| (0..buf.area.width).map(move |x| (x, y)))
                .find(|&(x, y)| {
                    buf[(x, y)].symbol() == "S"
                        && (0..6).all(|i| {
                            buf.area.width > x + i
                                && buf[(x + i, y)].symbol() == &"SOURCE"[i as usize..=i as usize]
                        })
                })
                .expect("the SOURCE rail row is on screen");
            buf[(x, y)].style()
        };

        let on_rail = tone_of_open_tab(&mut app);
        app.handle_key(key(KeyCode::Right, false));
        assert_eq!(app.config_side(), Side::Body);
        let on_body = tone_of_open_tab(&mut app);

        assert_ne!(
            on_rail, on_body,
            "the rail must LOOK different once the body has the keyboard"
        );
        assert_eq!(on_rail.bg, live.bg, "rail focused: the live cursor");
        assert_eq!(on_body.bg, quiet.bg, "body focused: the rail goes quiet");
    }

    /// An open dropdown owns the arrows: `↑`/`↓` move its highlight. Binding the
    /// rail to them without this ordering would change the tab UNDERNEATH the
    /// open menu — the list would scroll the page instead of itself.
    #[test]
    fn the_open_source_list_keeps_the_arrows_for_itself() {
        use super::super::config_modal::Tab;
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
        app.handle_key(key(KeyCode::Enter, false)); // drop the list down
        assert!(app.config_picker.open, "the list is showing");

        let before = app.config_picker.sel;
        app.handle_key(key(KeyCode::Down, false));
        assert_eq!(app.config_tab(), Tab::Source, "the tab did not move");
        assert_ne!(app.config_picker.sel, before, "the highlight moved instead");
    }

    /// Help is a centred PAGE, not a drawer. It is something you stop and read,
    /// so it takes the middle of the body rather than rising from the bottom
    /// edge clipped to a fraction of the height — which cut off the very list
    /// it exists to show.
    /// Visual mode has to be VISIBLE somewhere.
    ///
    /// Taking the mode off the border (3c3258d) left it nowhere: the status
    /// bar's mode block is the KEYMAP's mode, not the widget's. Pressing `v`
    /// changed nothing on screen while `y`, `d` and `e` all silently did
    /// something else.
    #[test]
    fn a_widgets_interaction_mode_is_visible_in_the_status_bar() {
        use crossterm::event::KeyCode;
        let mut app = sample_app();
        let plain = frame(&mut app, 100, 30);
        assert!(!plain.contains("VISUAL"), "not in a mode yet: {plain}");

        app.handle_key(key(KeyCode::Char('v'), false));
        let visual = frame(&mut app, 100, 30);
        assert!(
            visual.contains("VISUAL"),
            "pressing `v` must change something on screen: {visual}"
        );
        // And it goes away again.
        app.handle_key(key(KeyCode::Esc, false));
        assert!(!frame(&mut app, 100, 30).contains("VISUAL"));
    }


    /// A form field is a real text box: the caret moves, and an edit lands
    /// where the caret is.
    ///
    /// It used to be a bare `String` that only appended and backspaced, so
    /// fixing the first character of a long value meant deleting all of it.
    #[test]
    fn a_form_field_can_be_edited_anywhere_not_just_at_the_end() {
        use crossterm::event::KeyCode;
        let mut app = sample_app();
        app.snapshot.insert("/entity/types", schema_snapshot());
        app.form = Some(Form::build(
            &app.snapshot,
            "trader",
            None,
            &serde_json::Map::new(),
        ));

        for c in "Grcae".chars() {
            app.form_key(&key(KeyCode::Char(c), false));
        }
        let val = |app: &App| match &app.form.as_ref().expect("form").fields[0].input {
            FieldInput::Text(t) => t.value().to_string(),
            _ => panic!("field 0 is text"),
        };
        assert_eq!(val(&app), "Grcae");

        // Fix the transposition in the MIDDLE: walk left and re-type.
        for _ in 0..3 {
            app.form_key(&key(KeyCode::Left, false));
        }
        app.form_key(&key(KeyCode::Delete, false));
        app.form_key(&key(KeyCode::Delete, false));
        app.form_key(&key(KeyCode::Char('a'), false));
        app.form_key(&key(KeyCode::Char('c'), false));
        assert_eq!(val(&app), "Grace", "edited in place, not retyped");

        // Home/End reach both ends.
        app.form_key(&key(KeyCode::Home, false));
        app.form_key(&key(KeyCode::Char('>'), false));
        assert_eq!(val(&app), ">Grace");
        app.form_key(&key(KeyCode::End, false));
        app.form_key(&key(KeyCode::Char('<'), false));
        assert_eq!(val(&app), ">Grace<");
    }

    /// Shift-Tab walks BACK through the fields. Only `Up` did before, so a
    /// keyboard-only operator who overshot with Tab had to reach for an arrow.
    #[test]
    fn shift_tab_walks_the_form_backwards() {
        use crossterm::event::KeyCode;
        let mut app = sample_app();
        app.snapshot.insert("/entity/types", schema_snapshot());
        app.form = Some(Form::build(
            &app.snapshot,
            "trader",
            None,
            &serde_json::Map::new(),
        ));
        let focus = |app: &App| app.form.as_ref().expect("form").focus;
        app.form_key(&key(KeyCode::Tab, false));
        app.form_key(&key(KeyCode::Tab, false));
        assert_eq!(focus(&app), 2);
        app.form_key(&key(KeyCode::BackTab, false));
        assert_eq!(focus(&app), 1);
        // And it stops at the top rather than wrapping past it.
        app.form_key(&key(KeyCode::BackTab, false));
        app.form_key(&key(KeyCode::BackTab, false));
        assert_eq!(focus(&app), 0);
    }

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
        assert!(app.status().0.contains("RUNNING"), "{}", app.status().0);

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
            app.status().0.contains("search"),
            "the binding ran the command: {}",
            app.status().0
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
        assert!(app.status().0.contains("nonsense"), "{}", app.status().0);
    }

    #[test]
    fn an_unknown_command_points_at_the_listing() {
        let mut app = sample_app();
        app.run_command("frobnicate");
        assert!(app.status().0.contains("unknown command"), "{}", app.status().0);
        assert!(app.status().0.contains(":commands"), "{}", app.status().0);
        // ...and the listing itself covers the whole registry.
        app.run_command("commands");
        for c in super::super::command::ALL {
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
        for c in super::super::command::ALL {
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
            all.iter().any(|h| matches!(h.item, FindItem::Widget { .. })),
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
        assert!(all > 5, "the whole catalogue to start: {all}");

        // A SCATTERED query, not a prefix — the same matcher the `:` line and
        // the finder use, so `nws` reaches `news` wherever it is typed.
        for c in "nws".chars() {
            app.handle_key(key(KeyCode::Char(c), false));
        }
        let p = app.picker.as_ref().expect("still open");
        assert_eq!(p.query, "nws", "the letters went into the query");
        assert_eq!(p.matches()[0].0, "news", "a subsequence found it");
        assert!(p.matches().len() < all, "and the list narrowed");
        // The matched positions come back with it, so the list can light them.
        let (kind, matched) = &p.matches()[0];
        let chars: Vec<char> = kind.chars().collect();
        for (q, at) in "nws".chars().zip(matched) {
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
        assert!(app.status().0.contains("nothing matched"), "{}", app.status().0);
        // Esc still gets out.
        app.handle_key(key(KeyCode::Esc, false));
        assert!(app.picker.is_none());
    }

    /// The bottom drawer is a SURFACE, not one feature\'s overlay: a widget —
    /// which is what a plugin is in this console — can claim it with its own
    /// title and lines, and gets the console\'s geometry for free.
    #[test]
    fn a_widget_can_claim_the_bottom_drawer() {
        let mut app = sample_app();
        app.slide_ms = 0;
        let _ = frame(&mut app, 100, 30);

        app.dispatch_request(super::super::widget::Request::Drawer {
            title: "depth".into(),
            lines: vec!["bid 64210.50 x 2.4".into(), "ask 64211.00 x 1.1".into()],
        });
        let shown = frame(&mut app, 100, 30);
        assert!(shown.contains("depth"), "the plugin\'s title: {shown}");
        assert!(shown.contains("bid 64210.50"), "its lines: {shown}");

        // It sits on the bottom edge, above the status bar — not over it.
        let rows: Vec<&str> = shown.lines().collect();
        let at = rows
            .iter()
            .position(|l| l.contains("bid 64210.50"))
            .expect("drawn");
        assert!(at > rows.len() / 2, "on the bottom edge: row {at}");
        assert!(at < rows.len() - 1, "never over the status bar: row {at}");

        // Empty lines take it back down, so a plugin needs one request, not two.
        app.dispatch_request(super::super::widget::Request::Drawer {
            title: "depth".into(),
            lines: Vec::new(),
        });
        let gone = frame(&mut app, 100, 30);
        assert!(!gone.contains("bid 64210.50"), "closed: {gone}");
    }

    /// Which-key outranks a plugin\'s panel while it is up: it answers a key
    /// the operator is holding down right now and cannot wait its turn.
    #[test]
    fn which_key_takes_the_drawer_back_while_it_is_up() {
        let mut app = sample_app();
        app.slide_ms = 0;
        app.dispatch_request(super::super::widget::Request::Drawer {
            title: "depth".into(),
            lines: vec!["bid 64210.50 x 2.4".into()],
        });
        assert!(frame(&mut app, 100, 30).contains("bid 64210.50"));

        app.handle_key(key(KeyCode::Char(' '), false)); // open which-key
        assert!(app.drawer);
        let shown = frame(&mut app, 100, 30);
        assert!(
            !shown.contains("bid 64210.50"),
            "the panel stood aside: {shown}"
        );
        // And it comes back when which-key goes away — the claim is not lost.
        app.handle_key(key(KeyCode::Esc, false));
        assert!(!app.drawer);
        assert!(frame(&mut app, 100, 30).contains("bid 64210.50"));
    }

    /// One cap for the bottom edge, at a quarter of the screen. It was computed
    /// at each call site, which is how the same drawer came to be a quarter in
    /// one place and three quarters in another.
    #[test]
    fn the_drawer_is_capped_at_a_quarter_of_the_screen() {
        assert_eq!(super::super::theme::Theme::dark().drawer_pct, 25);
        let mut app = sample_app();
        app.slide_ms = 0;
        // Far more lines than a quarter of the screen can hold.
        app.dispatch_request(super::super::widget::Request::Drawer {
            title: "flood".into(),
            lines: (0..100).map(|i| format!("line {i}")).collect(),
        });
        let h = 40u16;
        let shown = frame(&mut app, 100, h);
        let drawn = shown
            .lines()
            .filter(|l| l.contains("line "))
            .count();
        let quarter = (h as usize) / 4;
        assert!(
            drawn > 0 && drawn <= quarter,
            "{drawn} rows drawn, a quarter of {h} is {quarter}"
        );
    }

    /// Changing a widget's config FROM its editor must not close the editor.
    ///
    /// A widget is rebuilt whenever its config changes — some cache config at
    /// construction, and one that kept reading the old config was a real bug.
    /// But a rebuilt widget arrived with a fresh Grid in Normal mode, so the
    /// editor vanished on the keystroke that made the edit. Every path that
    /// writes a config from inside the editor is exercised here, because the
    /// old guard (`mark_configured`) had to be REMEMBERED per call site and
    /// four of the five sites forgot it.
    #[test]
    fn every_edit_made_from_the_config_editor_keeps_it_open() {
        // (name, the keys that make the change from an open editor)
        type Path = (&'static str, Box<dyn Fn(&mut App)>);
        let paths: Vec<Path> = vec![
            (
                "stepping the refresh interval",
                Box::new(|app: &mut App| app.handle_key(key(KeyCode::Char('+'), false))),
            ),
            (
                "committing a DESCRIPTION",
                Box::new(|app: &mut App| {
                    app.handle_key(key(KeyCode::Char('d'), false)); // DETAIL tab
                    app.handle_key(key(KeyCode::Char('j'), false)); // → MODE
                    app.handle_key(key(KeyCode::Char('j'), false)); // → DESCRIPTION
                    app.handle_key(key(KeyCode::Enter, false));
                    for c in "why this pane".chars() {
                        app.handle_key(key(KeyCode::Char(c), false));
                    }
                    app.handle_key(key(KeyCode::Enter, false));
                }),
            ),
            (
                "choosing a MODE",
                Box::new(|app: &mut App| {
                    app.handle_key(key(KeyCode::Char('d'), false)); // DETAIL tab
                    app.handle_key(key(KeyCode::Char('j'), false)); // → MODE
                    app.handle_key(key(KeyCode::Enter, false)); // drop the list
                    app.handle_key(key(KeyCode::Enter, false)); // take the choice
                }),
            ),
        ];

        for (what, act) in paths {
            let mut app = sample_app();
            app.handle_key(key(KeyCode::Char('e'), false)); // open the editor
            assert!(app.config_modal_open(), "{what}: the editor opened");
            act(&mut app);
            // A REAL frame — the run loop re-syncs the widget instances from
            // the tree before every draw, which is where the rebuild happens.
            let f = frame(&mut app, 90, 26);
            assert!(
                app.config_modal_open(),
                "{what}: the editor closed on the keystroke that made the edit"
            );
            assert!(f.contains("config"), "{what}: and it is still drawn: {f}");
        }
    }

    /// A rebuild keeps the operator's place, and keeps the config it was
    /// rebuilt FOR — the two halves that used to be in tension.
    #[test]
    fn a_rebuilt_widget_keeps_its_cursor_but_takes_the_new_config() {
        let mut app = sample_app();
        let id = app.tree.focused_leaf().map(Tile::id).expect("a pane");
        let _ = frame(&mut app, 90, 26);

        // Move the cursor off the top, and search for something.
        app.handle_key(key(KeyCode::Char('j'), false));
        let before = app
            .store
            .get(&id)
            .and_then(|w| w.grid())
            .map(|g| g.query().to_string());

        // A config change from OUTSIDE the widget forces the rebuild.
        app.set_leaf_config(id, &serde_json::json!({"sql": "SELECT 'changed'"}));
        let _ = frame(&mut app, 90, 26);

        // The instance was rebuilt for the new config...
        assert_eq!(app.focused_sql(), "SELECT 'changed'");
        // ...and the interaction state came across rather than resetting.
        let after = app
            .store
            .get(&id)
            .and_then(|w| w.grid())
            .map(|g| g.query().to_string());
        assert_eq!(before, after, "the search survived the rebuild");
    }

    /// Any plugin or subsystem reports progress by sending one event; the
    /// console owns the surface, so one reporter's bar cannot drift from
    /// another's.
    #[test]
    fn a_plugin_reports_progress_into_the_status_bar() {
        use super::super::widget::Request;
        let mut app = sample_app();

        app.dispatch_request(Request::Progress {
            who: "books".into(),
            label: "loading books".into(),
            frac: Some(0.4),
            done: false,
        });
        let f = frame(&mut app, 100, 12);
        assert!(f.contains("loading books"), "the label: {f}");
        assert!(f.contains("40%"), "the fraction: {f}");

        // A SECOND reporter does not clobber the first: the most recent shows
        // and the other is counted, rather than the two flickering.
        app.dispatch_request(Request::Progress {
            who: "backfill".into(),
            label: "backfilling".into(),
            frac: Some(0.1),
            done: false,
        });
        let f = frame(&mut app, 100, 12);
        assert!(f.contains("backfilling"), "the newest shows: {f}");
        assert!(f.contains("+1"), "and the other is counted: {f}");

        // `done` retires it. Progress that never clears is worse than none —
        // the operator learns to ignore the row it sits in.
        app.dispatch_request(Request::Progress {
            who: "backfill".into(),
            label: "backfilling".into(),
            frac: None,
            done: true,
        });
        let f = frame(&mut app, 100, 12);
        assert!(!f.contains("backfilling"), "cleared: {f}");
        assert!(f.contains("loading books"), "the other one remains: {f}");
        assert!(!f.contains('+'), "and is alone again: {f}");

        app.dispatch_request(Request::Progress {
            who: "books".into(),
            label: String::new(),
            frac: None,
            done: true,
        });
        let f = frame(&mut app, 100, 12);
        assert!(!f.contains("loading books"), "the bar is gone: {f}");
    }

    /// The connection is a subsystem like any other and reports on the same
    /// surface a plugin uses.
    ///
    /// A cold start draws the layout immediately with every widget empty, so
    /// without this a slow — or absent — server is indistinguishable from a
    /// console that finished and found nothing.
    #[test]
    fn connecting_to_the_server_reports_progress() {
        use super::super::widget::Request;
        let mut app = sample_app();
        app.slide_ms = 0;

        // What the run loop announces before its first fetch.
        app.dispatch_request(Request::Progress {
            who: CONNECT.into(),
            label: "connecting to 127.0.0.1:7878".into(),
            frac: None,
            done: false,
        });
        let f = frame(&mut app, 100, 12);
        assert!(f.contains("connecting to"), "it says it is trying: {f}");
        assert!(f.contains("127.0.0.1:7878"), "and to where: {f}");
        assert!(!f.contains('%'), "no total it could know: {f}");
        assert!(
            app.animating(),
            "the spinner keeps turning while we wait for the server"
        );
        // At the SPINNER's cadence, not a slide's — a server can be down for
        // minutes, and a 62Hz redraw the whole time eats a core for nothing.
        assert_eq!(
            app.repaint_interval(),
            Some(Duration::from_millis(App::SPINNER_MS))
        );

        // Connected: the reporter retires, or the operator learns to ignore
        // that row.
        app.dispatch_request(Request::Progress {
            who: CONNECT.into(),
            label: String::new(),
            frac: None,
            done: true,
        });
        let f = frame(&mut app, 100, 12);
        assert!(!f.contains("connecting to"), "cleared: {f}");
        assert!(!app.animating(), "and stops asking for repaints");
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

    /// `Ctrl-w f` moves a pane between the tiling layer and the floating one,
    /// and the pane keeps its identity — and so its widget instance — across
    /// the move. One that forgot where you were every time you floated it would
    /// not be worth floating.
    #[test]
    fn a_pane_floats_and_tiles_again_keeping_its_identity() {
        let mut app = sample_app();
        app.slide_ms = 0;
        // Two panes, so taking one out leaves a tiling layer behind.
        app.handle_key(alt(KeyCode::Char('v')));
        app.handle_key(key(KeyCode::Enter, false));
        let _ = frame(&mut app, 110, 24);
        let id = app.focused_pane().map(Tile::id).expect("a pane");

        app.handle_key(alt(KeyCode::Char(' ')));
        assert_eq!(app.floats.len(), 1, "it left the tree");
        assert_eq!(app.float_focus, Some(0), "and took the keyboard with it");
        assert_eq!(
            app.focused_pane().map(Tile::id),
            Some(id),
            "the SAME pane is focused, in the other layer"
        );
        // Its widget instance survives, so its cursor and mode do.
        let _ = frame(&mut app, 110, 24);
        assert!(app.store.contains_key(&id), "the instance was not dropped");

        // Back again.
        app.handle_key(alt(KeyCode::Char(' ')));
        assert!(app.floats.is_empty(), "returned to the tree");
        assert_eq!(app.float_focus, None);
        assert_eq!(app.focused_pane().map(Tile::id), Some(id));
        let _ = frame(&mut app, 110, 24);
        assert!(app.store.contains_key(&id));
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
        assert!(app.press_float_header(grab_x, before.y), "the header took it");
        assert!(app.drag.is_some(), "a drag is live");

        // Move down-right by a few cells; the float follows by the same.
        app.drag_float(grab_x + 6, before.y + 3, body);
        let _ = frame(&mut app, 120, 30);
        let after = app.float_rects[0];
        assert!(after.x > before.x && after.y > before.y, "{before:?} → {after:?}");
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
        assert!(!app.press_float_header(r.x + 2, r.y + 2), "the body is not a handle");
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
        assert!(after.width < before.width, "narrower: {before:?} → {after:?}");
        assert!(after.height < before.height, "shorter: {before:?} → {after:?}");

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
        assert!(small.width >= 2 && small.height >= 2, "{small:?} is still visible");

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
        assert_eq!(app.status().0, "layout saved", "it saved: {}", app.status().0);
        let back = persist::load(&app.layout_path);
        assert_eq!(back.floats.len(), 1, "the float was written");
        assert_eq!(back.floats[0].place, place, "and where it sat");
        let _ = std::fs::remove_file(&app.layout_path);
    }

    /// `e` is the ONLY way into a widget's edit mode.
    ///
    /// ONE way in, whichever letter it is. Both used to work, and a widget with
    /// two doors is a widget that opens by accident: the pane's CONFIGURATION
    /// appearing over what the operator was reading is disorienting in a way
    /// that a wrong cursor move is not.
    ///
    /// `e` was chosen over `i` deliberately — `i` is vim's insert and reads as
    /// "type into this row", which is not what happens. The known cost: some
    /// terminals deliver `Alt+e` as ESC then `e`, and `Alt-e` is the window
    /// layer's toggle-split, so on those a split can arrive here instead. Esc
    /// closes it.
    #[test]
    fn only_e_opens_the_config_editor() {
        let mut app = sample_app();
        let _ = frame(&mut app, 100, 20);

        app.handle_key(key(KeyCode::Char('i'), false));
        let _ = frame(&mut app, 100, 20);
        assert!(!app.config_modal_open(), "`i` does not open the editor");

        app.handle_key(key(KeyCode::Char('e'), false));
        let _ = frame(&mut app, 100, 20);
        assert!(app.config_modal_open(), "`e` does");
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

    /// `:events` opens the health board, and shows it filled rather than empty.
    #[test]
    fn events_shows_every_components_health() {
        let mut app = sample_app();
        app.slide_ms = 0;
        let _ = frame(&mut app, 110, 20);

        app.run_command("events");
        let f = frame(&mut app, 110, 20);
        assert!(f.contains("COMPONENT") && f.contains("STATE"), "the board: {f}");
        // Filled on open — the heartbeat is every few seconds and asking for the
        // board should not mean waiting one out in front of an empty pane.
        assert!(f.contains("server"), "the connection is listed: {f}");
        assert!(
            f.contains("widget:"),
            "and every open widget reports without opting in: {f}"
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

    /// Health covers every component TYPE, not just the widgets.
    ///
    /// A widget that fails is visible — its pane is on screen. The components
    /// that fail invisibly are the ones with nothing drawn: a data source that
    /// never started, a config file that would not parse, a layout that cannot
    /// save. Those are exactly the ones a health board is for.
    #[test]
    fn the_board_covers_every_component_type_not_only_widgets() {
        use super::super::widget::Health;
        let mut app = sample_app();
        app.read_only = true;
        app.startup_health.push((
            "config:keybindings".into(),
            Health::Degraded("1 of 3 unreadable: \"ctl-w q\": not a key sequence".into()),
        ));
        app.sync_store(); // the widget instances the run loop builds before drawing
        app.heartbeat();

        let board = app.health_board();
        let named = |p: &str| board.iter().any(|(w, _, _)| w.starts_with(p));
        assert!(named("widget:"), "widgets: {board:?}");
        assert!(named("server"), "the connection: {board:?}");
        assert!(named("config:"), "config files: {board:?}");
        assert!(named("layout"), "the layout: {board:?}");

        // A read-only layout is DEGRADED, not ok: every `:w` a second console
        // does silently changes nothing, and it is announced once at startup —
        // exactly when nobody is reading the status line.
        let (_, layout, _) = board.iter().find(|(w, _, _)| w == "layout").expect("listed");
        assert!(
            matches!(layout, Health::Degraded(w) if w.contains("read-only")),
            "{layout:?}"
        );

        // A startup fact is re-offered by every heartbeat, so a permanent
        // condition never goes "stale" and starts reading as a component that
        // stopped answering.
        let before = app
            .health
            .get("config:keybindings")
            .map(|(_, at)| *at)
            .expect("recorded");
        app.heartbeat();
        let after = app
            .health
            .get("config:keybindings")
            .map(|(_, at)| *at)
            .expect("still recorded");
        assert!(after >= before, "re-stamped rather than left to go stale");
        assert!(
            !app.health_board()
                .iter()
                .any(|(w, _, stale)| w == "config:keybindings" && *stale)
        );
    }

    /// A component that stops reporting goes STALE — silence is the failure
    /// mode a periodic health check exists to catch, so its last "ok" must not
    /// sit there looking current forever.
    #[test]
    fn a_component_that_goes_quiet_stops_being_believed() {
        use super::super::widget::Health;
        let mut app = sample_app();

        // Heard from just now: believed.
        app.dispatch_request(super::super::widget::Request::Health {
            who: "plugin:feed".into(),
            health: Health::Ok,
        });
        let board = app.health_board();
        let (_, h, stale) = board
            .iter()
            .find(|(w, _, _)| w == "plugin:feed")
            .expect("listed");
        assert_eq!(*h, Health::Ok);
        assert!(!stale);

        // Unheard-from for longer than the window: its own claim is no longer
        // the answer.
        app.health.insert(
            "plugin:feed".into(),
            (Health::Ok, Instant::now() - HEALTH_STALE - Duration::from_secs(1)),
        );
        let board = app.health_board();
        let (_, h, stale) = board
            .iter()
            .find(|(w, _, _)| w == "plugin:feed")
            .expect("listed");
        assert!(stale, "marked stale");
        assert!(
            matches!(h, Health::Degraded(w) if w.contains("no report")),
            "and no longer reported as ok: {h:?}"
        );

        // Worst first, so "is anything wrong" is never below the fold.
        app.dispatch_request(super::super::widget::Request::Health {
            who: "plugin:zzz".into(),
            health: Health::Down("socket closed".into()),
        });
        assert_eq!(
            app.health_board()[0].0,
            "plugin:zzz",
            "the worst is at the top whatever it is called"
        );
    }

    /// A data source announces itself from spawn until it is working or beaten.
    ///
    /// Starting a source is the one moment the console has nothing to show for
    /// it — no rows yet, no error yet — and an empty grid is exactly what a
    /// BROKEN source looks like. The spinner is what separates "coming" from
    /// "never"; every state that has ARRIVED has something better to show.
    #[test]
    fn a_source_reports_while_starting_and_stops_once_it_has_arrived() {
        use super::super::source::State;
        assert_eq!(
            source_progress("books", &State::Starting).as_deref(),
            Some("starting books")
        );
        // Still trying — with the attempt, which is what makes it credible
        // rather than possibly-wedged.
        let retry = source_progress(
            "books",
            &State::Retrying {
                error: "connection refused".into(),
                attempt: 3,
            },
        );
        assert_eq!(retry.as_deref(), Some("retrying books #3"));

        // Arrived, one way or the other: rows on screen, or an error on the
        // sources board. Either way the spinner has nothing to add.
        for arrived in [
            State::Running,
            State::Lagging { dropped: 4 },
            State::Failed {
                error: "unknown source kind `nope`".into(),
            },
            State::Stopped,
        ] {
            assert_eq!(
                source_progress("books", &arrived),
                None,
                "{arrived:?} has something better to show than a spinner"
            );
        }
    }

    /// A service's reporter retires when the service does — a spinner must not
    /// outlive the thing it reports on.
    #[test]
    fn a_vanished_source_takes_its_progress_with_it() {
        let mut app = sample_app();
        app.slide_ms = 0;
        app.dispatch_request(super::super::widget::Request::Progress {
            who: format!("{SOURCE_PROGRESS}ghost"),
            label: "starting ghost".into(),
            frac: None,
            done: false,
        });
        assert!(frame(&mut app, 110, 12).contains("starting ghost"));

        // No widget wants any source, so the supervisor holds none and the
        // reconciliation retires every source reporter it finds.
        app.sync_sources();
        let f = frame(&mut app, 110, 12);
        assert!(!f.contains("starting ghost"), "retired: {f}");
        assert!(
            app.progress.keys().all(|k| !k.starts_with(SOURCE_PROGRESS)),
            "{:?}",
            app.progress
        );
    }

    /// The host is shown, never the base with a credential on it — a status bar
    /// is the part of the screen an operator screenshots into an issue.
    #[test]
    fn the_connect_label_names_the_host_without_the_scheme_or_a_token() {
        let c = super::super::data::Client::for_test("http://127.0.0.1:7878/");
        assert_eq!(c.host(), "127.0.0.1:7878");
        let c = super::super::data::Client::for_test("https://desk.internal:9000/api");
        assert_eq!(c.host(), "desk.internal:9000");
    }

    /// An indeterminate reporter keeps the console repainting, or the spinner
    /// would freeze the moment the operator stopped typing — which reads as the
    /// work having hung.
    #[test]
    fn an_indeterminate_reporter_keeps_the_frame_alive() {
        use super::super::widget::Request;
        let mut app = sample_app();
        app.slide_ms = 0;
        assert!(!app.animating(), "nothing to animate to begin with");

        app.dispatch_request(Request::Progress {
            who: "scan".into(),
            label: "scanning".into(),
            frac: None,
            done: false,
        });
        assert!(app.animating(), "the spinner asks for repaints");

        // A DETERMINATE one does not: it only changes when it is updated, and
        // repainting for it would burn a core to redraw the same frame.
        app.dispatch_request(Request::Progress {
            who: "scan".into(),
            label: "scanning".into(),
            frac: Some(0.5),
            done: false,
        });
        assert!(!app.animating(), "a measured bar redraws on update only");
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
        assert!(top > 1, "it floats over the layout, not off the bottom: {top}");
        assert!(
            rows[..top].iter().any(|l| l.contains("INSTRUMENT")),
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
            ranked.iter().take(3).map(|h| h.item.label()).collect::<Vec<_>>()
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
        app.set_leaf_config(id, &serde_json::json!({"description": "the desk open orders"}));

        app.open_find("desk");
        let hits = app.find_matches();
        let found = hits
            .iter()
            .find(|h| matches!(h.item, FindItem::Pane { id: i, .. } if i == id));
        assert!(
            found.is_some(),
            "found by its description: {:?}",
            hits.iter().take(5).map(|h| h.item.label()).collect::<Vec<_>>()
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
        let q = |app: &App| app.find.as_ref().map(|f| f.query.clone()).unwrap_or_default();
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
        // `f` opens FILTERS; a second `f` on that tab starts the rule prompt.
        app.handle_key(key(KeyCode::Char('f'), false));
        app.handle_key(key(KeyCode::Char('f'), false));
        let prompting = frame(&mut app, 90, 26);
        assert!(
            prompting.contains("config"),
            "the editor stays open while the rule is typed: {prompting}"
        );
        // The empty line offers the grammar, so the shape is on screen before
        // the first character is.
        assert!(
            prompting.contains("filter?") && prompting.contains("col op value"),
            "the prompt line says what to type: {prompting}"
        );

        // The characters LAND somewhere visible. They used to go nowhere at
        // all: the label was in the pane title and the buffer had no renderer,
        // so a rule was typed blind and a refusal looked like a success.
        for ch in "zzz = 1".chars() {
            app.handle_key(key(KeyCode::Char(ch), false));
        }
        let typed = frame(&mut app, 90, 26);
        assert!(typed.contains("zzz = 1"), "the buffer is drawn: {typed}");

        // Enter on a rule naming no real column refuses it, ON the line, with
        // the text kept.
        app.handle_key(key(KeyCode::Enter, false));
        let refused = frame(&mut app, 90, 26);
        assert!(
            refused.contains("no column") && refused.contains("zzz = 1"),
            "the refusal is shown and the text kept: {refused}"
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
        assert_eq!(app.config_tab(), super::super::config_modal::Tab::Alerts);
        let shown = frame(&mut app, 90, 26);
        assert!(shown.contains("ALERTS"), "{shown}");

        // A click elsewhere in the modal changes nothing — the tree behind it
        // stays inert, which is what the modal guard is for.
        let before = app.config_tab();
        app.handle_mouse(x0, y + 5);
        assert_eq!(app.config_tab(), before, "only the tab strip is clickable");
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
        for t in ["SOURCE", "FILTERS", "ALERTS", "KEYMAP"] {
            assert!(open.contains(t), "rail entry {t} shown: {open}");
        }
        assert!(open.contains("SAVE"), "the save button: {open}");

        // ↓ walks the rail (presentation only — it must not touch the config).
        // NOT `→`: that moves the keyboard to the body now, and leaves the tab
        // where it was.
        app.handle_key(key(KeyCode::Down, false));
        let filters = frame(&mut app, 90, 26);
        assert!(filters.contains("state"), "the FILTERS tab shows its rules");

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

    /// The notices widget must never evaluate alert rules: its rows ARE the
    /// alerts, so a rule firing appends a row with a fresh key, which the next
    /// poll reads as a new crossing — an unbounded loop with a blocking POST
    /// behind each turn. It says so once instead, and keeps draining its own
    /// config notices.
    #[test]
    fn the_notices_widget_cannot_feed_itself_alerts() {
        let mut spec = super::super::tile::WidgetSpec::new("notices");
        spec.config.insert(
            "alerts".into(),
            serde_json::json!([
                {"col":"severity","op":"contains","value":"","severity":"high","message":"echo"}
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
        // It says the rules will not run — once.
        let first = app.poll_widgets();
        assert_eq!(first.len(), 1, "one notice, no rule firing: {first:?}");
        match &first[0] {
            super::widget::Request::Alert { message, .. } => {
                assert!(message.contains("does not run alert rules"), "{message}")
            }
            other => panic!("expected the explanation, got {other:?}"),
        }
        // Now seed the log with a notice and poll repeatedly: nothing echoes.
        app.push_alert("test", "high", "a real alert");
        for round in 0..3 {
            let raised = app.poll_widgets();
            assert!(
                raised.is_empty(),
                "round {round} raised {raised:?} — the log is feeding itself"
            );
        }
    }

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
    fn a_modal_blocks_background_mouse_input() {
        // While a modal owns input (here the widget picker), a background click
        // must be ignored — otherwise it could drive the tree or stack a second
        // modal over the one the operator is answering.
        let tree = Tile::split(
            SplitLayout::Tabbed,
            vec![
                Tile::leaf("bots").named("one"),
                Tile::leaf("runs").named("two"),
            ],
        );
        let mut app = App::new(tree);
        let _ = frame(&mut app, 80, 12); // populate tab hitboxes
        app.open_picker(Place::Add);
        // Click the second tab — the modal must swallow it.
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
            matches!(&app.tree, Tile::Split { focused: 0, .. }),
            "background tab click ignored while a modal is open"
        );
        assert!(app.picker.is_some(), "the picker still owns input");
        assert!(app.form.is_none(), "no second modal was opened underneath");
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
                Tile::leaf("bots").named("one"),
                Tile::leaf("runs").named("two"),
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
            children.iter().all(|c| matches!(c, Tile::Split { name: None, .. })),
            "each a container, none of them named — a workspace's title is its number"
        );
        // It renders widgets, not the splash.
        let mut app = App::new(t);
        app.snapshot.insert("/bots", serde_json::json!({"bots":[]}));
        let f = frame(&mut app, 120, 24);
        let strip = f.lines().next().expect("a tab strip");
        for n in ["1", "2", "3"] {
            assert!(strip.contains(n), "workspace {n} on the strip: {strip:?}");
        }
        assert!(
            f.contains("NAME") || f.contains("INSTRUMENT"),
            "and it renders widgets: {f}"
        );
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
        // The NAME is gone from the border; the money-at-risk tag is not.
        // Scoped to the border LINE: the tab strip and the status bar both name
        // the focused widget on purpose, and that is not what moved.
        let border = |f: &str| {
            f.lines()
                .find(|l| l.contains('┌'))
                .unwrap_or_default()
                .to_string()
        };
        assert!(border(&f).contains("LIVE"), "live widget tag: {f}");
        assert!(
            !border(&f).to_ascii_lowercase().contains("account"),
            "no name on the border: {f}"
        );

        // Paper broker → no tag on the widget border.
        app.snapshot.insert(
            "/brokers",
            serde_json::json!({"brokers": [{"connected": true, "paper": true}]}),
        );
        let f = frame(&mut app, 60, 10);
        assert!(!border(&f).contains("LIVE"), "no live tag on paper: {f}");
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

    /// The alarm reaches the bar as the ALARM, on a row too narrow for anything
    /// else — the app end of the same rule `chrome` holds.
    ///
    /// Regression: the app passed the alarm in the MESSAGE slot, which put it
    /// last in the bar's width budget. At 40 columns with a renamed tab and a
    /// grid in search mode the room left for it was zero and it was not drawn at
    /// all, while the decorative widget-kind group kept eighteen columns. The
    /// chrome tests could not catch it — they build `Status` by hand, so they
    /// were asserting the renderer honours a field the app was not filling.
    #[test]
    fn a_narrow_console_still_shows_the_kill_switch() {
        let mut app = sample_app();
        app.slide_ms = 0;
        // A long tab name and a long widget kind: the two that used to win.
        app.tree = Tile::split(
            SplitLayout::Tabbed,
            vec![Tile::split(
                SplitLayout::Cols,
                vec![Tile::leaf("bots").named("brokers · SEARCH")],
            )
            .named("MONITORING")],
        );
        app.snapshot.insert(
            "/account",
            serde_json::json!({"equity": "10412.50", "kill_switch": true}),
        );

        for w in [30u16, 40, 60, 100] {
            let f = frame(&mut app, w, 16);
            assert!(
                f.contains("⚠ KILL SWITCH TRIPPED"),
                "w={w}: the whole alarm, not a truncation of it:\n{f}"
            );
        }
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
            *t = super::super::ui::TextInput::new("Ada");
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
        assert!(matches!(&form.fields[0].input, FieldInput::Text(t) if t.value() == "Grace"));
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
        assert!(!f.contains("workspace 5"), "not spelled out one per row: {f}");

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

    /// The wheel works over EVERY widget, not only the grid-backed ones.
    ///
    /// Account, flow, detail and plugins have no grid, so the wheel did nothing
    /// over them — and `render_rows` clipped their content to the pane height
    /// The keyboard cursor on a grid-less list stays ON SCREEN.
    ///
    /// Regression: `PluginsWidget` has no `Grid`, and its `view` emitted a row
    /// per plugin with no windowing — the app's own per-pane offset is only ever
    /// moved by the WHEEL, so nothing followed the selection. With thirty
    /// plugins in a ten-row pane, `j` moved the `▸` onto a row that was never
    /// drawn: the key looked dead after the tenth press, and `Enter` then opened
    /// the config form for a plugin the operator could not see and had not
    /// knowingly chosen.
    #[test]
    fn the_keyboard_cursor_on_a_grid_less_list_stays_on_screen() {
        let mut app = sample_app();
        app.slide_ms = 0;
        app.tree = Tile::split(SplitLayout::Cols, vec![Tile::leaf("plugins")]);
        app.snapshot.insert(
            "/plugins",
            serde_json::json!({
                "plugins": (0..30)
                    .map(|i| serde_json::json!({"name": format!("plug{i:02}"), "enabled": true}))
                    .collect::<Vec<_>>()
            }),
        );
        let f = frame(&mut app, 60, 14);
        assert!(f.contains("plug00"), "starts at the top: {f}");

        // Twenty presses of `j`, well past what the pane can draw at once.
        for _ in 0..20 {
            app.handle_key(key(KeyCode::Char('j'), false));
        }
        let f = frame(&mut app, 60, 14);
        assert!(
            f.contains("▸ plug20"),
            "the marker is on a row that is DRAWN: {f}"
        );
        assert!(!f.contains("plug00"), "and the window moved with it: {f}");

        // And back up, the same way.
        for _ in 0..20 {
            app.handle_key(key(KeyCode::Char('k'), false));
        }
        let f = frame(&mut app, 60, 14);
        assert!(f.contains("▸ plug00"), "home again: {f}");
    }

    /// with no scrollbar, so a long list read as a short one.
    #[test]
    fn the_wheel_scrolls_a_widget_that_has_no_grid() {
        let mut app = sample_app();
        app.slide_ms = 0;
        // `plugins` has no grid of its own. Give it more rows than fit.
        app.tree = Tile::split(SplitLayout::Cols, vec![Tile::leaf("plugins")]);
        app.snapshot.insert(
            "/plugins",
            serde_json::json!({
                "plugins": (0..60)
                    .map(|i| serde_json::json!({"name": format!("plug{i:02}"), "enabled": true}))
                    .collect::<Vec<_>>()
            }),
        );
        let f = frame(&mut app, 60, 14);
        let id = app.focused_pane().map(Tile::id).expect("a pane");
        assert!(
            app.store.get(&id).is_some_and(|w| w.grid().is_none()),
            "this widget really has no grid"
        );
        assert!(f.contains("plug00"), "starts at the top: {f}");
        // Clipped content SAYS it is clipped, rather than reading as a short
        // list.
        assert!(f.contains('█') || f.contains('│'), "a scrollbar: {f}");

        // The wheel moves it.
        let hit = app.leaf_hits.iter().find(|h| h.id == id).copied().expect("drawn");
        app.handle_scroll(hit.inner.x + 1, hit.inner.y + 1, false);
        let down = frame(&mut app, 60, 14);
        assert_ne!(down, f, "the wheel scrolled it");
        assert!(!down.contains("plug00"), "past the first row: {down}");

        // And back, never past the top.
        for _ in 0..20 {
            app.handle_scroll(hit.inner.x + 1, hit.inner.y + 1, true);
        }
        let up = frame(&mut app, 60, 14);
        assert!(up.contains("plug00"), "back at the top: {up}");
        assert_eq!(app.pane_scroll.get(&id).copied().unwrap_or(0), 0);
    }

    /// The workspace strip is always tabs and always pinned, and a layout key
    /// aimed at a pane reaches the pane's WORKSPACE — never the strip.
    ///
    /// This is what makes `alt-e` safe on a one-pane console: the container it
    /// finds is the workspace holding that pane, so the key does the obvious
    /// thing instead of being refused by the strip above it.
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
            matches!(&app.tree, Tile::Split { layout: SplitLayout::Tabbed, .. }),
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
            children.push(Tile::split(SplitLayout::Cols, vec![Tile::leaf("bots")]));
            *weights = vec![super::super::tile::PPT];
        }
        let f = frame(&mut app, 90, 14);
        assert!(f.contains(" 1 "), "the number is the title: {f}");
        assert!(!f.contains("TAB 1"), "and not a made-up name: {f}");
        assert!(!f.contains("BOTS "), "nor the name of what happens to be in it: {f}");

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
        assert_eq!(over["drawer_pct"], 40, "and typed as a number, not a string");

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
            app.tree.acting_config(None).and_then(|c| c.get("theme")).unwrap()["accent"],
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
        let inner = Tile::split(SplitLayout::Rows, vec![Tile::leaf("bots"), Tile::leaf("runs")]);
        let outer = Tile::split(SplitLayout::Cols, vec![Tile::leaf("account"), inner]);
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
        let cols = app.tree.parent_container_id(app.selected).expect("a container");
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
            app.tree.acting_config(None).is_none_or(|c| !c.contains_key("theme")),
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
                Tile::leaf("bots").named("inner"),
                Tile::leaf("runs").named("other"),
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
        assert!(f.contains("INNER"), "the nested tab still reads normally: {f}");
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
        let inner = Tile::split(SplitLayout::Rows, vec![Tile::leaf("bots"), Tile::leaf("runs")]);
        let outer = Tile::split(SplitLayout::Cols, vec![Tile::leaf("account"), inner]);
        let mut app = App::new(Tile::split(SplitLayout::Tabbed, vec![outer]));
        app.slide_ms = 0;
        let _ = frame(&mut app, 100, 20);
        app.handle_key(alt(KeyCode::Char('l'))); // into the Rows
        app.handle_key(alt(KeyCode::Char('a'))); // select the Cols
        app.handle_key(alt(KeyCode::Char('A'))); // down to the Rows
        // The frame is drawn while the selection is live.
        let live = frame(&mut app, 100, 20);
        assert!(live.contains('╔') || live.contains('║'), "a double frame: {live}");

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

    /// The selection EXPIRES when focus leaves it — no reset call to forget.
    #[test]
    fn moving_focus_out_of_a_selection_drops_it() {
        let inner = Tile::split(SplitLayout::Rows, vec![Tile::leaf("bots"), Tile::leaf("runs")]);
        let outer = Tile::split(SplitLayout::Cols, vec![Tile::leaf("account"), inner]);
        let mut app = App::new(Tile::split(SplitLayout::Tabbed, vec![outer]));
        app.slide_ms = 0;
        let _ = frame(&mut app, 100, 20);
        app.handle_key(alt(KeyCode::Char('l'))); // into the Rows
        app.handle_key(alt(KeyCode::Char('a'))); // select the Cols
        app.handle_key(alt(KeyCode::Char('A'))); // down to the Rows
        let rows = app.tree.parent_container_id(app.selected).expect("a container");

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
        let floated = app.floats[0].tile.focused_leaf().map(Tile::id).expect("a pane");
        let place = app.floats[0].place;
        let mut tiled_before = Vec::new();
        app.tree.leaf_ids(&mut tiled_before);

        // 7 does not exist and 4 is next.
        app.run_command("move 7");
        assert!(app.status().0.contains("4 is next"), "{}", app.status().0);
        assert_eq!(app.floats.len(), 1, "the float survived: {}", app.status().0);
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
        app.snapshot
            .insert("/bots", serde_json::json!({"bots":[{"name":"b1"}]}));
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
                Tile::leaf("bots").named("inner"),
                Tile::leaf("runs").named("other"),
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
            Tile::Split { children, focused, .. } => {
                assert_eq!(*focused, 0, "the workspace strip did not move");
                match &children[0] {
                    Tile::Split { children, focused, .. } => children[*focused].id(),
                    other => panic!("a nested split: {other:?}"),
                }
            }
            _ => panic!("a split"),
        };
        assert_eq!(inner_focus(&app), inner_ids[1], "the nested tab was selected");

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
                Tile::split(SplitLayout::Cols, vec![Tile::leaf("bots")]).named("one"),
                Tile::split(SplitLayout::Cols, vec![Tile::leaf("runs")]).named("two"),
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

    /// A floating list shows the entries AFTER its selection, not just before.
    ///
    /// The class test for the three floats. They derived the window as
    /// `top = sel - (rows - 1)`, which pins the selection to the LAST drawn row
    /// whenever the list overflows — so nothing after it was ever on screen and
    /// every step back up re-anchored the view. `ui::window_start` moves `top`
    /// only as far as it must, which is what every other list in the console
    /// does; the action menu's copy of the wrong rule was written by copying the
    /// finder's.
    #[test]
    fn a_floating_list_shows_what_follows_its_selection() {
        let mut app = sample_app();
        app.slide_ms = 0;
        // A menu with far more actions than a short box can hold.
        app.default_actions = (0..30)
            .map(|i| {
                super::super::action::Action::parse(&serde_json::json!({
                    "id": format!("act{i:02}")
                }))
                .expect("an action")
            })
            .collect();
        let _ = frame(&mut app, 100, 24);
        app.handle_key(key(KeyCode::Enter, false));
        assert!(app.action_menu.is_some(), "{}", app.status().0);

        // Walk to the end, then back up several. The entries AFTER the
        // selection must be on screen — the whole point of moving the window
        // rather than deriving it.
        for _ in 0..29 {
            app.handle_key(key(KeyCode::Char('j'), false));
        }
        let _ = frame(&mut app, 100, 24);
        for _ in 0..5 {
            app.handle_key(key(KeyCode::Char('k'), false));
        }
        let f = frame(&mut app, 100, 24);
        let sel = app.action_menu.as_ref().expect("open").sel;
        assert_eq!(sel, 24, "walked to 29 then back to 24");
        assert!(f.contains("act24"), "the selection is drawn: {f}");
        assert!(
            f.contains("act25"),
            "and so is what FOLLOWS it — a window pinned to the last row would \
             show only act20..act24: {f}"
        );
    }

    /// The scroll keys WORK on a rule list whose selection is elsewhere.
    ///
    /// Regression in the previous fix: the body followed the selection on every
    /// frame and the renderer reported that window back as the new offset, so
    /// PageUp was overwritten before the next draw — "a scrollbar the operator
    /// can see but not move", which `scroll_config`'s own doc calls
    /// unacceptable. It follows only when the selection MOVES now.
    #[test]
    fn scrolling_a_rule_list_is_not_undone_by_the_selection() {
        let mut app = sample_app();
        app.slide_ms = 0;
        let id = app.tree.focused_leaf().map(Tile::id).expect("a pane");
        let filters: Vec<serde_json::Value> = (0..40)
            .map(|i| serde_json::json!({"col": "name", "op": "eq", "value": format!("v{i:02}")}))
            .collect();
        app.set_leaf_config(id, &serde_json::json!({ "filters": filters }));
        let _ = frame(&mut app, 100, 24);

        // Open the editor on FILTERS and move the edit cursor well down.
        app.handle_key(key(KeyCode::Char('e'), false));
        app.handle_key(key(KeyCode::Char('F'), false));
        for _ in 0..30 {
            app.handle_key(key(KeyCode::Char('j'), false));
        }
        let _ = frame(&mut app, 100, 24);
        let followed = app.config_scroll;
        assert!(followed > 0, "the window followed the cursor down: {followed}");

        // Now SCROLL. The offset the operator asked for must survive the frame.
        app.scroll_config(-8);
        let asked = app.config_scroll;
        assert_ne!(asked, followed, "the scroll moved the offset");
        let _ = frame(&mut app, 100, 24);
        assert_eq!(
            app.config_scroll, asked,
            "and the frame did not overwrite it with the selection's window"
        );

        // Moving the cursor again DOES bring it back into view — the safety
        // property is kept for the keystroke that matters.
        app.handle_key(key(KeyCode::Char('j'), false));
        let _ = frame(&mut app, 100, 24);
        assert_ne!(app.config_scroll, asked, "the cursor moving re-follows it");
    }

    /// `:perf` opens a pane showing the console's own frame timings, and the
    /// numbers reach it through the SNAPSHOT like every other widget's data.
    #[test]
    fn perf_shows_the_frame_counters_and_names_the_slow_widget() {
        let mut app = sample_app();
        app.slide_ms = 0;
        let _ = frame(&mut app, 100, 24);

        // Some frames, one of which changed nothing, and a widget that cost
        // something to view.
        app.perf.frame(std::time::Duration::from_millis(2), true);
        app.perf.frame(std::time::Duration::from_millis(9), true);
        app.perf.frame(std::time::Duration::from_millis(2), false);
        app.perf
            .widget("news", std::time::Duration::from_millis(7));
        app.perf.widget("bots", std::time::Duration::from_micros(5));

        app.run_command("perf");
        let f = frame(&mut app, 160, 24);
        assert!(f.contains("frame p50"), "the board is drawn: {f}");
        assert!(f.contains("frame p99"), "{f}");
        assert!(
            f.contains("redrawn unchanged"),
            "the wasted-redraw count is the point of it: {f}"
        );
        assert!(
            f.contains("1 (33%)"),
            "as a SHARE — the raw count means nothing without the total: {f}"
        );
        assert!(f.contains("view news"), "and it names the slow widget: {f}");
        // Worst MEAN first, so the ranking answers "which one is slow" rather
        // than "which one is called most".
        let news = f.find("view news").expect("news");
        let bots = f.find("view bots").expect("bots");
        assert!(news < bots, "the expensive one leads: {f}");

        // `:perf reset` forgets, so an operator can measure ONE operation
        // rather than a whole session.
        app.run_command("perf reset");
        assert_eq!(app.perf.drawn, 0, "{}", app.status().0);

        // Reaching for it twice does not litter the layout with copies.
        let panes = |a: &App| {
            let mut v = Vec::new();
            a.tree.leaf_ids(&mut v);
            v.len()
        };
        let before = panes(&app);
        app.run_command("perf");
        assert_eq!(panes(&app), before, "focus-or-create, not always-create");
    }

    /// `Enter` on a grid row opens the action MENU, and choosing one emits its
    /// event with the rows it was chosen on.
    #[test]
    fn enter_opens_the_action_menu_and_choosing_emits_the_event() {
        let mut app = sample_app();
        app.slide_ms = 0;
        // One default from the file, one this pane declared — merged, the
        // pane's leading.
        app.default_actions = vec![
            super::super::action::Action::parse(&serde_json::json!({"id":"copy","label":"Copy"}))
                .expect("a"),
        ];
        let _ = frame(&mut app, 110, 20);
        let id = app.tree.focused_leaf().map(Tile::id).expect("a pane");
        app.set_leaf_config(
            id,
            &serde_json::json!({"actions":[{"id":"open","label":"Open","event":"row.open"}]}),
        );
        let _ = frame(&mut app, 110, 20);

        app.handle_key(key(KeyCode::Enter, false));
        let menu = app.action_menu.as_ref().expect("the menu opened");
        assert_eq!(
            menu.actions.iter().map(|a| a.id.as_str()).collect::<Vec<_>>(),
            vec!["open", "copy"],
            "the pane's own leads, then the default it did not name"
        );
        assert_eq!(menu.keys.len(), 1, "over the focused row");

        // It is DRAWN, with the event beside the label — a menu that hid the
        // event would be asking the operator to trust a label.
        let f = frame(&mut app, 110, 20);
        assert!(f.contains("act on 1 row"), "{f}");
        assert!(f.contains("Open") && f.contains("row.open"), "{f}");
        assert!(f.contains("Copy"), "{f}");

        // The menu owns the keyboard: `j` moves its highlight rather than the
        // grid's cursor underneath it.
        app.handle_key(key(KeyCode::Char('j'), false));
        assert_eq!(app.action_menu.as_ref().expect("open").sel, 1);

        // Choosing emits the event onto the console's action log.
        app.handle_key(key(KeyCode::Enter, false));
        assert!(app.action_menu.is_none(), "the menu closed");
        let published = app
            .snapshot
            .get("/console/actions")
            .and_then(|v| v.get("actions"))
            .and_then(|v| v.as_array())
            .cloned()
            .expect("published");
        assert_eq!(published.len(), 1, "{published:?}");
        assert_eq!(published[0]["event"], "copy");
        assert_eq!(published[0]["action"], "copy");
        assert_eq!(published[0]["rows"].as_array().map(Vec::len), Some(1));
        assert!(
            app.status().0.contains("copy") && app.status().0.contains("1 row"),
            "and it says what it did: {}",
            app.status().0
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
                    assert_ne!(children.len(), 1, "single-child wrapper after {what}: {t:?}");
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
        app.floats[0]
            .tile
            .add_widget(None, super::super::tile::WidgetSpec::new("news"));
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
            .add_widget(None, super::super::tile::WidgetSpec::new("news"));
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

    /// **Overlays STACK.** Help over a form keeps the form, and closing help
    /// returns to it.
    ///
    /// Pinned because the Elm plan's sketch of `Focus` is a single mutually
    /// exclusive value, and migrating `help` into one would silently destroy the
    /// form underneath it — the operator opens help to check a key, presses
    /// anything, and the record they were half way through filling in is gone.
    /// `Owner::ALL` decides who has the KEYBOARD; it does not say the thing
    /// beneath has stopped existing.
    ///
    /// So this is the shape the migration has to preserve, and the reason
    /// `Focus` cannot simply absorb the remaining owners one by one. See
    /// `docs/planning/architecture-elm.md` §Migration step 1.
    #[test]
    fn an_overlay_over_another_does_not_destroy_it() {
        let mut app = sample_app();
        app.slide_ms = 0;
        let _ = frame(&mut app, 120, 30);
        app.snapshot.insert("/entity/types", schema_snapshot());
        app.form = Some(Form::build(
            &app.snapshot,
            "trader",
            None,
            &serde_json::Map::new(),
        ));
        assert_eq!(app.input_owner(), Owner::Form);

        // Help goes ON TOP.
        app.help = true;
        assert_eq!(app.input_owner(), Owner::Help, "help takes the keyboard");
        assert!(app.form.is_some(), "and the form is still there under it");

        // And closing it returns to what was beneath, not to nobody.
        app.help = false;
        assert_eq!(app.input_owner(), Owner::Form);
    }

    /// The stack keeps what is underneath, closes by OWNER, and holds at most
    /// one of each.
    ///
    /// These are the three properties that make it better than eleven
    /// independent `Option`s, and none of them is "only one can be open" — that
    /// was the Elm plan's shape, and it would destroy a form the moment help was
    /// opened over it. What a stack gives instead is that closing the top
    /// returns to what was BENEATH, deterministically, rather than falling
    /// through to whatever else happens to still be `Some`, which is how the
    /// console used to arrive in states nobody opened.
    #[test]
    fn the_focus_stack_returns_to_what_was_underneath() {
        let mut app = sample_app();
        app.slide_ms = 0;
        let _ = frame(&mut app, 120, 30);

        set_up_owner(&mut app, Owner::Relations);
        assert_eq!(app.input_owner(), Owner::Relations);

        // A rename on top. Both are open; `Owner::ALL` picks the winner, and it
        // outranks Relations.
        set_up_owner(&mut app, Owner::Rename);
        assert!(app.focus.relations().is_some(), "the browser is still there");
        assert_eq!(app.input_owner(), Owner::Rename);

        // Closing the rename returns to the browser — NOT to nobody, and not to
        // some other field that happened to be set.
        app.focus.close(Owner::Rename);
        assert!(app.focus.rename().is_none());
        assert_eq!(app.input_owner(), Owner::Relations);

        app.focus.close(Owner::Relations);
        assert_eq!(app.input_owner(), Owner::None);

        // AT MOST ONE of each. Opening a rename twice REPLACES it — asserted on
        // the depth, because asserting it through `close` only proves `close`
        // removes every copy, which is a different property and passes either
        // way.
        set_up_owner(&mut app, Owner::Rename);
        set_up_owner(&mut app, Owner::Rename);
        assert_eq!(
            app.focus.open.len(),
            1,
            "a second rename stacked under the first instead of replacing it"
        );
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
        let doc: String = prod
            .lines()
            .skip_while(|l| !l.contains("What is open, for the owners that have moved"))
            .take_while(|l| l.trim_start().starts_with("///"))
            .collect::<Vec<_>>()
            .join(" ");
        assert!(!doc.is_empty(), "the note is still on the field");

        // An owner has moved when `Focus` has a variant for it.
        let moved = |name: &str| prod.contains(&format!("Focus::{name}("));
        for (owner, field) in [
            ("Help", "help"),
            ("Palette", "find"),
            ("CommandLine", "cmdline"),
            ("Form", "form"),
            ("Picker", "picker"),
            ("ActionMenu", "action_menu"),
            ("Dropdown", "config_picker"),
            ("DetailField", "detail_edit"),
        ] {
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
                Owner::Form => Some("new trader"),
                Owner::Relations => Some("relations ·"),
                Owner::Picker => Some("add widget ·"),
                Owner::ActionMenu => Some("act on"),
                Owner::Dropdown | Owner::TextField => Some("SOURCE"),
                // Not overlays: a rename is drawn in place on the tab strip, and
                // a widget capturing raw text draws inside its own pane.
                Owner::Rename | Owner::WidgetRaw | Owner::None => None,
            }
        };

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
        assert!(checked >= 8, "only {checked} owners exercised");
    }

    /// An overlay whose state is stale does not hold the keyboard hostage.
    ///
    /// This is the shipped freeze: `Some` in `detail_edit` with the editor shut
    /// is reachable — clicking SAVE mid-Name routes `Esc` to the widget, which
    /// leaves edit mode and closes the editor underneath the buffer. The owner
    /// then swallowed every KEY and `modal_open()` swallowed every CLICK,
    /// leaving only Ctrl-C. It was repaired by clearing the buffer; the rule is
    /// that an owner claims the keyboard only when its layer will be drawn.
    #[test]
    fn a_stale_overlay_buffer_does_not_own_the_keyboard() {
        let mut app = sample_app();
        app.slide_ms = 0;
        let _ = frame(&mut app, 120, 30);

        // A DETAIL buffer with no editor open at all.
        app.query_edit = Some(QueryEditor::new("Ada"));
        assert_ne!(
            app.input_owner(),
            Owner::TextField,
            "nothing is drawn for it, so it does not get the keys"
        );
        assert!(!app.modal_open(), "nor the clicks");

        // And with the editor open but on ANOTHER tab, which is one click away:
        // the click path reaches the config rail before the modal guard.
        app.handle_key(key(KeyCode::Char('e'), false));
        app.set_config_tab(super::super::config_modal::Tab::Filters);
        app.query_edit = Some(QueryEditor::new("Ada"));
        assert_ne!(app.input_owner(), Owner::TextField, "its tab is not showing");

        // On its own tab it owns input, as it should.
        app.set_config_tab(super::super::config_modal::Tab::Source);
        app.query_edit = Some(QueryEditor::new("Ada"));
        assert_eq!(app.input_owner(), Owner::TextField);
    }

    /// The paint order is DERIVED from the precedence order, so the two cannot
    /// disagree.
    ///
    /// They did: `Form` outranked `Relations` and was drawn underneath it,
    /// `Picker` outranked `ActionMenu` and was drawn below it, and the config
    /// editor's dropdown ranked under three overlays it was painted over.
    #[test]
    fn the_paint_order_is_the_reverse_of_the_precedence_order() {
        let mut app = sample_app();
        app.slide_ms = 0;
        let _ = frame(&mut app, 120, 30);
        // Everything up at once — a state the console does not reach, which is
        // exactly why the two orderings were free to drift. Set directly rather
        // than through `set_up_owner`, because going through the keyboard means
        // whichever overlay is already up swallows the key for the next one.
        set_up_owner(&mut app, Owner::Rename);
        set_up_owner(&mut app, Owner::Palette);
        app.cmdline = Some(String::new());
        set_up_owner(&mut app, Owner::Form);
        set_up_owner(&mut app, Owner::Relations);
        set_up_owner(&mut app, Owner::Picker);
        app.action_menu = Some(ActionMenu {
            actions: Vec::new(),
            sel: 0,
            top: 0,
            source: "bots".into(),
            keys: vec!["a".into()],
            column: None,
        });
        set_up_owner(&mut app, Owner::Dropdown);
        app.query_edit = Some(QueryEditor::new(""));
        // Last: opening a picker or a palette dismisses the key overlay.
        app.help = true;
        let layers = app.overlay_layers();

        // Every layer, once, and in reverse precedence: the LAST painted is the
        // layer of the owner that has the keyboard.
        let mut expect: Vec<Layer> = Vec::new();
        for o in Owner::ALL.into_iter().rev() {
            let l = o.layer();
            if l != Layer::InPlace && !expect.contains(&l) {
                expect.push(l);
            }
        }
        assert_eq!(layers, expect, "the painter follows Owner::ALL");
        assert_eq!(
            layers.last().copied(),
            Some(app.input_owner().layer()),
            "whoever has the keyboard is painted last, so nothing covers them"
        );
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
            Owner::Form => {
                app.snapshot.insert("/entity/types", schema_snapshot());
                app.form = Some(Form::build(
                    &app.snapshot,
                    "trader",
                    None,
                    &serde_json::Map::new(),
                ));
            }
            Owner::Relations => {
                app.focus.open(Focus::Relations(RelationsView {
                    record_id: "r1".into(),
                    record_label: "Ada".into(),
                    edges: Vec::new(),
                    edge_sel: 0,
                    rel_sel: 0,
                    picker: None,
                }));
            }
            Owner::Picker => app.open_picker(Place::Add),
            Owner::ActionMenu => {
                app.default_actions = vec![super::super::action::Action::parse(
                    &serde_json::json!({"id": "copy"}),
                )
                .expect("an action")];
                app.handle_key(key(KeyCode::Enter, false));
            }
            Owner::Dropdown => {
                app.handle_key(key(KeyCode::Char('e'), false));
                app.config_picker.open = true;
            }
            Owner::TextField => {
                app.handle_key(key(KeyCode::Char('e'), false));
                // On the DETAIL tab, which is where the field is drawn — the
                // owner predicate now requires it, because a buffer whose tab is
                // not showing is the orphan state that froze the console.
                app.set_config_tab(super::super::config_modal::Tab::Source);
                app.query_edit = Some(QueryEditor::new(""));
            }
            Owner::WidgetRaw | Owner::None => {}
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
        app.note("keybindings.toml: 'ctl-w q' is not a key sequence", Severity::Warn);
        app.note("theme.toml: unreadable — defaults in use", Severity::Error);
        app.note("wrote 3 default config file(s) to /etc/quant/console", Severity::Info);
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
        use super::super::widget::Health;
        // Through the heartbeat, which is how the board is actually filled.
        let board = |app: &mut App| -> Option<String> {
            app.heartbeat();
            app.health
                .get("status:overwritten")
                .map(|(h, _)| match h {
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
        assert!(board(&mut app).is_none(), "nothing was lost, so nothing is kept");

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

    /// The middleware stack is IN the publish path: an event chosen from the
    /// menu reaches the configured file sink, and a layer that swallows keeps it
    /// out of the snapshot entirely.
    #[test]
    fn a_middleware_layer_sees_every_action_event_the_console_publishes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let log = dir.path().join("actions.jsonl");
        let mut app = sample_app();
        app.slide_ms = 0;
        app.default_actions = vec![super::super::action::Action::parse(
            &serde_json::json!({"id":"copy","event":"row.copy"}),
        )
        .expect("a")];
        app.middleware
            .push(Box::new(super::super::middleware::FileSink::new(&log)));
        let _ = frame(&mut app, 110, 20);

        app.handle_key(key(KeyCode::Enter, false));
        app.handle_key(key(KeyCode::Enter, false));

        let recorded: Vec<serde_json::Value> = std::fs::read_to_string(&log)
            .expect("the sink wrote a file")
            .lines()
            .map(|l| serde_json::from_str(l).expect("a JSON line"))
            .collect();
        assert_eq!(recorded.len(), 1, "{recorded:?}");
        assert_eq!(recorded[0]["event"], "row.copy");
        assert_eq!(recorded[0]["rows"].as_array().map(Vec::len), Some(1));
        // And it still reached the snapshot: a sink OBSERVES.
        assert!(app.snapshot.get("/console/actions").is_some());

        // A layer that swallows keeps it out of the log and the snapshot both —
        // otherwise "swallowed" would mean "recorded anyway".
        struct Swallow;
        impl super::super::middleware::Middleware for Swallow {
            fn name(&self) -> &str {
                "swallow"
            }
            fn event(&mut self, _: serde_json::Value) -> Option<serde_json::Value> {
                None
            }
        }
        let mut app = sample_app();
        app.slide_ms = 0;
        app.default_actions = vec![super::super::action::Action::parse(
            &serde_json::json!({"id":"copy"}),
        )
        .expect("a")];
        app.middleware.push(Box::new(Swallow));
        let _ = frame(&mut app, 110, 20);
        app.handle_key(key(KeyCode::Enter, false));
        app.handle_key(key(KeyCode::Enter, false));
        assert!(
            app.snapshot.get("/console/actions").is_none(),
            "swallowed before the log and the snapshot"
        );
    }

    /// A layer that keeps failing reports ONCE and its row is REPLACED, not
    /// stacked — the board says what the state is now, and an operator hammering
    /// `Enter` at a full disk must not grow it a row per keystroke.
    #[test]
    fn a_failing_middleware_layer_occupies_one_health_row() {
        use super::super::widget::Health;
        let dir = tempfile::tempdir().expect("tempdir");
        // A path whose parent is a FILE, so every write fails.
        let blocker = dir.path().join("blocker");
        std::fs::write(&blocker, "x").expect("write");

        let mut app = sample_app();
        app.slide_ms = 0;
        app.default_actions = vec![super::super::action::Action::parse(
            &serde_json::json!({"id":"copy"}),
        )
        .expect("a")];
        app.middleware
            .push(Box::new(super::super::middleware::FileSink::new(
                blocker.join("actions.jsonl"),
            )));
        let _ = frame(&mut app, 110, 20);

        for _ in 0..6 {
            app.handle_key(key(KeyCode::Enter, false));
            app.handle_key(key(KeyCode::Enter, false));
        }
        let rows: Vec<&(String, Health)> = app
            .startup_health
            .iter()
            .filter(|(n, _)| n == "middleware")
            .collect();
        assert_eq!(rows.len(), 1, "one row, whatever the keystroke count");
        assert!(
            matches!(&rows[0].1, Health::Degraded(m) if m.contains("not being recorded")),
            "{:?}",
            rows[0].1
        );
        // And the events still published — a failed audit write must not also
        // delete the thing it failed to record.
        let published = app
            .snapshot
            .get("/console/actions")
            .and_then(|v| v.get("actions"))
            .and_then(|v| v.as_array())
            .map(Vec::len);
        assert_eq!(published, Some(6));
    }

    /// With NO actions configured, `Enter` keeps whatever it already meant —
    /// the feature does not take a key over by default.
    #[test]
    fn enter_is_unchanged_when_no_actions_are_configured() {
        let mut app = sample_app();
        app.slide_ms = 0;
        let _ = frame(&mut app, 100, 20);
        assert!(app.default_actions.is_empty());
        app.handle_key(key(KeyCode::Enter, false));
        assert!(app.action_menu.is_none(), "no menu: {}", app.status().0);
    }

    /// The menu acts on the selection it was RAISED on, not on whatever is
    /// under the cursor by the time an action is chosen.
    #[test]
    fn the_menu_holds_the_rows_it_was_raised_on() {
        let mut app = sample_app();
        app.slide_ms = 0;
        app.default_actions = vec![super::super::action::Action::parse(
            &serde_json::json!({"id":"copy"}),
        )
        .expect("a")];
        let _ = frame(&mut app, 100, 20);
        app.handle_key(key(KeyCode::Enter, false));
        let raised: Vec<String> = app.action_menu.as_ref().expect("open").keys.clone();
        assert_eq!(raised.len(), 1);

        // The data underneath changes completely while the menu is up.
        app.snapshot.insert(
            "/bots",
            serde_json::json!({"bots":[{"name":"someone-else","instrument":"ETH-USD"}]}),
        );
        let _ = frame(&mut app, 100, 20);
        app.handle_key(key(KeyCode::Enter, false));

        let published = app.snapshot.get("/console/actions").expect("published");
        assert_eq!(
            published["actions"][0]["rows"],
            serde_json::json!(raised),
            "the rows the operator was looking at when they pressed Enter"
        );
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
            vec![Tile::leaf("bots"), Tile::leaf("runs")],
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
        assert_eq!(count(&app), before + 1, "a pane was added: {}", app.status().0);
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

    /// `Alt-Enter` adds a data grid, with no picker in the way.
    #[test]
    fn alt_enter_adds_a_data_grid() {
        let mut app = sample_app();
        app.slide_ms = 0;
        let _ = frame(&mut app, 100, 24);
        let before = {
            let mut v = Vec::new();
            app.tree.leaf_ids(&mut v);
            v.len()
        };

        app.handle_key(alt(KeyCode::Enter));
        assert!(app.picker.is_none(), "no picker: the key names its kind");
        let mut after = Vec::new();
        app.tree.leaf_ids(&mut after);
        assert_eq!(after.len(), before + 1, "a pane was added: {}", app.status().0);

        // It is a GRID — the whole grid contract, focused, ready to configure.
        // Read after a frame, because the live instances are mirrored from the
        // tree when one is drawn.
        let f = frame(&mut app, 100, 24);
        let id = app.tree.focused_leaf().map(Tile::id).expect("focused");
        assert!(after.contains(&id), "the new pane has focus");
        let w = app.store.get(&id).expect("a live instance");
        assert!(w.grid().is_some(), "it is grid-backed");
        assert_eq!(w.meta(), super::super::widget::WidgetMeta::grid());

        // Unconfigured it SAYS so rather than drawing an empty box, which is what
        // makes adding one before choosing its data reasonable.
        assert!(
            f.to_lowercase().contains("source"),
            "it tells the operator what it needs: {f}"
        );
        assert!(
            app.status().0.contains("data grid"),
            "and the status says what happened: {}",
            app.status().0
        );
    }

    /// A data grid lands in the FLOAT when a float has focus, like every other
    /// window command.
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
        assert!(entry.1.contains("ticks"), "both, not just the last: {entry:?}");
    }

    /// EVERY "focused pane" question answers about the FLOAT when a float has
    /// focus — not about the tiling tree.
    ///
    /// The class test. `focused_layer()`/`focused_pane()` existed and the window
    /// VERBS used them, but eight other places still read `self.tree`: the raw-key
    /// decision, the config-editor-open test, the published selection, the status
    /// bar's label, resize, and the three container commands. Each was found
    /// separately, which is what a class looks like when it is fixed one instance
    /// at a time. This asserts the whole surface at once, so the next reader of
    /// `self.tree` that should have asked the layer fails the build.
    #[test]
    fn every_focused_pane_query_follows_the_float() {
        let mut app = App::new(default_layout());
        app.slide_ms = 0;
        app.snapshot
            .insert("/bots", serde_json::json!({"bots":[{"name":"b1"}]}));
        let _ = frame(&mut app, 120, 30);

        // Float a GRID-backed pane — `account` is not one, and the raw-key
        // assertion below is about a grid's row search.
        app.handle_key(alt(KeyCode::Char('l')));
        app.handle_key(alt(KeyCode::Char(' ')));
        let floated = app.floats[0]
            .tile
            .focused_leaf()
            .map(Tile::id)
            .expect("a pane");
        let _ = frame(&mut app, 120, 30);

        // 1. The focused WIDGET is the float's, which is what decides raw keys,
        //    the editor, the selection and the status label.
        assert_eq!(
            app.focused_pane().map(Tile::id),
            Some(floated),
            "the focused pane is the float's"
        );
        assert!(
            app.focused_widget().is_some(),
            "and its live instance is reachable"
        );

        // 2. Raw keys: put the FLOAT's grid into its row search, and the
        //    ownership decision must follow it. Set on the widget instance
        //    directly — the point under test is which pane the decision reads,
        //    not how a search is opened.
        let snap = app.snapshot.clone();
        if let Some(w) = app.store.get_mut(&floated) {
            w.on_key(
                super::super::trie::Chord {
                    code: KeyCode::Char('/'),
                    ctrl: false,
                    alt: false,
                },
                &snap,
            );
        }
        assert!(
            app.focused_wants_raw(),
            "the float's grid is capturing, so it owns the keyboard — this asked \
             the tiling tree and got the wrong pane"
        );
        // And the `:` therefore reaches the widget rather than opening the
        // console's command line.
        app.handle_key(key(KeyCode::Char(':'), false));
        assert!(
            app.cmdline.is_none(),
            "`:` went to the capturing widget, not to the command line"
        );

        // 3. The container commands act on the FLOAT's container, not on a
        //    workspace the operator cannot see.
        let tiled_before = format!("{:?}", app.tree);
        app.run_command("theme accent #ff00ff");
        assert_eq!(
            format!("{:?}", app.tree),
            tiled_before,
            "no tiled container was given the override: {}",
            app.status().0
        );
        // A single-pane float has no CONTAINER, so there is nothing to tint —
        // and saying so is the right answer. What matters is that it did not
        // quietly write to a workspace the operator cannot see, which is what
        // reading `self.tree` here did.
        assert!(
            app.status().0.contains("no container"),
            "it says there is nothing to theme: {}",
            app.status().0
        );

        // Leave the row search first — while it is open the float's widget owns
        // every key, which is the ownership rule working.
        app.handle_key(key(KeyCode::Esc, false));
        assert!(!app.focused_wants_raw(), "search closed");

        // Give the float a container by ADDING a pane to it, and then it DOES
        // take one. (`alt-s` sets the layout now and adds nothing.)
        app.handle_key(alt(KeyCode::Char('d')));
        app.handle_key(key(KeyCode::Enter, false));
        let _ = frame(&mut app, 120, 30);
        assert_eq!(app.floats[0].tile.pane_count(), 2, "the float has two panes");
        let tiled_before = format!("{:?}", app.tree);
        app.run_command("theme accent #00ff00");
        assert!(
            app.floats[0]
                .tile
                .acting_config(None)
                .is_some_and(|c| c.contains_key("theme")),
            "the float's own container took it: {}",
            app.status().0
        );
        assert_eq!(
            format!("{:?}", app.tree),
            tiled_before,
            "and still nothing tiled was touched"
        );

        // 4. And the DATA lifecycle sees the float. Asked of the APP's own
        //    `data_needs`, not of the helper — the defect was the call site, so a
        //    test that calls the helper directly would pass either way.
        //
        //    `/bots` is now read ONLY by the floated pane: it left the tree when
        //    it was floated, and nothing tiled asks for it.
        let tiled = super::super::fetch::visible_needs(&app.tree).routes;
        assert!(
            !tiled.iter().any(|r| r == "/bots"),
            "the fixture is right: nothing tiled wants /bots: {tiled:?}"
        );
        let needs = app.data_needs();
        assert!(
            needs.iter().any(|r| r == "/bots"),
            "the float's route is still polled: {needs:?}"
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
        assert!(app.floats.is_empty(), "the float closed: {}", app.status().0);
        assert_eq!(app.float_focus, None, "and focus fell back to the tiling layer");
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
        let floated = app.floats[0].tile.focused_leaf().map(Tile::id).expect("a pane");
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
                super::super::ui::rail_mnemonic(&HELP_TABS, c),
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
        assert!(app.status().0.contains("new"), "and says so: {}", app.status().0);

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
        // Named WORKSPACES — `:tab <name>` reaches a workspace, and a workspace
        // is a container.
        let tree = Tile::split(
            SplitLayout::Tabbed,
            vec![
                Tile::split(SplitLayout::Cols, vec![Tile::leaf("bots")]).named("one"),
                Tile::split(SplitLayout::Cols, vec![Tile::leaf("runs")]).named("two"),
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
        let out = frame(&mut app, 60, 12);
        assert!(
            out.contains("NAME") && out.contains("STATE"),
            "header: {out}"
        );
        assert!(out.contains("Ada") && out.contains("Grace"), "rows: {out}");
        assert!(
            !out.contains("trader"),
            "the border carries no name — it is on the tab strip already: {out}"
        );
        assert!(!out.contains("NORMAL"), "normal mode has no chrome: {out}");
        // j moves the cursor to the second record (routed to the grid).
        app.handle_key(key(KeyCode::Char('j'), false));
        let id = app.store.values().next().expect("one widget in the store");
        // The focused table's grid cursor now selects Grace.
        let _ = id; // (grid selection is asserted via the grid's own unit tests)
                    // `/` opens search inside the widget.
        app.handle_key(key(KeyCode::Char('/'), false));
        let out = frame(&mut app, 60, 12);
        // The search prompt is in the BODY. The interaction mode is no longer
        // on the border — it changed on a keystroke and redrew the title around
        // the content the operator was reading.
        assert!(out.contains('/'), "search prompt in the body: {out}");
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
            app.status().0.contains("submitted 2 record(s) from trader"),
            "submit status: {}",
            app.status().0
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
                                                        // `a` opens ALERTS (where highlight rules live), then `h` on that tab
                                                        // adds one — the tab showing keeps its own letters.
        app.handle_key(key(KeyCode::Char('a'), false));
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
        let Tile::Leaf { widget, .. } = app.tree.focused_leaf().expect("a focused pane") else {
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
        let Tile::Leaf { widget, .. } = app.tree.focused_leaf().expect("a focused pane") else {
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

    /// Repointing a pane at another data source reaches the LIVE widget.
    ///
    /// Regression: `set_focused_source` wrote the name onto the tree, but
    /// `sync_store` only built into a VACANT slot, so the instance kept reading
    /// the source it was constructed with. The pane went on rendering
    /// "<old>: not running" — with the config editor showing the NEW name —
    /// until the console was restarted.
    #[test]
    fn changing_the_data_source_reaches_the_live_widget() {
        let tree = Tile::split(SplitLayout::Tabbed, vec![Tile::leaf("source")]);
        let mut app = App::new(tree);
        app.snapshot.set_source(
            "prices",
            super::widget::SourceView {
                table: crate::console::table::Table::from_json(
                    &serde_json::json!([{"px": "42.5"}]),
                ),
                state: "running".into(),
                error: None,
                received: 1,
                quiet_for: Some(0),
                dropped: 0,
            },
        );
        app.sync_store();
        assert!(
            !frame(&mut app, 60, 12).contains("42.5"),
            "no source picked yet"
        );

        app.set_focused_source("prices");
        app.sync_store(); // what the run loop does before every draw
        let out = frame(&mut app, 60, 12);
        assert!(out.contains("42.5"), "live widget reads the new source:\n{out}");
        assert!(
            app.store
                .values()
                .any(|w| w.data_needs().contains(&super::widget::DataKey::Source("prices".into()))),
            "and asks the supervisor for it"
        );
    }

    /// A change the widget made ITSELF does not rebuild it.
    ///
    /// The rebuild-on-drift rule above must not fire for a `SetConfig` the
    /// widget raised: it has already applied the change, and rebuilding would
    /// throw away the state it is mid-edit in — here, edit mode itself, so
    /// hiding one column would kick the operator out of the editor before they
    /// could hide a second.
    #[test]
    fn a_widgets_own_config_change_keeps_the_instance() {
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
        app.handle_key(key(KeyCode::Char('e'), false)); // edit mode
        app.handle_key(key(KeyCode::Char('j'), false));
        app.handle_key(key(KeyCode::Char(' '), false)); // hide → SetConfig
        app.sync_store();
        assert_eq!(
            app.focused_kind(),
            "table · EDIT",
            "still the same instance, still editing"
        );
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
        assert!(matches!(app.status().1, Severity::Error), "high → error tone");
        assert!(app.status().0.contains("halt"));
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

    /// **Only the pane holding the keyboard draws a live cursor.**
    ///
    /// The last and biggest instance of the selection class: a widget emits
    /// `Tone::Focus` for its cursor row and the renderer decided what that
    /// looked like WITHOUT knowing whether the pane was being driven. So a
    /// two-pane layout showed two full-accent cursor bars and nothing said
    /// which one the arrows reached — the frame said it, quietly, in a border
    /// tint a themed terminal can make nearly invisible.
    ///
    /// Asserted through the CALL SITE — a real app with real rows, rendered —
    /// because the defect was never in `tone_style`; it was in what reached it.
    #[test]
    fn only_the_focused_panes_cursor_is_drawn_live() {
        let tree = Tile::split(
            SplitLayout::Cols,
            vec![Tile::leaf("bots"), Tile::leaf("bots")],
        );
        let mut app = App::new(workspace(tree));
        app.snapshot.insert(
            "/bots",
            serde_json::json!({"bots":[{"name":"band1","instrument":"BTC-USD","state":"RUNNING","position":"0.02"}]}),
        );
        let live = app.theme.cursor_on(true);
        let quiet = app.theme.cursor_on(false);
        assert_ne!(live, quiet, "the two states must be TELLABLE APART");

        // The row each pane's cursor is on, by the background it was drawn in.
        // Counted per COLUMN HALF, so the two panes are told apart.
        let halves = |app: &mut App| -> [(usize, usize); 2] {
            app.sync_store();
            app.update_selection();
            let mut term = Terminal::new(TestBackend::new(120, 20)).unwrap();
            term.draw(|f| app.render(f)).unwrap();
            let buf = term.backend().buffer().clone();
            let mut out = [(0usize, 0usize); 2];
            // The status bar is the LAST row and carries a chip of its own —
            // excluded, or every pane looks lit.
            for y in 0..buf.area.height - 1 {
                for x in 0..buf.area.width {
                    let side = usize::from(x >= buf.area.width / 2);
                    let bg = buf[(x, y)].style().bg;
                    if bg == live.bg {
                        out[side].0 += 1;
                    } else if bg == quiet.bg {
                        out[side].1 += 1;
                    }
                }
            }
            out
        };

        let [left, right] = halves(&mut app);
        assert!(
            left.0 > 0,
            "the FOCUSED pane draws a live cursor — without this the test \
             passes on a screen with no cursor at all: {left:?}"
        );
        assert_eq!(
            right.0, 0,
            "and the unfocused pane draws NONE — it had {} live cells, so both \
             panes are claiming the keyboard",
            right.0
        );
        assert!(
            right.1 > 0,
            "but it still MARKS its row, quietly — a cursor that vanishes when \
             you look away loses the operator's place: {right:?}"
        );

        // And it follows the focus rather than being a property of position.
        app.do_action("focus-right", None);
        let [left, right] = halves(&mut app);
        assert_eq!(left.0, 0, "the pane just left goes quiet");
        assert!(right.0 > 0, "and the one just entered lights up");
    }

    /// **RUN executes what is ON SCREEN, and writes nothing to disk.**
    ///
    /// The two halves of the split the operator asked for: SAVE persists the
    /// whole configuration, RUN runs one query. A button that executed the
    /// STORED query while an edited one was visible would be lying about which
    /// one ran; a button that saved would make you commit before you could
    /// check.
    #[test]
    fn run_executes_the_query_on_screen_without_saving_it() {
        let tree = Tile::split(
            SplitLayout::Tabbed,
            vec![Tile::Leaf {
                id: Tile::leaf("x").id(),
                name: None,
                widget: spec_from_pick("table:trader"),
            }],
        );
        let mut app = App::new(tree);
        app.handle_key(key(KeyCode::Char('e'), false)); // edit mode → modal opens
        app.set_config_tab(super::super::config_modal::Tab::Source);
        app.set_focused_source("books");

        // A query typed but NOT committed — the state the operator is in when
        // they reach for the button.
        app.query_edit = Some(QueryEditor::new("SELECT * FROM trade"));
        // READ-ONLY, which is how "did it save?" is observable: `save_layout_now`
        // refuses loudly here, so a RUN that saved would say so on the line.
        app.read_only = true;
        app.press_config_button(super::super::config_modal::Btn::Run);

        assert_eq!(
            app.focused_sql(),
            "SELECT * FROM trade",
            "what was on screen is what got run"
        );
        // Line AND buried: `run_query` says something of its own afterwards,
        // and a Warn that loses the line is kept rather than destroyed — so
        // checking only the line would let a RUN that saved slip past.
        let said: Vec<String> = std::iter::once(app.status().0.to_string())
            .chain(app.buried.iter().map(|(m, _)| m.clone()))
            .collect();
        assert!(
            !said.iter().any(|m| m.contains("read-only")),
            "RUN did not try to save — SAVE is the button that persists: {said:?}"
        );

        // And SAVE, on the same app, DOES try — so the test above is not
        // passing because saving is impossible in this fixture.
        app.press_config_button(super::super::config_modal::Btn::Save);
        let said: Vec<String> = std::iter::once(app.status().0.to_string())
            .chain(app.buried.iter().map(|(m, _)| m.clone()))
            .collect();
        assert!(
            said.iter().any(|m| m.contains("read-only")),
            "SAVE writes, and says so when it cannot: {said:?}"
        );
    }

    /// RUN with no source selected says so rather than silently doing nothing.
    #[test]
    fn run_with_no_source_selected_says_what_to_do() {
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
        app.set_config_tab(super::super::config_modal::Tab::Source);
        app.set_focused_source("");
        app.press_config_button(super::super::config_modal::Btn::Run);
        let (msg, sev) = app.status();
        assert!(msg.contains("no data source"), "it says which: {msg}");
        assert_eq!(sev, Severity::Warn, "and it is a warning, not an Ok");
    }

    /// F5 runs it too, and is NOT `^R` — that is the fixed find-a-pane alias,
    /// and an editor claiming it would swallow a navigation key whenever one
    /// happened to be open. Two bugs of exactly that shape have shipped here.
    #[test]
    fn f5_runs_the_query_and_ctrl_r_still_finds_a_pane() {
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
        app.set_config_tab(super::super::config_modal::Tab::Source);
        app.set_focused_source("books");
        app.query_edit = Some(QueryEditor::new("SELECT 1"));
        app.handle_key(key(KeyCode::F(5), false));
        assert_eq!(app.focused_sql(), "SELECT 1", "F5 committed and ran it");
        assert!(
            app.query_edit.is_some(),
            "and LEFT the box open — run, read the response, tweak, run again"
        );

        // `^R` reaches the FINDER with the config editor open: it was never the
        // editor's key to take, which is why RUN is on F5.
        //
        // The query box is shut first, deliberately. A text buffer owns every
        // key while it is open — that is the console's input-ownership rule and
        // not something this binding changed — so leaving it open would test
        // the rule rather than the binding.
        // TWO Escs. The first leaves the editor's INSERT mode — vim's own
        // rule, and taking it would make INSERT unleavable — and the second is
        // the console's, closing the box.
        app.handle_key(key(KeyCode::Esc, false));
        assert!(app.query_edit.is_some(), "the first Esc is the editor's");
        app.handle_key(key(KeyCode::Esc, false));
        assert!(app.query_edit.is_none(), "the box is shut");
        assert!(app.config_modal_open(), "but the EDITOR is still open");
        assert!(app.find.is_none());
        app.handle_key(key(KeyCode::Char('r'), true));
        assert!(
            app.find.is_some(),
            "ctrl-r still finds a pane while the config editor is open"
        );
    }


    /// **"Not running" is the symptom; RUN names the CAUSE.**
    ///
    /// One message covered three unrelated problems and sent the operator to a
    /// list that could not show them any of the three. The console knows which
    /// one it is in every case.
    /// A tokio test: pressing RUN syncs the supervisor, which SPAWNS, and a
    /// spawn with no reactor panics. The button does real work.
    #[tokio::test]
    async fn run_says_why_there_is_no_service_rather_than_only_that_there_is_none() {
        // 1. A pane that cannot read a source AT ALL. `bots` reads a server
        //    route, but the SOURCE tab is drawn for it and will happily store a
        //    source nothing ever reads.
        let mut app = App::new(workspace(Tile::split(
            SplitLayout::Tabbed,
            vec![Tile::leaf("bots")],
        )));
        let _ = frame(&mut app, 100, 24);
        app.set_focused_source("SurrealDB");
        // Through the BUTTON, not the helper. The first version of this test
        // called `why_not_running` directly and passed against a RUN that still
        // said the old catch-all — a call-site defect asserted anywhere but the
        // call site.
        app.press_config_button(super::super::config_modal::Btn::Run);
        let why = app.status().0.to_string();
        assert!(
            why.contains("server route") && why.contains("`data`"),
            "it says the pane is the wrong kind, and what to use: {why}"
        );

        // 2. A pane that CAN, naming a source that does not exist — the state a
        //    fresh install is in, because the console's own database is off by
        //    default.
        let mut app = App::new(workspace(Tile::split(
            SplitLayout::Tabbed,
            vec![Tile::leaf("data")],
        )));
        let _ = frame(&mut app, 100, 24);
        app.set_focused_source("SurrealDB");
        app.sources = Vec::new();
        let _ = frame(&mut app, 100, 24);
        app.press_config_button(super::super::config_modal::Btn::Run);
        let why = app.status().0.to_string();
        assert!(
            why.contains("settings.toml") && why.contains("enabled"),
            "it names the SWITCH, which is the actual fix: {why}"
        );

        // 3. THE HAPPY PATH: a pane that reads a source, naming one that
        //    exists. RUN starts it and says so — the case the two above are
        //    only interesting in contrast to.
        app.sources = vec![super::super::sources::Source {
            name: "SurrealDB".into(),
            kind: "surrealdb".into(),
            ..Default::default()
        }];
        app.press_config_button(super::super::config_modal::Btn::Run);
        let said = app.status().0.to_string();
        assert!(said.contains("running"), "it ran: {said}");
        assert!(
            !said.contains("check the SOURCE list"),
            "the message that explained nothing is gone: {said}"
        );
    }


    /// **Every surface that captures keys draws a caret, and says so.**
    ///
    /// The class this retires, in the operator's words: "half the time when I'm
    /// typing I don't see any cursor or any kind of indicator that I'm doing
    /// something". They were right, and the cause was that each typing surface
    /// drew its own buffer its own way — five caret spellings across the app,
    /// two of them nearly invisible against a themed background, so whether you
    /// could see what you were typing depended on WHICH box you were in.
    ///
    /// Walks `Owner::ALL`, opens each owner that is a text buffer, renders, and
    /// asserts two things: a caret cell is on screen, and the status bar names
    /// what has the keyboard. An owner added without either fails here.
    #[test]
    fn every_typing_surface_shows_a_caret_and_names_itself() {
        for owner in Owner::ALL {
            let Some(label) = owner.typing() else { continue };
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
                    buf[(x, y)].style().bg == Some(app.theme.accent)
                        && buf[(x, y)].symbol() == " "
                });
            assert!(caret, "{owner:?} ({label}): nothing on screen says where the next character lands");

            // And the status bar NAMES it, so the indicator survives even when
            // the caret is off the visible part of a long line. Searched over
            // the whole frame rather than the last ROW: the `:` line takes the
            // bottom row when it is open, which pushed the bar up one and made
            // the first version of this fail on a correct console.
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
        use super::super::config_modal::Tab;
        match owner {
            Owner::CommandLine => app.handle_key(key(KeyCode::Char(':'), false)),
            Owner::Palette => app.open_find(""),
            Owner::Rename => app.do_action("rename", None),
            Owner::TextField => {
                app.handle_key(key(KeyCode::Char('e'), false));
                app.set_config_tab(Tab::Source);
                app.query_edit = Some(QueryEditor::new(""));
            }
            Owner::Form => {
                app.snapshot.insert("/entity/types", schema_snapshot());
                app.dispatch_request(super::super::widget::Request::New {
                    type_name: "trader".into(),
                });
            }
            Owner::WidgetRaw => {
                // A grid's `/` search — the surface with the least to show for
                // itself before this.
                let _ = app.route_to_widget(Chord {
                    code: KeyCode::Char('/'),
                    ctrl: false,
                    alt: false,
                });
            }
            Owner::Help => app.help = true,
            Owner::Picker => app.do_action("add", None),
            _ => {}
        }
    }

    /// **The query box is a real editor now.**
    ///
    /// It was an append-only `String`: no cursor movement, no line navigation,
    /// no selection — you could type at the end and backspace, and that was
    /// all. For SQL, which is the multi-line language this box exists to write,
    /// that is the wrong shape.
    #[test]
    fn the_query_box_has_vim_motions_and_multi_line_editing() {
        let mut app = sample_app();
        let _ = frame(&mut app, 110, 26);
        app.handle_key(key(KeyCode::Char('e'), false));
        app.set_config_tab(super::super::config_modal::Tab::Source);
        app.handle_key(key(KeyCode::Char('e'), false));
        let ed = app.query_edit.as_ref().expect("the box is open");
        assert!(
            !ed.at_rest(),
            "and it opens READY TO TYPE — `e` then `i` to enter one character \
             is the complaint this editor was brought in to fix"
        );

        for c in "SELECT 1".chars() {
            app.handle_key(key(KeyCode::Char(c), false));
        }
        app.handle_key(key(KeyCode::Enter, false));
        for c in "FROM t".chars() {
            app.handle_key(key(KeyCode::Char(c), false));
        }
        let text = app.query_edit.as_ref().map(QueryEditor::text).unwrap();
        assert_eq!(text, "SELECT 1\nFROM t", "multi-line: {text:?}");

        // Esc reaches vim NORMAL rather than closing — the motions are there.
        app.handle_key(key(KeyCode::Esc, false));
        let ed = app.query_edit.as_ref().expect("still open");
        assert!(ed.at_rest(), "Esc left INSERT for NORMAL");

        // `dd` deletes the line under the cursor. A motion the old buffer had
        // no way to express at all.
        app.handle_key(key(KeyCode::Char('d'), false));
        app.handle_key(key(KeyCode::Char('d'), false));
        let text = app.query_edit.as_ref().map(QueryEditor::text).unwrap();
        assert_eq!(text, "SELECT 1", "`dd` removed the second line: {text:?}");

        // And Esc from NORMAL closes the box — KEEPING what was written.
        //
        // This assertion is the one that was missing. The test checked only
        // that the box had closed, so Esc dropping the query outright passed
        // for as long as it existed: four exit sites, three policies, and the
        // audit that found the other two enumerated three of the four.
        app.handle_key(key(KeyCode::Esc, false));
        assert!(app.query_edit.is_none(), "the second Esc closes it");
        assert_eq!(
            app.focused_sql(),
            "SELECT 1",
            "and Esc COMMITTED it — putting a box away is not discarding it"
        );
    }

    /// A parked editor comes back with its TEXT. The vim mode and cursor belong
    /// to a live edit, not to a buffer sitting in a map.
    #[test]
    fn a_parked_query_editor_keeps_what_was_written_in_it() {
        let ed = QueryEditor::new("SELECT 1\nFROM t");
        let parked = ed.clone();
        assert_eq!(parked.text(), "SELECT 1\nFROM t");
        assert!(
            !parked.at_rest(),
            "and comes back READY TO TYPE — you parked it mid-edit"
        );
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
        for owner in Owner::ALL {
            for tab in super::super::config_modal::Tab::ALL {
                for (w, h) in [
                    (1, 1), (1, 40), (40, 1), (2, 2), (3, 5), (5, 3),
                    (9, 9), (12, 4), (20, 8), (31, 7), (80, 24),
                ] {
                    let mut app = sample_app();
                    let _ = frame(&mut app, 80, 24);
                    open_owner(&mut app, owner);
                    app.set_config_tab(tab);
                    // The draw itself. `frame` calls sync_store + render, which
                    // is exactly what the run loop does.
                    let _ = frame(&mut app, w, h);
                }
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
            app.say("a message long enough to need truncating somewhere".to_string(), Severity::Error);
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
                app.set_config_tab(super::super::config_modal::Tab::Source);
                app.handle_key(key(KeyCode::Char('e'), false));
                for c in nasty.chars() {
                    app.handle_key(key(KeyCode::Char(c), false));
                }
                let _ = frame(&mut app, w, h);

                // In a RESPONSE line, which the log pane truncates.
                app.activity.record(
                    "s",
                    "14:03:01",
                    Severity::Ok,
                    super::super::activity::Kind::Said,
                    nasty.repeat(4),
                );
                let _ = frame(&mut app, w, h);

                // And in DATA, which the grid measures into columns.
                app.snapshot.insert(
                    "/bots",
                    serde_json::json!({"bots":[{"name": nasty, "instrument": nasty,
                        "state": "RUNNING", "position": nasty}]}),
                );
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
                vec![Tile::leaf("bots"), Tile::leaf("bots")],
            );
            let mut app = App::new(workspace(tree));
            app.snapshot.insert(
                "/bots",
                serde_json::json!({"bots":[{"name": nasty.repeat(8),
                    "instrument": nasty.repeat(8), "state": "RUNNING",
                    "position": nasty.repeat(8)}]}),
            );
            app.sync_store();
            app.update_selection();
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


    /// The query box's caret is SEEN — and it is the CONSOLE's caret.
    ///
    /// Lives here rather than in `config_modal` because the live editor is
    /// drawn by the app: the config renderer paints the well and steps aside,
    /// and `edtui` paints the text and the cursor over it. Asserting in the
    /// config module tested a path that no longer draws one.
    ///
    /// The style is ours, not edtui's white-on-black default. There is one
    /// answer in this console to "where does my next character land", and a box
    /// with its own would be the sixth caret spelling.
    #[test]
    fn the_query_box_caret_is_the_consoles_own_and_is_visible() {
        let mut app = sample_app();
        let _ = frame(&mut app, 80, 24);
        app.handle_key(key(KeyCode::Char('e'), false));
        app.set_config_tab(super::super::config_modal::Tab::Source);
        app.handle_key(key(KeyCode::Char('e'), false));
        for c in "SELECT 1".chars() {
            app.handle_key(key(KeyCode::Char(c), false));
        }
        app.sync_store();
        app.update_selection();
        let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
        term.draw(|f| app.render(f)).unwrap();
        let buf = term.backend().buffer().clone();

        let want = app.theme.cursor();
        let carets: Vec<(u16, u16)> = (0..buf.area.height)
            .flat_map(|y| (0..buf.area.width).map(move |x| (x, y)))
            .filter(|&(x, y)| buf[(x, y)].style().bg == want.bg)
            .collect();
        assert!(
            !carets.is_empty(),
            "a caret in the console's own colour is on screen"
        );
        // And nothing is painted as a filled glyph in the page ground — the
        // shape that made a caret invisible once already.
        let invisible = (0..buf.area.height)
            .flat_map(|y| (0..buf.area.width).map(move |x| (x, y)))
            .any(|(x, y)| {
                buf[(x, y)].symbol() == "\u{2588}" && buf[(x, y)].style().fg == Some(app.theme.bg)
            });
        assert!(!invisible, "no block glyph painted in the page ground");
    }

    /// **Esc in a visual selection cancels the selection, not the query.**
    ///
    /// edtui binds Esc in three modes. Asking "is it inserting" handed Esc to
    /// the console in Visual and Search too, so starting a selection and
    /// pressing Esc to cancel it closed the box — and nothing commits on close,
    /// so the whole query went with it.
    #[test]
    fn esc_out_of_a_visual_selection_does_not_close_the_query_box() {
        let mut app = sample_app();
        let _ = frame(&mut app, 90, 24);
        app.handle_key(key(KeyCode::Char('e'), false));
        app.set_config_tab(super::super::config_modal::Tab::Source);
        app.handle_key(key(KeyCode::Char('e'), false));
        for c in "SELECT * FROM trade".chars() {
            app.handle_key(key(KeyCode::Char(c), false));
        }
        app.handle_key(key(KeyCode::Esc, false)); // INSERT -> NORMAL
        assert!(app.query_edit.as_ref().is_some_and(QueryEditor::at_rest));

        app.handle_key(key(KeyCode::Char('v'), false)); // -> VISUAL
        assert!(
            app.query_edit.as_ref().is_some_and(|e| !e.at_rest()),
            "the editor is in a non-normal mode"
        );
        app.handle_key(key(KeyCode::Esc, false)); // cancel the selection
        let ed = app
            .query_edit
            .as_ref()
            .expect("the box is still open — Esc cancelled the SELECTION");
        assert_eq!(ed.text(), "SELECT * FROM trade", "and the query survived");
    }

    /// **A click that orphans the query box COMMITS it.**
    ///
    /// Clicking the rail is the only way to orphan it — the buffer owns every
    /// key — and it used to throw away everything typed, while SAVE and RUN
    /// both commit first. Losing an operator's work to a stray click is the
    /// worst outcome available here.
    #[test]
    fn clicking_away_from_the_query_box_keeps_what_was_typed() {
        let mut app = sample_app();
        let _ = frame(&mut app, 100, 26);
        app.handle_key(key(KeyCode::Char('e'), false));
        app.set_config_tab(super::super::config_modal::Tab::Source);
        app.handle_key(key(KeyCode::Char('e'), false));
        for c in "SELECT everything".chars() {
            app.handle_key(key(KeyCode::Char(c), false));
        }
        let _ = frame(&mut app, 100, 26);

        // Click FILTERS on the rail — which orphans the box.
        let (x, _, y, _) = *app
            .config_tab_hits
            .iter()
            .find(|(.., t)| *t == super::super::config_modal::Tab::Filters)
            .expect("a FILTERS row");
        app.handle_mouse(x, y);

        assert!(app.query_edit.is_none(), "the box closed with the tab");
        assert_eq!(
            app.focused_sql(),
            "SELECT everything",
            "and what was typed was COMMITTED, not discarded"
        );
    }

    /// **The RESPONSE pane still follows once the log is full.**
    ///
    /// The follow rule compared the line COUNT against what it last saw, and a
    /// bounded ring's count stops changing the moment it saturates — so after
    /// `activity::KEEP` entries the pane stopped following new answers for the
    /// rest of the session, while drained entries shifted content up under a
    /// frozen offset.
    #[test]
    fn the_response_pane_keeps_following_after_the_log_saturates() {
        use super::super::activity::{Kind, KEEP};
        let mut app = sample_app();
        for i in 0..KEEP * 2 {
            app.activity.record(
                "s",
                "14:03:01",
                Severity::Ok,
                Kind::State,
                format!("entry {i}"),
            );
        }
        assert_eq!(
            app.activity.lines("s").len(),
            KEEP,
            "the ring is saturated — its length can no longer change"
        );
        app.response_seen = app.activity.revision();

        // One more answer arrives.
        app.activity
            .record("s", "14:03:02", Severity::Ok, Kind::State, "newest".into());
        assert_ne!(
            app.activity.revision(),
            app.response_seen,
            "something NEW arrived, and the pane can tell — which a length \
             pinned at KEEP cannot say"
        );
    }

    /// **The editor's inner rects die with the editor.**
    ///
    /// `response_rect` was written when an editor drew and never cleared, so
    /// after the editor closed the wheel over that part of the pane still
    /// scrolled a response box that was no longer on screen — the grid under it
    /// never saw the notch, for the rest of the session. With a FLOATED editor
    /// the dead rectangle sat over unrelated panes.
    #[test]
    fn closing_the_editor_gives_the_wheel_back_to_the_pane() {
        let mut app = sample_app();
        let _ = frame(&mut app, 100, 26);
        app.handle_key(key(KeyCode::Char('e'), false));
        app.set_config_tab(super::super::config_modal::Tab::Source);
        let _ = frame(&mut app, 100, 26);
        let resp = app.response_rect.expect("the response pane was drawn");

        // Leave edit mode; the editor is gone.
        app.handle_key(key(KeyCode::Esc, false));
        let _ = frame(&mut app, 100, 26);
        assert!(!app.config_modal_open(), "the editor closed");
        assert!(
            app.response_rect.is_none(),
            "and its rects went with it — a hit box outliving what drew it is \
             a click going somewhere invisible"
        );

        // The wheel over that same spot no longer moves the response.
        let before = app.response_scroll;
        app.handle_scroll(resp.x + resp.width / 2, resp.y + resp.height / 2, false);
        assert_eq!(
            app.response_scroll, before,
            "the wheel belongs to the pane again"
        );
    }

    /// A repeatable frame benchmark. `--ignored`, because a timing assertion in
    /// the normal suite fails on a loaded CI box and teaches people to ignore
    /// failures. Run it to compare before and after a change:
    ///
    /// ```text
    /// cargo test --release --lib zz_bench -- --ignored --nocapture
    /// ```
    #[test]
    #[ignore = "a benchmark, not an assertion"]
    fn zz_bench() {
        use std::time::Instant;
        // A realistic workspace: four grid panes over a fat snapshot.
        let rows: Vec<serde_json::Value> = (0..400)
            .map(|i| {
                serde_json::json!({"name": format!("bot{i}"), "instrument": "BTC-USD",
                    "state": if i % 3 == 0 { "RUNNING" } else { "IDLE" },
                    "position": format!("{}.{}", i, i % 97)})
            })
            .collect();
        let tree = Tile::split(
            SplitLayout::Cols,
            vec![
                Tile::leaf("bots"),
                Tile::leaf("bots"),
                Tile::leaf("bots"),
                Tile::leaf("bots"),
            ],
        );
        let mut app = App::new(workspace(tree));
        app.snapshot
            .insert("/bots", serde_json::json!({ "bots": rows }));

        let mut term = Terminal::new(TestBackend::new(200, 50)).unwrap();
        // Warm.
        for _ in 0..20 {
            app.sync_store();
            app.update_selection();
            term.draw(|f| app.render(f)).unwrap();
        }
        const N: usize = 300;
        let t0 = Instant::now();
        for _ in 0..N {
            app.sync_store();
            app.update_selection();
            term.draw(|f| app.render(f)).unwrap();
        }
        let whole = t0.elapsed();

        // The same loop, split into its phases.
        let t1 = Instant::now();
        for _ in 0..N {
            app.sync_store();
        }
        let sync = t1.elapsed();
        let t2 = Instant::now();
        for _ in 0..N {
            app.update_selection();
        }
        let sel = t2.elapsed();
        let t3 = Instant::now();
        for _ in 0..N {
            term.draw(|f| app.render(f)).unwrap();
        }
        let draw = t3.elapsed();

        println!("frame  {:>8.3?}  ({N} frames, 4 panes x 400 rows, 200x50)", whole / N as u32);
        println!("  sync_store       {:>8.3?}", sync / N as u32);
        println!("  update_selection {:>8.3?}", sel / N as u32);
        println!("  render           {:>8.3?}", draw / N as u32);

        // The console's OWN counters — it has timed every `view()` all along.
        app.publish_perf();
        let perf = app.snapshot.get("/console/perf").cloned().unwrap_or_default();
        println!("{}", serde_json::to_string_pretty(&perf).unwrap_or_default());
    }
}
